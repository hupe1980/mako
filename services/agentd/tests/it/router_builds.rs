//! The router builds the way `mako_service::run` mounts it.
//!
//! `build` runs with a minimal configuration and a journal in a scratch
//! directory, and the runner's infra routes are merged in exactly as at boot —
//! so a route axum refuses, a merge collision with the runner's `/metrics` or
//! `/health/*`, or a `build` that panics fails `cargo test` instead of the
//! container start. Each service advertises its integrated tool snapshot.

#[derive(Clone)]
struct Inventory(Vec<rmcp::model::Tool>);

impl rmcp::ServerHandler for Inventory {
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

    async fn list_tools(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        Ok(rmcp::model::ListToolsResult::with_all_items(self.0.clone()))
    }
}

async fn mcp() -> String {
    let mut app = axum::Router::new();
    let servers = agentd::plane::tools::servers_named_in_grants();
    let mut endpoints = Vec::new();
    for name in servers.iter().filter(|name| name.as_str() != "agentd") {
        endpoints.push(name);
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(name)
            .join("mcp.snapshot.json");
        let inventory = Inventory(serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap());
        let service = mako_service::mcp::service(move || Ok(inventory.clone()), Default::default());
        app = app.route_service(&format!("/mcp/{name}"), service);
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    endpoints
        .into_iter()
        .map(|name| format!(r#"{name} = "http://{addr}/mcp/{name}""#))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The router `build` returns under a minimal dev-mode configuration, with
/// every specialist activated and the runner's infra routes merged in.
pub(super) async fn built_app() -> axum::Router {
    let mcp = mcp().await;
    let dir = std::env::temp_dir().join(format!("agentd-startup-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let journal = dir.join("journal.redb");
    let cfg = toml::from_str(&format!(
        r#"
tenant = "9900357000004"
allow_insecure_no_auth = true
mcp_api_key = "test"
inbound_hmac_secret = "signed-delivery-test-key"
[journal]
backend = "redb"
path = "{}"
[mcp_servers]
{mcp}
[providers.anthropic]
backend = "anthropic"
api_key = "test"
[bundled_agents]
enable_all = true
"#,
        journal.display(),
    ))
    .expect("the configuration parses");
    let built = mako_service::build_for_test::<agentd::Agentd>(cfg).await;
    std::fs::remove_dir_all(&dir).ok();
    built.expect("the router builds")
}

#[tokio::test]
async fn the_router_builds_as_the_runner_mounts_it() {
    let app = built_app().await;

    // The operator policy and the configuration findings are served
    // read-only, through the same verifier as every other route.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    for path in ["/api/v1/policy", "/admin/einrichtung"] {
        let resp = reqwest::get(format!("http://{addr}{path}"))
            .await
            .expect("the request is answered");
        assert_eq!(resp.status(), 200, "{path}");
    }
}

#[tokio::test]
async fn signed_identity_is_checked_before_agent_admission() {
    let app = built_app().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/webhook", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    for (tenant, id, status, code) in [
        ("9900357000004", "other", 400, "webhook_id_mismatch"),
        ("other", "one", 403, "event_tenant_mismatch"),
    ] {
        let body = serde_json::to_vec(&serde_json::json!({
            "specversion":"1.0","id":"one","type":"test.event","source":mako_service::source("marktd",tenant),"data":{}
        })).unwrap();
        let mut request = client
            .post(&url)
            .header("content-type", "application/cloudevents+json");
        for (header, value) in mako_service::webhook::configured_headers(
            "signed-delivery-test-key",
            id,
            time::OffsetDateTime::now_utc().unix_timestamp(),
            &body,
        )
        .unwrap()
        {
            request = request.header(header, value);
        }
        let response = request.body(body).send().await.unwrap();
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["code"],
            code
        );
    }
    server.abort();
}
