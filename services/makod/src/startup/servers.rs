//! Assembly of the three listening ports.
//!
//! Each `serve_*` function builds its router, binds its socket, and spawns the
//! serving task, returning the `JoinHandle` so the shutdown path can join it
//! before the event store is closed.
//!
//! ## Why these live here
//!
//! They were inline in `async_main`, which made that function long enough that
//! the boot *order* — the part that actually carries meaning, because `--check`
//! exits partway through it — was buried under three hundred lines of state
//! construction. Splitting them out leaves `async_main` reading as the sequence
//! it documents.
//!
//! ## Shared invariants
//!
//! - Health routes are merged **before** any `layer`, so probes are neither
//!   authenticated nor rate-limited (see [`crate::health::is_health_path`]).
//! - `Router::layer` wraps only what is already merged, so every `.layer` call
//!   comes last; merging a route afterwards would leave it untraced.
//! - Every port is served with `into_make_service_with_connect_info`, because
//!   the rate limiters key on the peer address.

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context as _;
use edi_energy::Platform;
use mako_engine::{
    ids::TenantId,
    store_slatedb::{SlateDbDeadLetterSink, SlateDbInboxStore, SlateDbStore},
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::{
    api::{
        edifact_api, einrichtung_api, format_impact_api, invoic_api, malo_admin_api, mcp_server,
        metrics_api, migration_api, openapi, partner_api,
    },
    cedar_authz::CedarAuthorizer,
    commands_api, contrl_ack, health, ingest_dispatcher, malo_cache, malo_sync,
    party_registry::MpIdRegistry,
    transport::{as4_ingest, webdienste},
};

/// State every port needs, built once in `async_main` and shared by reference.
pub(crate) struct ServerDeps {
    pub simulated: Option<Arc<crate::api::dev_clock::SimulatedClock>>,
    pub store: SlateDbStore,
    pub pid_router: mako_engine::pid_router::PidRouter,
    pub mp_id_registry: Arc<MpIdRegistry>,
    /// `[deployment] tenant`.
    pub tenant: Arc<str>,
    /// Derived from `tenant`. `makod` is single-tenant, so it is computed once
    /// here rather than re-derived at each call site.
    pub tenant_id: TenantId,
    pub cedar: Arc<CedarAuthorizer>,
    pub platform: Arc<Platform>,
    pub health_state: health::HealthState,
    pub shutdown_token: CancellationToken,
    pub ingest_dispatcher: Arc<ingest_dispatcher::EdifactIngestDispatcher>,
    /// Durable dead-letter sink. Both ingest paths share it: a message rejected
    /// at the REST boundary is as much a § 147 AO record as one that arrived
    /// over AS4.
    pub dead_letter_sink: SlateDbDeadLetterSink,
}

impl ServerDeps {
    /// A `ContrlAckService` for this tenant.
    fn contrl_ack(&self) -> Arc<contrl_ack::ContrlAckService> {
        Arc::new(contrl_ack::ContrlAckService::new(
            Arc::new(self.store.clone()),
            self.tenant_id,
            Arc::clone(&self.mp_id_registry),
        ))
    }

    /// The ingest state shared by the REST and AS4 EDIFACT entry points.
    ///
    /// `cedar` differs between them — the REST port authenticates its caller,
    /// while the AS4 port has already authenticated the *envelope* via
    /// WS-Security and passes an unauthenticated authorizer.
    fn ingest_state(
        &self,
        cedar: Arc<CedarAuthorizer>,
        max_body_bytes: usize,
        contrl_ack: Option<Arc<contrl_ack::ContrlAckService>>,
    ) -> Arc<edifact_api::EdifactApiState> {
        Arc::new(edifact_api::EdifactApiState {
            platform: Arc::clone(&self.platform),
            pid_router: self.pid_router.clone(),
            mp_id_registry: Arc::clone(&self.mp_id_registry),
            cedar,
            max_body_bytes,
            partner_store: Some(Arc::new(self.store.as_partner_store())),
            tenant_id: self.tenant_id,
            dl_sink: Arc::new(self.dead_letter_sink.clone()),
            dispatcher: Some(Arc::clone(&self.ingest_dispatcher)),
            contrl_ack,
        })
    }
}

/// Bind `addr` and spawn `app` on it, shutting down with the token.
///
/// `name` appears in the error log; it is the only thing that differs between
/// the three otherwise identical serve loops.
async fn bind_and_spawn(
    name: &'static str,
    addr: SocketAddr,
    app: axum::Router,
    shutdown: CancellationToken,
) -> anyhow::Result<JoinHandle<()>> {
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("{name} server bind {addr}"))?;
    Ok(spawn_bound(name, listener, app, shutdown))
}

