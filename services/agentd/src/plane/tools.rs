//! The transport that reaches mako's MCP servers.
//!
//! A manifest grants `tool://makod/submit_command`. That names *which* tool, and
//! deliberately not how to reach it: an agent's declaration — and therefore its
//! digest — must not change when it moves between a laptop and a cluster. Grants
//! are reviewed; wiring is deployed. This module is the wiring.
//!
//! ## One client per server
//!
//! Each `[mcp_servers]` entry becomes its own [`McpClient`], registered under
//! the same name the grants use. `agentplane` routes on the server component of
//! a [`ToolId`](agentplane::tools::ToolId), so a call to `tool://marktd/get_malo`
//! can only ever reach the transport wired for `marktd`. Two mako services both
//! offering `list_deadlines` are two different tools and stay that way.
//!
//! A server named in a grant but absent from `[mcp_servers]` is a startup
//! failure, not a run that discovers at its first tool call that nothing is
//! listening.

use agentplane::manifest::ToolGrant;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use agentplane::tools::{McpClient, ToolClient};
use anyhow::{Context as _, Result};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use secrecy::ExposeSecret as _;

/// Every tool server the **compiled** specialists' manifests actually grant.
///
/// Derived from the declarations rather than from `[mcp_servers]`, so the check
/// below compares what the agents need against what the deployment wired —
/// which is the direction that catches a missing server. The reverse direction
/// (a wired server nothing grants) is merely unused, and is reported as such.
///
/// Filtered to the specialists in this build's subscription table, because the
/// `manifests![]` embedding itself is not role-gated: a `role-lf` binary still
/// carries the NB manifests as data. Without the filter, an LF deployment would
/// be required to wire `netzbilanzd`'s MCP endpoint — a server only the NB
/// specialists grant — which is exactly the cross-arm configuration §§ 6a and 7a EnWG
/// role scoping exists to make impossible.
#[must_use]
pub fn servers_named_in_grants() -> BTreeSet<String> {
    granted_tools().map(|(id, _)| id.server).collect()
}

fn granted_tools() -> impl Iterator<Item = (agentplane::tools::ToolId, &'static ToolGrant)> {
    super::manifests()
        .iter()
        .filter(|(name, _)| crate::builtin::find(name).is_some())
        .flat_map(|(_, manifest)| &manifest.spec.tools)
        .filter_map(|grant| {
            agentplane::tools::ToolId::parse(&grant.reference).map(|id| (id, grant))
        })
}

/// Discovery may veto a reviewed grant. It cannot confer one.
#[must_use = "tool drift must prevent startup"]
fn verify_grant(
    id: &agentplane::tools::ToolId,
    grant: &ToolGrant,
    tools: &[agentplane::tools::Discovered],
) -> Result<()> {
    let mut matches = tools.iter().filter(|t| t.id == *id);
    let Some(tool) = matches.next() else {
        anyhow::bail!("granted MCP tool {id} is missing from tools/list");
    };
    anyhow::ensure!(
        matches.next().is_none(),
        "duplicate MCP tool {id} in tools/list"
    );
    anyhow::ensure!(
        mako_service::mcp_snapshot::valid_authority(
            tool.advertised.read_only,
            tool.authority_level.as_deref()
        ) && tool.advertised.read_only == Some(!grant.mutates)
            && (grant.mutates || tool.advertised.destructive != Some(true))
            && grant
                .reviewed_authority
                .as_ref()
                .is_none_or(|level| Some(level) == tool.authority_level.as_ref()),
        "MCP tool {id} has missing or inconsistent authority for its reviewed grant"
    );
    Ok(())
}

