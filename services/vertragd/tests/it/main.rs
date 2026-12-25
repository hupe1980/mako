//! Integration tests of `vertragd`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

mod aufbewahrung;
mod authorization_guard;
mod bo4e_bodies;
mod contract_tests;
mod demo_config;
mod dispatch_integration;
mod identitaet_body;
mod inbound_marker;
mod mcp_round_trips;
mod online_vertragsschluss;
mod openapi_coverage;
mod processd_supply_contract;
mod router_builds;
mod sales_edge;
mod schema_enum_guard;
mod seed_payloads;
mod vertragsstornierung;
mod webhooks;

/// Export only synthetic outbox rows for the cross-repository inbox test.
async fn capture_sales_events(pool: &sqlx::PgPool) {
    let Some(directory) = std::env::var_os("MAKO_SALES_FIXTURES") else {
        return;
    };
    let events: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT envelope FROM event_outbox WHERE kind <> 'command'
         AND envelope->'data'->>'profile' IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(!events.is_empty(), "expected a mapped event in the outbox");
    for event in events {
        let id = event["id"].as_str().unwrap();
        let body = serde_json::to_string(&event).unwrap();
        let headers = mako_service::webhook::headers(
            b"an-event-secret-of-at-least-32-bytes",
            id,
            time::macros::date!(2026 - 07 - 01)
                .midnight()
                .assume_utc()
                .unix_timestamp(),
            body.as_bytes(),
        )
        .unwrap();
        let fixture = serde_json::json!({"body": body, "headers": headers});
        let path = std::path::Path::new(&directory)
            .join(format!("{}.json", uuid::Uuid::parse_str(id).unwrap()));
        std::fs::write(path, serde_json::to_vec(&fixture).unwrap()).unwrap();
    }
}
