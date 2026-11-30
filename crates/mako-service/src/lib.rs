//! Shared service infrastructure for mako daemons.
//!
//! The one entry point most services need is [`run`] — it owns the whole daemon
//! lifecycle (tracing, tuned pool, migrations, real readiness, graceful serve),
//! so a `main` is just `run::<MyDaemon>().await`. See [`service`].
//!
//! The rest are composable pieces:
//! - [`service`] — the [`Daemon`] trait + [`run`] lifecycle owner
//! - [`config`] — layered TOML/env config ([`load_config`], [`DatabaseConfig`])
//! - [`error`] — shared [`ApiError`] / [`ApiResult`] with `IntoResponse`
//! - [`cloudevent`] — canonical `CloudEvent` envelope + signed publisher
//! - [`outbox`] — transactional outbox (persist-before-dispatch) + drain worker
//! - [`befund`] — configuration findings ([`befund::Befund`]) every
//!   [`Daemon::validate`] returns, all of them, with path and source
//! - [`mod@einrichtung`] — a daemon's readiness report, `GET /admin/einrichtung`,
//!   and the deployment-wide checklist across daemons
//! - [`policy`] — operator policy settings ([`policy::PolicyChoice`]), the
//!   report the runner logs, exports and records, and `GET /api/v1/policy`
//! - [`webhook`] — the one HMAC-SHA256 signer/verifier
//! - [`openapi`] — `ApiError` as a schema component, the served and committed document
//! - [`page`] — keyset pagination: `limit`, `cursor`, [`page::Page`]
//! - [`ServiceBuilder`] — composable Axum router builder (infra routes)
//! - [`health`] — `/health/live` and `/health/ready` route helpers
//! - [`telemetry`] — structured logging + optional OpenTelemetry OTLP export
//! - [`cedar`] — Cedar ABAC policy enforcement (feature-gated: `cedar`)
//! - [`oidc`] — OIDC/JWT verification + `Claims` Axum extractor (feature-gated: `oidc`)
//! - [`metrics`] — Prometheus `/metrics` handler + middleware (feature-gated: `metrics`)
//! - [`rate_limit`] — Tower rate-limiter config (feature-gated: `rate-limit`)

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::needless_pass_by_value,
    clippy::large_futures,
    clippy::manual_let_else,
    clippy::items_after_statements,
    clippy::module_name_repetitions,
    clippy::must_use_candidate,
    clippy::doc_markdown,
    reason = "pedantic categories this crate does not adopt; pedantic stays on for everything else"
)]

pub mod befund;
pub mod builder;
pub mod cloudevent;
pub mod config;
pub mod dates;
pub mod einrichtung;
pub mod error;
pub mod headers;
pub mod health;
pub mod http;
pub mod json;
pub mod market_reference;
pub mod mcp_snapshot;
pub mod openapi;
pub mod page;

#[cfg(feature = "mcp")]
pub mod mcp;
pub mod outbox;
pub mod policy;
pub mod schema_check;
pub mod service;
pub mod shutdown;
pub mod sql;
pub mod telemetry;
pub mod webhook;

/// Single-runner advisory locks for periodic background workers.
pub mod worker_lock;

/// Unified MCP server authentication (OIDC+Cedar, API-key, dev mode).
/// Feature-gated: requires both `cedar` and `oidc` features.
#[cfg(all(feature = "cedar", feature = "oidc"))]
pub mod mcp_auth;

/// Schema-validated Cedar engine with named-key / OIDC bearer authentication.
/// Feature-gated: requires both `cedar` and `oidc` features.
#[cfg(all(feature = "cedar", feature = "oidc"))]
pub mod cedar_schema;

// Webhook subscriptions on the service's `event_outbox`; requires both `cedar`
// and `oidc`.
#[cfg(all(feature = "cedar", feature = "oidc"))]
pub mod subscriptions;

#[cfg(feature = "cedar")]
pub mod cedar;

#[cfg(feature = "oidc")]
pub mod oidc;

#[cfg(feature = "metrics")]
pub mod metrics;

#[cfg(feature = "rate-limit")]
pub mod rate_limit;

pub use befund::{Befund, Schwere};
pub use builder::ServiceBuilder;
pub use cloudevent::{
    CloudEvent, EventPayload, PublishError, post_ce_for_reply, post_ce_with_retry, source,
};
pub use config::{
    ConfigError, ConfigFile, ConfigProblem, DatabaseConfig, HttpConfig, load_config,
    load_config_file,
};
pub use error::{ApiError, ApiResult, UpstreamFailure};
pub use json::{DETAIL_SENTINEL, Json, Lenient, from_value as json_from_value, nur_json};
pub use service::{
    Daemon, Listener, ServiceConfig, ServiceContext, check_config, einrichtung, run, serve,
    validate_config,
};
#[cfg(feature = "testing")]
pub use service::{build_for_test, build_for_test_on};
pub use telemetry::{
    ExtraLayer, LogFormat, OtelConfig, OtelGuard, init_tracing, init_tracing_from_env,
    init_tracing_from_env_with, init_tracing_with,
};

#[cfg(feature = "metrics")]
pub use metrics::init_metrics;

#[cfg(feature = "rate-limit")]
pub use rate_limit::RateLimitConfig;

/// Format an external text cell for a delimited spreadsheet export.
#[must_use]
pub fn spreadsheet_cell(text: &str, delimiter: char) -> String {
    let neutral = if text.starts_with(['=', '+', '-', '@', '\t', '\r', '\n']) {
        format!("'{text}")
    } else {
        text.to_owned()
    };
    if neutral.contains([delimiter, '"', '\n', '\r']) {
        format!("\"{}\"", neutral.replace('"', "\"\""))
    } else {
        neutral
    }
}