fn spawn_bound(
    name: &'static str,
    listener: tokio::net::TcpListener,
    app: axum::Router,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        // `into_make_service_with_connect_info` supplies the peer address the
        // rate limiters key on.
        if let Err(e) = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
        {
            tracing::error!(error = %e, "{name} server error");
        }
    })
}

// ── HTTP REST API (:8080) ─────────────────────────────────────────────────────

/// Everything the REST port needs beyond [`ServerDeps`].
pub(crate) struct HttpServerConfig<'a> {
    pub addr: SocketAddr,
    pub max_body_bytes: usize,
    pub snapshot_interval: u64,
    /// Marktrollen this instance accepts commands for; a command for any other
    /// role is refused with 422.
    pub marktrollen: Vec<String>,
    pub malo_cache: Arc<malo_cache::SlateDbMaloCache>,
    pub marktd_client: Option<Arc<mako_markt::marktd_client::MarktdClient>>,
    /// The marktd fan-out receiver that keeps the MaLo cache current, mounted
    /// at [`malo_sync::WEBHOOK_PATH`] when `[marktd]` is configured.
    pub malo_sync: Option<Arc<malo_sync::MaloSync>>,
    /// `--as4-partner MP-ID=URL` pairs, bootstrapped into the durable partner
    /// store on first start.
    pub as4_partner: &'a [String],
    /// Surfaced by the metrics API so an operator can tell a volatile
    /// development instance from a durable one.
    pub volatile_mode: bool,
    /// The configuration findings and policy report built at boot.
    pub einrichtung: Arc<mako_service::setup::Einrichtung>,
    /// `[[einrichtung.dienst]]`, asked by `GET /admin/einrichtung/deployment`.
    pub einrichtung_dienste: Vec<mako_service::setup::Dienst>,
    /// The AS4 certificates' expiry, re-read while running; `None` without
    /// AS4.
    pub zertifikate: Option<Arc<crate::zertifikat_monitor::ZertifikatMonitor>>,
    /// `[format_impact]`; `None` answers the impact route
    /// `format_impact_not_configured`.
    pub format_impact: Option<crate::format_impact::FormatImpactConfig>,
}