/// Connect to every configured MCP server.
///
/// Returns one named client per entry, ready for
/// [`RuntimeBuilder::tool_server`](agentplane::runtime::RuntimeBuilder::tool_server).
///
/// # Errors
///
/// Returns an error when a server a manifest grants is not configured, or when a
/// configured server cannot be reached. Both are deployment faults, and both are
/// worth refusing to start over: an agent whose tools are unreachable produces
/// confident answers with no evidence behind them, which is worse than an
/// agent that does not run.
pub async fn connect(
    endpoints: &HashMap<String, String>,
    api_key: &secrecy::SecretString,
    http: &reqwest::Client,
) -> Result<Vec<(String, Arc<dyn ToolClient>)>> {
    // agentd's own tools (`quellen`) are compiled in, not reached over MCP.
    let granted: BTreeSet<String> = servers_named_in_grants()
        .into_iter()
        .filter(|s| s != super::quellen::SERVER)
        .collect();

    let missing: Vec<&str> = granted
        .iter()
        .map(String::as_str)
        .filter(|s| !endpoints.contains_key(*s))
        .collect();
    anyhow::ensure!(
        missing.is_empty(),
        "these MCP servers are granted by a specialist manifest but absent from \
         [mcp_servers]: {missing:?} — every run of those specialists would fail \
         identically at its first tool call"
    );

    // A configured server nothing grants is harmless but almost always a typo in
    // the name, so it is said out loud rather than ignored.
    for name in endpoints.keys() {
        if !granted.contains(name) {
            tracing::warn!(
                server = %name,
                "configured in [mcp_servers] but no specialist manifest grants a tool on it"
            );
        }
    }

    let token = api_key.expose_secret().to_owned();
    let mut clients: Vec<(String, Arc<dyn ToolClient>)> = Vec::with_capacity(granted.len());

    for name in &granted {
        let uri = &endpoints[name];
        let client = connect_one(name, uri, &token, http)
            .await
            .with_context(|| format!("connect to MCP server '{name}' at {uri}"))?;
        clients.push((name.clone(), client));
    }

    tracing::info!(servers = clients.len(), "MCP tool transports connected");
    Ok(clients)
}

/// One streamable-HTTP MCP connection, authenticated with the shared bearer.
///
/// `http` is the runner's client, not a fresh one per server. Building one per
/// MCP endpoint gave each its own connection pool, its own DNS cache and — the
/// part that matters — none of the timeouts and TLS settings `mako_service`
/// configures centrally, so a hung tool server had no client-side deadline at
/// all. `reqwest::Client` is an `Arc` internally; cloning it shares the pool.
async fn connect_one(
    name: &str,
    uri: &str,
    token: &str,
    http: &reqwest::Client,
) -> Result<Arc<dyn ToolClient>> {
    let client = open(name, uri, token, http).await?;
    let offered = agentplane::tools::MCP_REVISION.as_str();

    // MCP negotiates *down* by design, and a downgrade is silent: the tasks
    // extension and structured tool responses defined by the offered revision
    // are simply absent, so a long-running tool behaves synchronously and the
    // governed suspension never happens with nothing saying why. agentd
    // connects at startup, so the one moment an operator can see it is here.
    match client.negotiated_version() {
        Some(version) if version != offered => tracing::warn!(
            server = %name,
            negotiated = %version,
            %offered,
            "MCP server negotiated down — the tasks extension and structured tool responses \
             are absent on this transport, so a long-running tool answers synchronously and \
             never suspends the run"
        ),
        _ => tracing::info!(server = %name, version = %offered, "MCP transport connected"),
    }

    let listed = client.discover().await.context("MCP tools/list")?;
    for (id, grant) in granted_tools().filter(|(id, _)| id.server == name) {
        verify_grant(&id, grant, &listed)?;
    }
    Ok(Arc::new(client) as Arc<dyn ToolClient>)
}

