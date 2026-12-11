//! Integration tests of `edmd`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

mod cedar_policy;
mod demo_config;
mod kafka_ingest;
mod mcp_round_trips;
mod meterstore_integration;
mod openapi_coverage;
mod router_builds;
mod schema_code_guard;
mod seed_payloads;
mod sharing_participation;

/// The throwaway server provides plaintext PostgreSQL to the meterstore tiers.
async fn postgres(
    max_connections: u32,
) -> (
    sqlx::PgPool,
    String,
    testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>,
) {
    use sqlx::ConnectOptions as _;
    let (pool, pg) = mako_test_support::postgres::postgres(max_connections).await;
    let url = (*pool.connect_options())
        .clone()
        .ssl_mode(sqlx::postgres::PgSslMode::Disable)
        .to_url_lossy()
        .to_string();
    (pool, url, pg)
}
