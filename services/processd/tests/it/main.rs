//! Integration tests of `processd`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

mod authorization_guard;
mod demo_config;
#[cfg(feature = "role-lf-gas")]
mod eog_answer_contract;
#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
mod eog_command_contract;
mod esa_pid_contract;
#[cfg(any(
    feature = "role-nb-strom",
    feature = "role-nb-gas",
    feature = "role-msb"
))]
mod feld;
mod former_actions;
mod klaerfall;
mod mcp_round_trips;
mod mcp_route_contract;
mod obs;
mod openapi_coverage;
mod pid_contract;
mod published_config;
mod request_bodies;
mod role_separation;
mod router_builds;
mod schema_enum_guard;
mod shadow_review;
#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
mod sperr;
mod sql_integration;
mod startup_posture;

async fn pg_pool(max_connections: u32) -> mako_test_support::postgres::Database {
    let (pool, container) = mako_test_support::postgres::postgres(max_connections).await;
    processd::pg::MIGRATOR
        .run(&pool)
        .await
        .expect("apply processd schema");
    (pool, container)
}
