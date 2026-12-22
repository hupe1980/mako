//! Integration tests of `netzbilanzd`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

mod authorization_guard;
mod bilanzausgleich_pg;
mod demo_config;
mod documented_examples;
mod hydrogen_pg;
mod invoice_drafts_pg;
mod mabis;
mod mcp_round_trips;
mod openapi_coverage;
mod router_builds;
mod schema_enum_guard;
mod zahlungsziel;

async fn pg_pool() -> mako_test_support::postgres::Database {
    let (pool, container) = mako_test_support::postgres::postgres(4).await;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("apply netzbilanzd schema");
    (pool, container)
}
