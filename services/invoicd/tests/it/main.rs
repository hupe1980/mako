//! Integration tests of `invoicd`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

mod cedar_actions;
mod demo_config;
mod dtm_qualifiers;
mod mcp_round_trips;
mod openapi_coverage;
mod receipts_pg;
mod receiving_has_no_grace;
mod startup;
mod startup_posture;
mod zweite_runde;

async fn pg_pool() -> mako_test_support::postgres::Database {
    let (pool, container) = mako_test_support::postgres::postgres(4).await;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("apply invoicd schema");
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    mako_service::subscriptions::ensure_schema(&pool)
        .await
        .expect("webhook schema");
    (pool, container)
}
