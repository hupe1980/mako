//! processd's one `POST /webhook`, against real PostgreSQL: a single delivery
//! reaches every module whose types it matches.
//!
//! One subscription carries the union of what the decision modules, the
//! process read model and the Sperrauftrag queue read, so `marktd` delivers a
//! `de.mako.engine.process.initiated` once. These pin that the one delivery projects
//! the process **and** hands it on — to the Sperrauftrag queue for an ORDERS
//! 17115, to the NB Anmeldung module for a 55001.

use std::sync::{Arc, Mutex};

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const OWN: &str = "9900357000004";

/// A `marktd` that refuses every read with `503` and records what was asked.
async fn unavailable_marktd() -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let log = Arc::clone(&log);
        async move {
            log.lock().expect("lock").push(uri.path().to_owned());
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen)
}

/// processd, built the way the runner builds it, serving on a free port.
async fn processd(pool: sqlx::PgPool, marktd: &str) -> String {
    let cfg: processd::config::Config = serde_json::from_value(serde_json::json!({
        "allow_insecure_no_auth": true,
        "webhook":{"inbound_secret":"dev-processd-webhook-secret"},
        "http": {},
        "database": { "url": "postgres://unused/processd" },
        "identity": { "tenant": OWN, "nb_mp_ids": [OWN], "verbundene_lieferanten": [] },
        "makod": { "url": marktd, "api_key": "test" },
        "marktd": { "url": marktd, "api_key": "test" },
    }))
    .expect("the configuration parses");
    let app = mako_service::build_for_test_on::<processd::Processd>(cfg, pool)
        .await
        .expect("processd builds");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

fn initiated(process: &str, pid: u32, data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "specversion": "1.0",
        "id": format!("evt-{process}"),
        "source": mako_service::source("marktd",OWN),
        "dataclassification": "confidential", "dataregulation": "GDPR", "datacategory": "standard",
        "type": mako_events::mako::PROCESS_INITIATED,
        "subject": process,
        "time": OffsetDateTime::now_utc().format(&Rfc3339).expect("rfc3339"),
        "makopid": pid,
        "data": data,
    })
}

async fn post(base: &str, event: &serde_json::Value) -> reqwest::StatusCode {
    let body = serde_json::to_vec(event).unwrap();
    let mut request = reqwest::Client::new().post(format!("{base}/webhook"));
    for (header, value) in mako_service::webhook::configured_headers(
        "dev-processd-webhook-secret",
        event["id"].as_str().unwrap(),
        OffsetDateTime::now_utc().unix_timestamp(),
        &body,
    )
    .unwrap()
    {
        request = request.header(header, value);
    }
    request
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .expect("webhook reachable")
        .status()
}

async fn projected_pid(pool: &sqlx::PgPool, process: &str) -> Option<i32> {
    sqlx::query_scalar("SELECT pid FROM process_projections WHERE process_id = $1::uuid")
        .bind(process)
        .fetch_optional(pool)
        .await
        .expect("projection read")
}

/// An ORDERS 17115 delivered once opens the projection row and the work order;
/// delivered again, it opens neither a second time.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn one_sperrauftrag_delivery_projects_and_queues() {
    let (pool, _pg) = mako_test_support::postgres::postgres(4).await;
    let (marktd, _) = unavailable_marktd().await;
    let base = processd(pool.clone(), &marktd).await;
    let process = "00000000-0000-4000-8000-0000000017a1";
    let mut event = initiated(
        process,
        17_115,
        serde_json::json!({
            "malo_id": "51238696012",
            "lf_mp_id": "9900012345678",
            "ausfuehrung_am": "20260901",
        }),
    );

    let mut foreign = event.clone();
    foreign["source"] = mako_service::source("edmd", OWN).into();
    assert_eq!(
        post(&base, &foreign).await,
        reqwest::StatusCode::UNAUTHORIZED
    );
    let mut conflict = event.clone();
    conflict["data"]["pid"] = serde_json::json!(17116);
    assert_eq!(
        post(&base, &conflict).await,
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );
    event["time"] = serde_json::Value::Null;
    assert_eq!(post(&base, &event).await, reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(projected_pid(&pool, process).await, None);
    event["time"] = "2026-08-13T22:30:00Z".into();
    assert_eq!(post(&base, &event).await, reqwest::StatusCode::CREATED);
    assert_eq!(projected_pid(&pool, process).await, Some(17_115));
    let orders: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sperr_orders WHERE process_id = $1")
        .bind(process)
        .fetch_one(&pool)
        .await
        .expect("orders");
    assert_eq!(orders, 1, "one delivery opens one work order");

    // AS4 ReceptionAwareness and the fan-out both redeliver.
    assert_eq!(post(&base, &event).await, reqwest::StatusCode::NO_CONTENT);
    let rows: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM sperr_orders) + (SELECT COUNT(*) FROM process_projections)",
    )
    .fetch_one(&pool)
    .await
    .expect("counts");
    assert_eq!(
        rows, 2,
        "a redelivery duplicates neither the order nor the projection"
    );
    let (id, tenant, received, within, latest): (uuid::Uuid, String, time::OffsetDateTime, bool, time::Date) = sqlx::query_as(
        "SELECT id, tenant, created_at, vorlauffrist_eingehalten, vorlauffrist_spaetester_ut FROM sperr_orders WHERE process_id = $1"
    ).bind(process).fetch_one(&pool).await.unwrap();
    assert_eq!(received, time::macros::datetime!(2026-08-13 22:30 UTC));
    assert_eq!(latest, time::macros::date!(2026 - 08 - 14));
    assert!(within);
    use processd::{config::ProcessdPolicy, sperr::pg};
    let row = pg::fetch_order_pg(&pool, id, &tenant)
        .await
        .unwrap()
        .unwrap();
    let view = pg::SperrOrderView::new(row, &ProcessdPolicy::default().msb_vorlauf_lesart);
    assert_eq!(
        view.msb_fenster.unwrap().fruehester_sperrtermin,
        time::macros::date!(2026 - 08 - 24)
    );
}

/// A GPKE Anmeldung delivered once is projected **and** reaches the NB module.
///
/// `marktd` is down, so the NB module cannot decide and the delivery is not
/// acknowledged — the fan-out will redeliver. The projection was written
/// first and survives, and the NB module is the one that asked `marktd` for
/// the Marktlokation's supply status.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn one_anmeldung_delivery_projects_and_reaches_the_nb_module() {
    let (pool, _pg) = mako_test_support::postgres::postgres(4).await;
    let (marktd, asked) = unavailable_marktd().await;
    let base = processd(pool.clone(), &marktd).await;
    let process = "00000000-0000-4000-8000-0000000550a1";
    let event = initiated(
        process,
        55_001,
        serde_json::json!({
            "malo_id": "51238696012",
            "new_supplier": "9900012345678",
            "grid_operator": OWN,
            "process_date": "2026-11-01",
        }),
    );

    assert_eq!(
        post(&base, &event).await,
        reqwest::StatusCode::INTERNAL_SERVER_ERROR,
        "an undecidable Anmeldung is not acknowledged"
    );
    assert_eq!(projected_pid(&pool, process).await, Some(55_001));
    assert!(
        asked
            .lock()
            .expect("lock")
            .iter()
            .any(|p| p == "/api/v1/versorgung/51238696012"),
        "the NB module read the supply status: {:?}",
        asked.lock().expect("lock")
    );
}
