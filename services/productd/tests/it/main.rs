//! Integration tests of `productd`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

mod angebot_acceptance;
mod angebot_conformance;
mod angebot_pricing;
mod authorization_guard;
mod bo4e_angebot;
mod bo4e_conformance;
mod catalog_integration;
mod demo_config;
mod endkunden_angebot;
mod mcp_round_trips;
mod openapi_coverage;
mod router_builds;
mod schema_enum_guard;
mod seed_payloads;
mod tariff_tests;
mod webhooks;

async fn catalog_database() -> mako_test_support::postgres::Database {
    let (pool, container) = mako_test_support::postgres::postgres(5).await;
    sqlx::raw_sql(include_str!("../../migrations/0001_schema.sql"))
        .execute(&pool)
        .await
        .expect("apply productd schema");
    (pool, container)
}
