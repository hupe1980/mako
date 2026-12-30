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
            "pid": 17_115,
            "sparte": "STROM",
            "own_role": "NB",
            "own_mp_id": OWN,
            "partner_mp_id": "9900012345678",
            "malo_id": "51238696012",
            "ausfuehrung_am": "2026-09-01T08:00:00Z",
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

/// A makod that accepts a command, refuses the ones whose code is `A99` with a
/// `422`, and records every body.
async fn makod() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/api/v1/commands",
        axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            let log = Arc::clone(&log);
            async move {
                log.lock().expect("lock").push(body.clone());
                if body["payload"]["antwortcode"] == "A99" {
                    return (
                        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                        axum::Json(serde_json::json!({
                            "error": "Unprocessable Entity",
                            "code": "invalid_payload",
                            "detail": "FTX+AAP: at most 512 characters",
                        })),
                    );
                }
                (
                    axum::http::StatusCode::ACCEPTED,
                    axum::Json(serde_json::json!({
                        "process_id": body["payload"]["process_id"],
                        "command": body["command"],
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen)
}

async fn put(base: &str, path: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
    let answer = reqwest::Client::new()
        .put(format!("{base}{path}"))
        .json(&body)
        .send()
        .await
        .expect("reachable");
    let status = answer.status().as_u16();
    (status, answer.json().await.unwrap_or_default())
}

/// makod's notice about one Gas Sperrprozess of the NB.
fn gas_notice(
    process: &str,
    ce_type: &str,
    pid: u32,
    at: &str,
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut data = serde_json::json!({
        "pid": pid,
        "sparte": "GAS",
        "own_role": "NB",
        "own_mp_id": OWN,
        "partner_mp_id": "9800012345678",
        "malo_id": "51238696012",
    });
    data.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let mut event = initiated(process, pid, data);
    event["id"] = format!("evt-{ce_type}-{pid}-{at}").into();
    event["type"] = ce_type.into();
    event["time"] = at.into();
    event
}

/// An outcome on its way to makod stands: makod still holds the order as
/// confirmed and would withdraw one that has already ended.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_stornierung_is_not_confirmed_over_a_report_under_way() {
    use mako_events::mako::PROCESS_INITIATED;
    let (pool, _pg) = mako_test_support::postgres::postgres(4).await;
    let (makod, _seen) = makod().await;
    let base = processd(pool.clone(), &makod).await;
    let process = "00000000-0000-4000-8000-0000000017a3";
    let order = gas_notice(
        process,
        PROCESS_INITIATED,
        17_115,
        "2026-12-01T09:00:00Z",
        serde_json::json!({ "fruehestens_am": "2026-12-02T08:00:00Z" }),
    );
    assert_eq!(post(&base, &order).await, reqwest::StatusCode::CREATED);
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM sperr_orders WHERE process_id = $1")
        .bind(process)
        .fetch_one(&pool)
        .await
        .expect("queued");
    let path = |step: &str| format!("/api/v1/sperr-orders/{id}/{step}");
    let code = |code: &str| serde_json::json!({ "antwortcode": code });
    let (status, view) = put(&base, &path("answer"), code("A08")).await;
    assert_eq!(status, 200, "{view}");

    let (status, refusal) = put(
        &base,
        &path("fail"),
        serde_json::json!({ "reason": "x".repeat(mako_engine::payload::FTX_MAX + 1) }),
    )
    .await;
    assert_eq!((status, &refusal["code"]), (422, &"reason_too_long".into()));

    let (status, body) = put(
        &base,
        &path("fail"),
        serde_json::json!({
            "reason": "Gerichtlicher Vollstreckungsschutz",
            "pruefschritt_code": "A01",
            "endgueltig": true,
        }),
    )
    .await;
    assert_eq!(status, 202, "{body}");
    let stornierung = gas_notice(
        process,
        PROCESS_INITIATED,
        39_000,
        "2026-12-02T10:00:00Z",
        serde_json::json!({}),
    );
    assert_eq!(
        post(&base, &stornierung).await,
        reqwest::StatusCode::NO_CONTENT
    );
    let (status, refusal) = put(&base, &path("cancellation-answer"), code("A03")).await;
    assert_eq!(
        (status, &refusal["code"]),
        (409, &"report_under_way".into()),
        "{refusal}"
    );
}

/// A Gas Sperrauftrag from its arrival to its withdrawal: the answer and the
/// answer to the Stornierung go to makod while the caller waits, a refusal of
/// either — the tree's or makod's — is the caller's `422` and changes nothing,
/// and makod's own notices of the same steps change nothing twice.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_sperrauftrag_is_answered_and_withdrawn_through_makod() {
    let (pool, _pg) = mako_test_support::postgres::postgres(4).await;
    let (makod, seen) = makod().await;
    let base = processd(pool.clone(), &makod).await;
    let process = "00000000-0000-4000-8000-0000000017a2";
    let notice = |ce_type: &str, pid: u32, at: &str, extra: serde_json::Value| {
        gas_notice(process, ce_type, pid, at, extra)
    };
    use mako_events::mako::{PROCESS_ANSWERED, PROCESS_COMPLETED, PROCESS_INITIATED};

    let answered = notice(
        PROCESS_ANSWERED,
        17_115,
        "2026-12-01T09:30:00Z",
        serde_json::json!({ "antwortcode": "A08" }),
    );
    assert_eq!(
        post(&base, &answered).await,
        reqwest::StatusCode::SERVICE_UNAVAILABLE,
        "a notice ahead of its order is delivered again"
    );
    let order = notice(
        PROCESS_INITIATED,
        17_115,
        "2026-12-01T09:00:00Z",
        serde_json::json!({ "fruehestens_am": "2026-12-02T08:00:00Z" }),
    );
    assert_eq!(post(&base, &order).await, reqwest::StatusCode::CREATED);
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM sperr_orders WHERE process_id = $1")
        .bind(process)
        .fetch_one(&pool)
        .await
        .expect("queued");
    let answer = format!("/api/v1/sperr-orders/{id}/answer");
    let cancellation = format!("/api/v1/sperr-orders/{id}/cancellation-answer");

    // Refused before makod is asked.
    for body in [
        serde_json::json!({ "antwortcode": "Z99" }),
        serde_json::json!({ "antwortcode": "A05" }),
        serde_json::json!({ "antwortcode": "A09" }),
    ] {
        let (status, refusal) = put(&base, &answer, body.clone()).await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(refusal["code"], "answer_not_in_tree", "{refusal}");
    }
    assert!(seen.lock().expect("lock").is_empty());
    // Refused by makod, in makod's words.
    let (status, refusal) = put(
        &base,
        &answer,
        serde_json::json!({ "antwortcode": "A99", "bemerkung": "zu lang" }),
    )
    .await;
    assert_eq!(status, 422, "{refusal}");
    assert_eq!(refusal["code"], "makod_refused", "{refusal}");
    assert!(
        refusal["detail"]
            .as_str()
            .is_some_and(|d| d.contains("512 characters")),
        "{refusal}"
    );
    let (status, _) = put(
        &base,
        &cancellation,
        serde_json::json!({"antwortcode": "A03"}),
    )
    .await;
    assert_eq!(status, 409, "no Stornierung waits");

    let costs = serde_json::json!({
        "antwortcode": "A09",
        "kosten": {
            "beschreibung": "Anfahrt und Tiefbau",
            "spanne": { "mindestbetrag": "120.00", "hoechstbetrag": "480.50" },
        },
    });
    let (status, view) = put(&base, &answer, costs.clone()).await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["angenommen"], true);
    assert_eq!(view["antwortcode"], "A09");
    // Answered, the order asks for the visit instead.
    assert_eq!(view["schritt"], "ausfuehrung");
    assert_eq!(view["antworten"], serde_json::json!([]));
    assert_eq!(view["ergebnisse"][0]["pruefschritt_code"], "A07");
    assert_eq!(view["darf_antworten"], true);
    let sent = seen.lock().expect("lock").last().cloned().expect("sent");
    assert_eq!(
        sent["command"],
        mako_markt::commands::GELI_SPERRUNG_BEANTWORTEN
    );
    assert_eq!(sent["marktrolle"], "GNB");
    let body: mako_markt::commands::SperrungBeantworten =
        serde_json::from_value(sent["payload"].clone()).expect("the body makod reads");
    assert_eq!(body.process_id.to_string(), process);
    assert!(body.kosten.is_some_and(|k| k.spanne.is_some()));
    let (status, again) = put(&base, &answer, costs).await;
    assert_eq!((status, &again["code"]), (409, &"no_answer_owed".into()));
    assert_eq!(
        post(&base, &answered).await,
        reqwest::StatusCode::NO_CONTENT,
        "makod's notice of the same answer"
    );

    let stornierung = notice(
        PROCESS_INITIATED,
        39_000,
        "2026-12-01T10:00:00Z",
        serde_json::json!({}),
    );
    assert_eq!(
        post(&base, &stornierung).await,
        reqwest::StatusCode::NO_CONTENT
    );
    let (status, refusal) = put(
        &base,
        &cancellation,
        serde_json::json!({"antwortcode": "A01"}),
    )
    .await;
    assert_eq!(status, 422, "A01 answers an Entsperrauftrag: {refusal}");
    let (status, view) = put(
        &base,
        &cancellation,
        serde_json::json!({"antwortcode": "A03"}),
    )
    .await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["status"], "cancelled");
    assert_eq!(view["storno_code"], "A03");
    let completed = notice(
        PROCESS_COMPLETED,
        17_115,
        "2026-12-01T11:00:00Z",
        serde_json::json!({ "outcome": "cancelled", "antwortcode": "A03" }),
    );
    assert_eq!(
        post(&base, &completed).await,
        reqwest::StatusCode::NO_CONTENT
    );
    let announced: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE ce_type = $1")
        .bind(mako_events::sperr::STORNIERT)
        .fetch_one(&pool)
        .await
        .expect("outbox");
    assert_eq!(announced, 1, "withdrawn once");
    assert_eq!(
        projected_pid(&pool, process).await,
        Some(17_115),
        "the Stornierung's notices leave the order's projection alone"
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