/// The client for one server, its revision settled.
async fn open(name: &str, uri: &str, token: &str, http: &reqwest::Client) -> Result<McpClient> {
    let mut config = StreamableHttpClientTransportConfig::with_uri(uri);
    if !token.is_empty() {
        config = config.auth_header(token);
    }
    let transport = StreamableHttpClientTransport::with_client(http.clone(), config);

    // The destination the allowlist judges has to be the host actually dialled,
    // so it is read off `uri` rather than restated — every mako MCP server is a
    // streamable-HTTP endpoint, so it is always a remote one.
    let destination = reqwest::Url::parse(uri)
        .ok()
        .and_then(|u| u.host_str().map(ToOwned::to_owned))
        .map_or(agentplane::tools::Destination::Local, |host| {
            agentplane::tools::Destination::remote(host)
        });
    // `connect` runs the lifecycle agentplane is written for: `server/discover`
    // on 2026-07-28 first, the `initialize` handshake on 2025-11-25 only when the
    // server cannot answer it. A plain `initialize` naming 2026-07-28 is
    // answered with 2025-11-25, so starting the client by hand would negotiate
    // down on every connection. It advertises exactly what agentplane
    // implements — no elicitation, sampling or roots, which would open an
    // interaction with no governed runtime path — and refuses a server settling
    // outside `SPOKEN_REVISIONS`: a startup failure naming the server, the same
    // class as a granted server missing from `[mcp_servers]`.
    McpClient::connect(name, transport, destination)
        .await
        .with_context(|| format!("MCP connection to '{name}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_can_only_narrow_reviewed_grants() {
        use agentplane::tools::{Advertised, Discovered, ToolId};
        let id = ToolId::new("marktd", "get_malo");
        let mut read_grant = ToolGrant::new("tool://marktd/get_malo");
        read_grant.mutates = false;
        let mut write_grant = ToolGrant::new("tool://marktd/get_malo");
        write_grant.requires_approval = true;
        let entry = |read_only, destructive, level: Option<&str>| {
            Discovered::new_with_authority(
                id.clone(),
                Advertised {
                    read_only,
                    destructive,
                    idempotent: None,
                },
                "",
                serde_json::json!({}),
                level.map(str::to_owned),
            )
        };
        let read = entry(Some(true), None, Some("read"));
        let write = entry(Some(false), Some(true), Some("act-with-approval"));
        assert!(verify_grant(&id, &read_grant, std::slice::from_ref(&read)).is_ok());
        assert!(verify_grant(&id, &write_grant, std::slice::from_ref(&read)).is_err());
        assert!(verify_grant(&id, &write_grant, std::slice::from_ref(&write)).is_ok());
        assert!(verify_grant(&id, &read_grant, &[write]).is_err());
        assert!(verify_grant(&id, &read_grant, &[]).is_err());
        assert!(verify_grant(&id, &read_grant, &[read.clone(), read.clone()]).is_err());
        let mut pinned = read_grant.clone();
        pinned.reviewed_authority = Some("read".into());
        verify_grant(&id, &pinned, std::slice::from_ref(&read)).unwrap();
        pinned.reviewed_authority = Some("act-with-approval".into());
        assert!(verify_grant(&id, &pinned, &[read]).is_err());
        for tool in [
            entry(None, None, Some("read")),
            entry(Some(false), None, Some("read")),
            entry(Some(true), Some(true), Some("read")),
            entry(Some(true), None, None),
            entry(Some(true), None, Some("propose")),
            entry(Some(true), None, Some("act-with-approval")),
            entry(Some(false), None, Some("act")),
        ] {
            for grant in [&read_grant, &write_grant] {
                assert!(verify_grant(&id, grant, std::slice::from_ref(&tool)).is_err());
            }
        }
    }

    /// The client offers 2026-07-28 and speaks exactly it and 2025-11-25.
    ///
    /// The set every mako MCP server's declared revisions are held to. A
    /// server settling outside it is refused by `McpClient::new` at startup;
    /// one settling on 2025-11-25 is the negotiate-down `connect_one` warns
    /// about. Pinned here so an agentplane release that moves either value
    /// fails a test beside the code that reports it.
    #[test]
    fn the_client_offers_2026_07_28_and_speaks_exactly_two_revisions() {
        assert_eq!(
            McpClient::host_info().protocol_version.as_str(),
            "2026-07-28"
        );
        assert_eq!(agentplane::tools::MCP_REVISION.as_str(), "2026-07-28");
        let spoken: Vec<&str> = McpClient::SPOKEN_REVISIONS
            .iter()
            .map(rmcp::model::ProtocolVersion::as_str)
            .collect();
        assert_eq!(spoken, ["2026-07-28", "2025-11-25"]);
    }

    /// agentd's client settles on 2026-07-28 with a server built the way every
    /// mako server is (`mako_service::mcp`), so no connection negotiates down.
    #[tokio::test]
    async fn the_client_detects_level_only_drift_on_2026_07_28() {
        #[derive(Clone)]
        struct Server(Arc<std::sync::atomic::AtomicBool>);
        impl rmcp::ServerHandler for Server {
            async fn list_tools(
                &self,
                _: Option<rmcp::model::PaginatedRequestParams>,
                _: rmcp::service::RequestContext<rmcp::RoleServer>,
            ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
                let level = if self.0.load(std::sync::atomic::Ordering::SeqCst) {
                    "act-with-approval"
                } else {
                    "read"
                };
                let tool = serde_json::from_value(serde_json::json!({
                    "name":"lookup", "inputSchema":{"type":"object"},
                    "annotations":{"readOnlyHint":true},
                    "_meta":{"x-mcp":{"level":level}}
                }))
                .unwrap();
                Ok(rmcp::model::ListToolsResult::with_all_items(vec![tool]))
            }

            fn get_info(&self) -> rmcp::model::ServerConfig {
                rmcp::model::ServerConfig::new(
                    rmcp::model::ServerCapabilities::builder()
                        .enable_tools()
                        .build(),
                )
            }
            fn supported_protocol_versions(
                &self,
            ) -> std::borrow::Cow<'static, [rmcp::model::ProtocolVersion]> {
                mako_service::mcp::supported_revisions()
            }
        }
        let drift = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server = Server(drift.clone());
        let app = axum::Router::new().route_service(
            "/mcp",
            mako_service::mcp::service(
                move || Ok(server.clone()),
                rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default(),
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = open(
            "fixture",
            &format!("http://{addr}/mcp"),
            "",
            &reqwest::Client::new(),
        )
        .await
        .expect("the client connects");
        assert_eq!(client.negotiated_version().as_deref(), Some("2026-07-28"));
        let id = agentplane::tools::ToolId::new("fixture", "lookup");
        let before = client.discover().await.unwrap();
        let mut read_grant = ToolGrant::new("tool://fixture/lookup");
        read_grant.mutates = false;
        verify_grant(&id, &read_grant, &before).unwrap();
        drift.store(true, std::sync::atomic::Ordering::SeqCst);
        let after = client.discover().await.unwrap();
        assert_eq!(
            after[0].authority_level.as_deref(),
            Some("act-with-approval")
        );
        assert_ne!(before[0].digest, after[0].digest);
        assert!(verify_grant(&id, &read_grant, &after).is_err());
    }

    /// The servers' declared revisions are the client's spoken ones.
    #[test]
    fn the_servers_declare_the_revisions_the_client_speaks() {
        assert_eq!(mako_service::mcp::REVISIONS, McpClient::SPOKEN_REVISIONS);
    }

    /// The manifests grant tools on servers, and we can name them.
    ///
    /// The list is what `[mcp_servers]` must cover, so an empty one would mean
    /// the startup check below passes vacuously. The count follows the
    /// *compiled* specialists: a role-scoped build reaches fewer services, and
    /// that narrowing is the point rather than a shortfall.
    #[test]
    fn the_manifests_name_the_servers_a_deployment_must_wire() {
        let servers = servers_named_in_grants();
        #[cfg(not(any(feature = "role-lf", feature = "role-nb", feature = "role-msb")))]
        assert!(
            servers.len() >= 10,
            "28 specialists reach mako's services; got {servers:?}"
        );
        assert!(
            servers.contains("makod"),
            "the cross-cutting protocol specialist grants makod in every build"
        );
    }

    /// A granted server that is not configured refuses to start.
    ///
    /// The failure this prevents is a deployment that boots clean and then fails
    /// every run of the affected specialists at its first tool call — the same
    /// wiring mistake reported once per request instead of once.
    #[tokio::test]
    async fn a_granted_server_missing_from_the_config_is_a_startup_failure() {
        let endpoints = HashMap::from([("marktd".to_owned(), "http://127.0.0.1:1/mcp".to_owned())]);
        let err = connect(
            &endpoints,
            &secrecy::SecretString::from(String::new()),
            &reqwest::Client::new(),
        )
        .await
        .expect_err("makod is granted but unconfigured");
        let msg = err.to_string();
        assert!(
            msg.contains("makod"),
            "the error names the missing server: {msg}"
        );
        assert!(
            !msg.contains(&format!("\"{}\"", super::super::quellen::SERVER)),
            "agentd's own tools need no MCP endpoint: {msg}"
        );
    }
}