/// Build and start the HTTP REST API server.
///
/// This port carries the ERP command gateway, the admin APIs, the MCP endpoint
/// and the OpenAPI spec. It is always authenticated — the preflight refuses to
/// start it without an API key or an OIDC issuer.
pub(crate) async fn serve_http(
    deps: &ServerDeps,
    cfg: HttpServerConfig<'_>,
) -> anyhow::Result<[JoinHandle<()>; 2]> {
    let api_state = deps.ingest_state(
        Arc::clone(&deps.cedar),
        cfg.max_body_bytes,
        Some(deps.contrl_ack()),
    );

    let admin_state = Arc::new(malo_admin_api::MaloAdminState {
        cache: (*cfg.malo_cache).clone(),
        cedar: Arc::clone(&deps.cedar),
        tenant_id: deps.tenant.to_string(),
    });

    let partner_store = deps.store.as_partner_store();
    partner_api::seed_from_config(&partner_store, deps.tenant_id, cfg.as4_partner)
        .await
        .context("seeding partner store from config")?;
    let partner_admin_state = Arc::new(partner_api::PartnerAdminState {
        store: partner_store,
        tenant_id: deps.tenant_id,
        cedar: Arc::clone(&deps.cedar),
        platform: Arc::clone(&deps.platform),
    });

    let commands_state = Arc::new(commands_api::CommandsApiState {
        tenant_id: deps.tenant_id,
        tenant: deps.tenant.to_string(),
        parties: Arc::clone(&deps.mp_id_registry),
        configured_marktrollen: cfg.marktrollen,
        max_body_bytes: cfg.max_body_bytes,
        snapshot_interval: cfg.snapshot_interval,
        cedar: Arc::clone(&deps.cedar),
        store: Arc::new(deps.store.clone()),
        snapshot_store: deps.store.as_snapshot_store(),
        malo_cache: Arc::clone(&cfg.malo_cache),
        maloid_result_cache: malo_cache::MaloIdentResultCache::new(deps.store.clone()),
        // Konfigurationsprodukt guard — enabled when --marktd-url is set.
        // Falls back to `None` (guard disabled) when not configured.
        marktd_client: cfg.marktd_client,
    });

    let metrics_state = Arc::new(
        metrics_api::MetricsState::new(
            deps.store.clone(),
            Arc::clone(&deps.cedar),
            deps.tenant.to_string(),
        )
        .with_volatile_mode(cfg.volatile_mode)
        .with_zertifikate(cfg.zertifikate.clone()),
    );

    let migration_state = Arc::new(migration_api::MigrationApiState {
        store: Arc::new(deps.store.clone()),
        cedar: Arc::clone(&deps.cedar),
        tenant: deps.tenant.to_string(),
    });

    let einrichtung_state = Arc::new(einrichtung_api::EinrichtungState {
        einrichtung: cfg.einrichtung,
        dienste: cfg.einrichtung_dienste,
        http: mako_service::http::default_client(),
        cedar: Arc::clone(&deps.cedar),
        tenant: deps.tenant.to_string(),
        zertifikate: cfg.zertifikate,
    });

    let format_impact = cfg.format_impact.map(|config| {
        Arc::new(crate::format_impact::FormatImpactState {
            config,
            own_mp_ids: deps
                .mp_id_registry
                .own_mp_ids()
                .map(str::to_owned)
                .collect(),
        })
    });
    let format_impact_state = Arc::new(format_impact_api::FormatImpactApiState {
        impact: format_impact.clone(),
        cedar: Arc::clone(&deps.cedar),
        tenant: deps.tenant.to_string(),
    });

    mcp_server::MakodMcpHandler::validate_tools()?;
    let mcp_state = Arc::new(mcp_server::MakodMcpState {
        tenant: deps.tenant.to_string(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        cedar: Arc::clone(&deps.cedar),
        commands: Arc::clone(&commands_state),
        malo_cache: Arc::clone(&cfg.malo_cache),
        partner_store: Arc::new(deps.store.as_partner_store()),
        process_store: Arc::new(deps.store.clone()),
        deadline_store: deps.store.as_deadline_store(),
        policy: Arc::new(einrichtung_state.einrichtung.policy.clone()),
        einrichtung: Arc::clone(&einrichtung_state),
        format_impact,
    });

    let invoic_api_state = Arc::new(invoic_api::InvoicApiState {
        store: Arc::new(deps.store.clone()),
        tenant_id: deps.tenant_id,
        cedar: Arc::clone(&deps.cedar),
        tenant: deps.tenant.to_string(),
    });

    let mut app = edifact_api::router(api_state);
    // Authenticated by the fan-out's Standard Webhooks signature, not a bearer
    // token: marktd holds a signing secret per subscriber and no makod key.
    if let Some(sync) = cfg.malo_sync {
        app = app.merge(malo_sync::router(sync));
    }
    // Every `/api/v1` route with its document entry: a route cannot be
    // mounted without one (`cargo xtask check-openapi-routes`).
    let (api, doc) = openapi::api_router(
        commands_state,
        invoic_api_state,
        Arc::clone(&einrichtung_state),
        format_impact_state,
        Arc::new(crate::api::dev_clock::ClockState {
            simulated: deps.simulated.clone(),
            cedar: deps.cedar.clone(),
            tenant: deps.tenant.to_string(),
        }),
    )
    .split_for_parts();
    let app = app
        .merge(api)
        .merge(malo_admin_api::router(admin_state))
        .merge(partner_api::router(partner_admin_state))
        .merge(migration_api::router(migration_state))
        .merge(einrichtung_api::router(einrichtung_state))
        .merge(mcp_server::router(mcp_state, deps.shutdown_token.clone()))
        .merge(health::router(deps.health_state.clone()))
        .merge(mako_service::openapi::serve(doc))
        // Per-peer rate limit, the same GCRA policy the AS4 and API-Webdienste
        // ports carry. The port is authenticated, but a holder of one valid key
        // could still exhaust the event-store write budget through the command
        // API or the MCP endpoint.
        .layer(axum::middleware::from_fn(as4_ingest::rate_limit_middleware))
        // W3C trace-context capture for end-to-end tracing. `Router::layer`
        // wraps only the routes already merged, so these must come last:
        // anything merged after the trace layer runs untraced.
        .layer(axum::middleware::from_fn(super::trace_ctx_middleware));

    info!(
        addr         = %cfg.addr,
        max_body_mib = cfg.max_body_bytes / (1024 * 1024),
        "HTTP REST API listening",
    );
    let operations = mako_service::service::operations_listener().await?;
    let probes = axum::Router::new()
        .route("/livez", axum::routing::get(health::live))
        .route("/readyz", axum::routing::get(health::ready))
        .with_state(deps.health_state.clone());
    let ops = metrics_api::router(metrics_state)
        .layer(axum::middleware::from_fn(as4_ingest::rate_limit_middleware))
        .merge(probes)
        .merge(health::router(deps.health_state.clone()))
        .layer(axum::middleware::from_fn(super::trace_ctx_middleware));
    Ok([
        bind_and_spawn("HTTP", cfg.addr, app, deps.shutdown_token.clone()).await?,
        spawn_bound("operations", operations, ops, deps.shutdown_token.clone()),
    ])
}

// ── AS4 inbound (:4080) ───────────────────────────────────────────────────────

/// Everything the AS4 port needs beyond [`ServerDeps`].
pub(crate) struct As4ServerConfig {
    pub addr: SocketAddr,
    /// One client per local MP-ID, built and checked by the preflight.
    pub clients: crate::as4_clients::As4Clients,
    /// The dedup store of every inbox.
    pub inbox_store: SlateDbInboxStore,
}

/// Build and start the AS4/ebMS3 inbound transport.
///
/// The mandatory production transport for BDEW MaKo since 2024-04-01
/// (electricity) / 2025-04-01 (gas). Each local MP-ID is served at
/// `/as4/inbox/<MP-ID>`.
pub(crate) async fn serve_as4(
    deps: &ServerDeps,
    cfg: As4ServerConfig,
) -> anyhow::Result<JoinHandle<()>> {
    // The AS4 envelope is authenticated by WS-Security, not by a bearer token,
    // so the ingest path behind it carries an unauthenticated authorizer.
    let ingest_state = deps.ingest_state(
        Arc::new(
            CedarAuthorizer::unauthenticated()
                .expect("CedarAuthorizer::unauthenticated is infallible"),
        ),
        usize::try_from(mako_as4::constants::MAX_MESSAGE_BYTES).unwrap_or(usize::MAX),
        Some(deps.contrl_ack()),
    );
    let evidence = crate::as4_evidence::As4Evidence::new(deps.store.clone(), deps.tenant_id);
    let clients = cfg.clients.clone();
    let app = as4_ingest::router(&cfg.clients, cfg.inbox_store, |mp_id| {
        Arc::new(
            as4_ingest::BdewAs4IngestHandler::new(
                Arc::clone(&ingest_state),
                mp_id,
                clients.clone(),
                evidence.clone(),
            )
            .with_contrl_ack(deps.contrl_ack()),
        )
    })
    .merge(health::router(deps.health_state.clone()))
    // OWASP A05 — per-peer and per-sender GCRA limits before any cryptography.
    .layer(axum::middleware::from_fn(
        as4_ingest::as4_rate_limit_middleware,
    ))
    // W3C trace-context capture for end-to-end tracing.
    .layer(axum::middleware::from_fn(super::trace_ctx_middleware));

    let inboxes: Vec<String> = cfg
        .clients
        .mp_ids()
        .iter()
        .map(|mp_id| as4_ingest::inbox_path(mp_id))
        .collect();
    info!(
        addr    = %cfg.addr,
        inboxes = ?inboxes,
        "AS4 inbound transport listening (BDEW MaKo mandatory since 2024-04-01)",
    );
    bind_and_spawn("AS4", cfg.addr, app, deps.shutdown_token.clone()).await
}

// ── API-Webdienste Strom (:8090) ──────────────────────────────────────────────

/// Everything the API-Webdienste port needs beyond [`ServerDeps`].
pub(crate) struct WebdiensteServerConfig {
    pub addr: SocketAddr,
    pub max_body_bytes: usize,
    /// Drops the auth layer. Only sound behind a proxy that terminates mTLS
    /// with the BDEW PKI CA and enforces access there.
    pub allow_unauthenticated: bool,
    /// Take the caller's Marktpartner-ID from `x-mako-client-mp-id`.
    ///
    /// Only sound where a proxy sets that header and strips any copy the client
    /// sent; otherwise the value is the caller's own claim about who it is.
    pub trust_client_mp_id_header: bool,
}

/// Build and start the BDEW API-Webdienste Strom server.
///
/// This port carries iMSys Steuerbefehle — the REST/JSON path by which a
/// Steuerbefehl reaches a controllable consumption device — so the BDEW
/// specification requires authenticated access.
pub(crate) async fn serve_webdienste(
    deps: &ServerDeps,
    cfg: WebdiensteServerConfig,
) -> anyhow::Result<JoinHandle<()>> {
    let handler = Arc::new(webdienste::MakodApiHandler {
        store: deps.store.clone(),
        tenant_id: deps.tenant_id,
    });

    let auth = if cfg.allow_unauthenticated {
        tracing::warn!(
            addr = %cfg.addr,
            "--webdienste-allow-unauthenticated: API-Webdienste Strom port has NO \
             authentication. Only acceptable behind a proxy that terminates mTLS \
             with the BDEW PKI CA.",
        );
        None
    } else {
        Some(webdienste::WebdiensteAuthState {
            cedar: Arc::clone(&deps.cedar),
            tenant: Arc::clone(&deps.tenant),
        })
    };

    let app = webdienste::build_app(
        handler,
        auth,
        cfg.max_body_bytes,
        cfg.trust_client_mp_id_header,
    )
    .merge(health::router(deps.health_state.clone()))
    // Per-peer rate limit, same GCRA policy as the AS4 port, and W3C
    // trace-context capture. Merged routes first: `Router::layer` wraps only
    // what is already in the router.
    .layer(axum::middleware::from_fn(as4_ingest::rate_limit_middleware))
    .layer(axum::middleware::from_fn(super::trace_ctx_middleware));

    info!(
        addr = %cfg.addr,
        primary_mp_id = deps.mp_id_registry.primary_mp_id(),
        "API-Webdienste Strom server listening (MaLo Identification active)",
    );
    bind_and_spawn("API-Webdienste", cfg.addr, app, deps.shutdown_token.clone()).await
}
