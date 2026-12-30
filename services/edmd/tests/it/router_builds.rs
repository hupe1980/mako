//! The router builds the way `mako_service::run` mounts it, and answers the
//! way its contract says.
//!
//! `build` runs with the shipped demo configuration and the runner's infra
//! routes are merged in exactly as at boot — so a route axum refuses, a merge
//! collision with the runner's `/metrics` or `/health/*`, or a `build` that
//! panics fails a test instead of the container start. This daemon's `build`
//! connects a store of its own from `[database] url`, so it starts against a
//! real PostgreSQL (`just test-edmd-db`).

use testcontainers::ContainerAsync;
use testcontainers_modules::postgres::Postgres;
use tower::ServiceExt as _;

/// The router over a throwaway PostgreSQL, with a pool on the same database
/// and the container that must outlive both.
pub(crate) async fn app() -> Option<(axum::Router, sqlx::PgPool, ContainerAsync<Postgres>)> {
    let (cfg, pool, pg) = database().await?;
    let app = mako_service::build_for_test_on::<edmd::Edmd>(edmd_config(cfg), pool.clone())
        .await
        .expect("the router builds");
    Some((app, pool, pg))
}

/// The shipped demo configuration over a throwaway PostgreSQL, the pool on it
/// and the container.
async fn database() -> Option<(toml::Value, sqlx::PgPool, ContainerAsync<Postgres>)> {
    let (pool, url, pg) = crate::postgres(5).await;
    let mut cfg: toml::Value = toml::from_str(include_str!("../../../../deploy/demo/edmd.toml"))
        .expect("the demo configuration parses");
    cfg["database"]["url"] = toml::Value::String(url);
    // The demo configuration's `[archive]` names a warehouse inside its
    // container; this suite runs without a cold tier.
    cfg.as_table_mut().expect("a TOML table").remove("archive");
    cfg["marktd"]["url"] = toml::Value::String(fake_marktd().await);
    // The deployment's own MSB, the operator of a Zählerstand an Ablesung files.
    cfg["identity"]
        .as_table_mut()
        .expect("an [identity] table")
        .insert("own_mp_id".to_owned(), "9900987654329".into());
    // marktd supplies the subscriber with its encoded Standard Webhooks secret.
    cfg["webhook"]
        .as_table_mut()
        .expect("a [webhook] table")
        .insert(
            "inbound_secret".to_owned(),
            "whsec_ZWRtZC1yb3V0ZXItdGVzdC13ZWJob29rLXNlY3JldA==".into(),
        );
    Some((cfg, pool, pg))
}

fn edmd_config(cfg: toml::Value) -> edmd::config::Config {
    cfg.try_into()
        .expect("the demo configuration is an edmd one")
}

/// A PostgreSQL-only deployment provisions no Iceberg metadata.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn edmd_restarts_against_its_own_database() {
    let Some((cfg, pool, _pg)) = database().await else {
        return;
    };
    let first =
        mako_service::build_for_test_on::<edmd::Edmd>(edmd_config(cfg.clone()), pool.clone())
            .await
            .expect("the first start builds");
    drop(first);
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT to_regclass('iceberg_tables') IS NULL")
            .fetch_one(&pool)
            .await
            .unwrap()
    );
    let _restarted = mako_service::build_for_test_on::<edmd::Edmd>(edmd_config(cfg), pool)
        .await
        .expect("a restart against the same database builds");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_failed_erasure_rolls_back_both_receipts() {
    use axum::{body::Body, http::Request};
    let (app, pool, _pg) = app().await.unwrap();
    sqlx::query("DROP TABLE virtual_meter_configs CASCADE")
        .execute(&pool)
        .await
        .unwrap();
    let request = Request::delete("/api/v1/gdpr/erasure/51238696012")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"reason":"test"}"#))
        .unwrap();
    let (status, body) = call(app.clone(), request).await;
    assert_eq!(status, 500, "{body}");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM gdpr_deletions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let request = Request::get("/api/v1/gdpr/erasures")
        .body(Body::empty())
        .unwrap();
    let (status, body) = call(app, request).await;
    assert_eq!(status, 200, "{body}");
    assert!(body["erasures"].as_array().unwrap().is_empty());
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn unmapped_erasure_audits_are_namespaced_before_limiting() {
    use axum::{body::Body, http::Request};
    let (cfg, pool, _pg) = database().await.unwrap();
    let mut apps = Vec::new();
    for tenant in ["north", "south"] {
        let mut settings = cfg.clone();
        settings["identity"]["tenant"] = tenant.into();
        let mut settings = edmd_config(settings);
        settings.privacy.erasure_secret = Some("edmd-test-erasure-key-32-bytes-min".to_owned());
        let app = mako_service::build_for_test_on::<edmd::Edmd>(settings, pool.clone())
            .await
            .unwrap();
        let request = Request::delete("/api/v1/gdpr/erasure/51238696012")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::json!({"reason":tenant}).to_string()))
            .unwrap();
        let (status, body) = call(app.clone(), request).await;
        assert_eq!(status, 200, "{body}");
        apps.push((tenant, app));
    }
    for (tenant, app) in apps {
        for query in ["", "?limit=1"] {
            let request = Request::get(format!("/api/v1/gdpr/erasures{query}"))
                .body(Body::empty())
                .unwrap();
            let (status, body) = call(app.clone(), request).await;
            assert_eq!(status, 200, "{body}");
            let rows = body["erasures"].as_array().unwrap();
            assert_eq!(rows.len(), 1, "{body}");
            assert_eq!(rows[0]["reason"], tenant);
            assert!(rows[0]["subject_ref"].is_null());
        }
    }
    let mut omitted = cfg;
    omitted["identity"]["tenant"] = "north".into();
    let err = mako_service::build_for_test_on::<edmd::Edmd>(edmd_config(omitted), pool)
        .await
        .expect_err("an active suppression cannot lose its key");
    assert!(format!("{err:#}").contains("suppression keys"), "{err:#}");
}

/// The Messlokation the suite's `marktd` places under `51238696012`.
const MELO: &str = "DE0001234567890123456789012345678";

/// A `marktd` holding one Lokationszuordnung — [`MELO`] under the MaLo
/// `51238696012` — and the address of that MaLo. Returns its base URL.
async fn fake_marktd() -> String {
    use axum::routing::get;
    let edge = || {
        serde_json::json!([{
            "id": "00000000-0000-4000-8000-000000000001",
            "tenant": "stadtwerke-musterstadt",
            "von_id": "51238696012", "von_typ": "MALO",
            "nach_id": MELO, "nach_typ": "MELO",
            "valid_from": null, "valid_to": null, "data": {}, "depth": 0,
        }])
    };
    let app = axum::Router::new()
        .route(
            "/api/v1/melos/{id}/lokationen",
            get(
                move |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    axum::Json(if id == MELO {
                        edge()
                    } else {
                        serde_json::json!([])
                    })
                },
            ),
        )
        .route(
            "/api/v1/malos/{id}/lokationen",
            get(
                move |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    axum::Json(if id == "51238696012" {
                        edge()
                    } else {
                        serde_json::json!([])
                    })
                },
            ),
        )
        .route(
            "/api/v1/malos/{id}/bundesland",
            get(
                |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    use axum::response::IntoResponse as _;
                    if id == "51238696012" {
                        axum::Json(serde_json::json!({
                        "malo_id": id, "bundesland": "NW", "postleitzahl": "50667",
                        "quelle": "GeoNames postal codes DE (https://www.geonames.org), CC BY 4.0",
                    }))
                    .into_response()
                    } else {
                        (
                            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                            "PLZ 14715 lies in BB, ST — no single Bundesland",
                        )
                            .into_response()
                    }
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the fake marktd");
    let addr = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let _served = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// Raw signing key corresponding to the configured secret.
const WEBHOOK_SECRET: &str = "edmd-router-test-webhook-secret";

/// A `de.mako.engine.process.completed` for an MSCONS delivery, signed as `marktd`
/// signs its fan-out.
fn process_completed(pid: u32, data: &serde_json::Value) -> axum::http::Request<axum::body::Body> {
    signed_event("de.mako.engine.process.completed", pid, data)
}

/// A CloudEvent of `ce_type`, signed as `marktd` signs its fan-out.
fn signed_event(
    ce_type: &str,
    pid: u32,
    data: &serde_json::Value,
) -> axum::http::Request<axum::body::Body> {
    let event = serde_json::json!({
        "specversion": "1.0",
        "dataclassification": "confidential", "dataregulation": "GDPR", "datacategory": "standard",
        "type": ce_type,
        "source": mako_service::source("marktd","stadtwerke-musterstadt"),
        "id": uuid::Uuid::new_v4().to_string(),
        "subject": uuid::Uuid::new_v4().to_string(),
        "time": "2026-07-02T08:00:00Z",
        "makopid": pid,
        "data": data,
    });
    let body = event.to_string();
    let id = event["id"].as_str().unwrap();
    let ts = time::OffsetDateTime::now_utc().unix_timestamp();
    let mut request =
        axum::http::Request::post("/webhook").header("content-type", "application/json");
    for (name, value) in
        mako_service::webhook::headers(WEBHOOK_SECRET.as_bytes(), id, ts, body.as_bytes())
            .expect("sign fixture")
    {
        request = request.header(name, value);
    }
    request.body(axum::body::Body::from(body)).expect("request")
}

/// One quarter-hour of a Messwesen MSCONS payload, as `makod` builds it.
fn mscons_read(from: &str, to: &str, kwh: &str) -> serde_json::Value {
    serde_json::json!({
        "dtm_from": from, "dtm_to": to, "quantity_kwh": kwh,
        "quality": "MEASURED", "obis_code": "1-0:1.29.0",
    })
}

pub(crate) async fn call(
    app: axum::Router,
    request: axum::http::Request<axum::body::Body>,
) -> (axum::http::StatusCode, serde_json::Value) {
    let response = app.oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&bytes).into()));
    (status, body)
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn archive_status_reports_each_catalogue_table() {
    let Some((app, _pool, _pg)) = app().await else {
        return;
    };
    let (status, body) = call(
        app,
        axum::http::Request::get("/api/v1/archive/status")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let tables = body["tables"].as_array().unwrap();
    assert_eq!(tables.len(), 3);
    for table in tables {
        assert!(table["watermark"].is_string());
        assert!(table["healthy"].is_boolean());
        assert!(table["watermark_lag_seconds"].is_null());
    }
}

/// A database failure is this service's fault: the problem shape with an
/// `error_id` the log line carries, and none of the database's own text —
/// a relation name in a response body is a map of the schema.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_database_failure_answers_an_error_id_and_echoes_nothing() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    sqlx::query("DROP TABLE ablese_auftraege CASCADE")
        .execute(&pool)
        .await
        .expect("drop the table the handler reads");

    let (status, body) = call(
        app,
        axum::http::Request::get("/api/v1/reading-orders")
            .body(axum::body::Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        "{body}"
    );
    assert!(body["error_id"].is_string(), "{body}");
    assert!(!body.to_string().contains("ablese_auftraege"), "{body}");
}

/// `POST /api/v1/esa/typ2/{malo_id}` accepts a push carrying fields edmd does
/// not model — the route takes `Lenient`, because a BSI TR-03109 gateway on a
/// newer profile may send keys a strict body would refuse, and refusing them
/// drops valid Kapitel-4.6.2 values.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_smgw_typ2_push_with_an_unknown_field_is_stored() {
    let Some((app, _pool, _pg)) = app().await else {
        return;
    };
    let body = serde_json::json!({
        "bestellung_ref": "ORD-17007-1",
        "msb_mp_id": "9900987654329",
        "melo_id": "DE0001234567890123456789012345678",
        "pruefsumme": "a1b2",
        "werte": [{
            "dtm_from": "2026-07-01T00:00:00Z",
            "dtm_to": "2026-07-01T00:15:00Z",
            "quantity_kwh": "1.25",
            "obis_code": "1-0:1.8.0",
            "zaehlerstand_signatur": "MEUCIQ",
        }],
    });
    let (status, body) = call(
        app,
        axum::http::Request::post("/api/v1/esa/typ2/51238696012")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .expect("request"),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CREATED, "{body}");
}

pub(super) fn json_request(
    method: &str,
    uri: &str,
    body: &serde_json::Value,
) -> axum::http::Request<axum::body::Body> {
    axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .expect("request")
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_correction_uses_the_authorized_tenant_for_the_value_and_audit() {
    use axum::http::StatusCode;
    use serde_json::json;

    let (app, pool, _pg) = app().await.expect("PostgreSQL for a metering correction");
    let from = "2026-07-22T08:00:00Z";
    let to = "2026-07-22T08:15:00Z";
    let obis = "1-0:1.29.0";
    let post =
        |path: &str, body: &serde_json::Value| call(app.clone(), json_request("POST", path, body));
    let delivery = json!({"sparte":"STROM","obis_code":obis,"reads":[
        {"dtm_from":from,"dtm_to":to,"quantity_kwh":"1.5","quality":"MEASURED"}
    ]});
    let (status, reply) = post("/api/v1/meter-reads/51238696012/bulk", &delivery).await;
    assert!(status.is_success(), "{reply}");
    let body = json!({"corrections":[{
        "malo_id":"51238696012","obis_code":obis,"dtm_from":from,"dtm_to":to,
        "original_kwh":"1.5","original_quality":"MEASURED","corrected_kwh":"2.5",
        "corrected_quality":"CORRECTED","source":"OPERATOR","reason":"Meter re-read"
    }]});
    let path = "/api/v1/corrections/51238696012";
    let mut extra = body.clone();
    extra["corrections"][0]["tenant"] = "stadtwerke-musterstadt".into();
    let (status, reply) = post(path, &extra).await;
    assert!(status.is_client_error(), "{reply}");
    let (status, reply) = post(path, &body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["corrected_count"], 1);
    let tenants: Vec<String> =
        sqlx::query_scalar("SELECT tenant FROM meter_read_corrections WHERE malo_id = $1")
            .bind("51238696012")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(tenants, ["stadtwerke-musterstadt"]);
}

/// The session result and the notifications that make billing observe it commit together.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn push_replay_binds_content_and_commits_one_notification() {
    use axum::http::StatusCode;
    let (app, pool, _pg) = app().await.expect("PostgreSQL for push replay");
    let path = "/api/v1/meter-reads/rlm/51238696012";
    let mut body = serde_json::json!({
        "session_id": "device-stream",
        "sender_mp_id": "9900987654329",
        "obis_code": "1-0:1.29.0",
        "intervals": [{"from":"2026-11-26T08:00:00Z","to":"2026-11-26T08:15:00Z","value":"1.10"}]
    });
    let post =
        |path: &str, body: &serde_json::Value| call(app.clone(), json_request("POST", path, body));
    let bulk = serde_json::json!({"sparte":"STROM", "reads":[{"dtm_from":"2026-11-26T08:00:00Z","dtm_to":"2026-11-26T08:15:00Z","quantity_kwh":"1.1"}]});
    let zsg = serde_json::json!({"sparte":"STROM", "readings":[{"at":"2026-11-26T08:00:00Z","value":"1.0"},{"at":"2026-11-26T08:15:00Z","value":"2.1"}]});
    for (door, delivery) in [
        (path, &body),
        ("/api/v1/meter-reads/51238696012/bulk", &bulk),
        ("/api/v1/zaehlerstandsgang/51238696012", &zsg),
    ] {
        for source in [
            "MSCONS",
            "CORRECTION",
            "AUTO_SUBSTITUTE",
            "MANUAL",
            "ESTIMATED",
        ] {
            let mut request = delivery.clone();
            request["source"] = source.into();
            let (status, problem) = post(door, &request).await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{door}: {problem}"
            );
            assert_eq!(
                problem["code"], "invalid_reading_source",
                "{door}: {problem}"
            );
        }
    }
    // The storage write can finish while the notification is unavailable.
    sqlx::query("ALTER TABLE event_outbox ADD CONSTRAINT test_refuse_stored_event CHECK (ce_type <> 'de.mako.messwert.reading.direct.stored')")
        .execute(&pool).await.unwrap();
    let (status, failure) = post(path, &body).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{failure}");
    assert!(failure["error_id"].is_string());
    let state = || {
        sqlx::query_scalar::<_, String>(
            "SELECT status FROM direct_push_sessions WHERE session_id = 'device-stream'",
        )
        .fetch_one(&pool)
    };
    assert_eq!(state().await.unwrap(), "partial");

    let mut altered = body.clone();
    altered["intervals"][0]["value"] = "2.20".into();
    for (other_path, request) in [
        (path, &altered),
        ("/api/v1/meter-reads/gas/51238696012", &body),
    ] {
        let (status, failure) = post(other_path, request).await;
        assert_eq!(status, StatusCode::CONFLICT, "{failure}");
        assert_eq!(failure["code"], "push_session_conflict");
    }
    sqlx::query("ALTER TABLE event_outbox DROP CONSTRAINT test_refuse_stored_event")
        .execute(&pool)
        .await
        .unwrap();
    let mut newer = altered.clone();
    newer["session_id"] = "later-delivery".into();
    let (status, reply) = post(path, &newer).await;
    assert!(status.is_success(), "{reply}");
    let (a, b) = tokio::join!(post(path, &body), post(path, &body));
    assert!(a.0.is_success(), "{a:?}");
    assert!(b.0.is_success(), "{b:?}");
    assert_eq!(state().await.unwrap(), "committed");
    let (status, later) = call(
        app.clone(),
        axum::http::Request::get(
            "/api/v1/lastgang/51238696012?from=2026-11-26T08:00:00Z&to=2026-11-26T08:15:00Z",
        )
        .body(axum::body::Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{later}");
    assert_eq!(
        serde_json::from_value::<rust_decimal::Decimal>(later[0]["werte"][0]["wert"].clone())
            .unwrap(),
        rust_decimal::dec!(2.20)
    );

    assert_eq!(post(path, &body).await.0, StatusCode::OK);
    assert_eq!(post(path, &altered).await.0, StatusCode::CONFLICT);
    let notifications: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox WHERE ce_type = 'de.mako.messwert.reading.direct.stored' AND envelope->>'causationid' = 'device-stream'"
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(notifications, 1);

    body.as_object_mut().unwrap().remove("session_id");
    let first = post(path, &body).await;
    assert!(first.0.is_success(), "{first:?}");
    assert_eq!(post(path, &body).await.0, StatusCode::OK);
    body["obis_code"] = "1-0:2.29.0".into();
    let second = post(path, &body).await;
    assert!(second.0.is_success(), "{second:?}");
    assert_ne!(first.1["session_id"], second.1["session_id"]);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn register_conversion_audit_commits_once_with_its_receipt() {
    use axum::http::StatusCode;
    let (app, pool, _pg) = app().await.expect("PostgreSQL for register replay");
    let path = "/api/v1/zaehlerstandsgang/51238696012";
    let body = serde_json::json!({
        "session_id":"register-wrap","sparte":"STROM","obis_code":"1-0:1.8.0",
        "melo_id":"DE0001234567890123456789012345678","sender_mp_id":"9900987654329",
        "register_digits":4,
        "readings":[{"at":"2026-11-24T08:00:00Z","value":"9999"},{"at":"2026-11-24T08:15:00Z","value":"1"}]
    });
    let post = || call(app.clone(), json_request("POST", path, &body));
    sqlx::query("ALTER TABLE zsg_conversion_log ADD CONSTRAINT test_refuse_audit CHECK (session_id <> 'register-wrap')").execute(&pool).await.unwrap();
    let (status, failed) = post().await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{failed}");
    assert_eq!(failed["session_id"], "register-wrap");
    sqlx::query("ALTER TABLE zsg_conversion_log DROP CONSTRAINT test_refuse_audit")
        .execute(&pool)
        .await
        .unwrap();
    let (a, b) = tokio::join!(post(), post());
    assert!(a.0.is_success(), "{a:?}");
    assert!(b.0.is_success(), "{b:?}");
    assert_eq!(post().await.0, StatusCode::OK);
    let deltas: Vec<rust_decimal::Decimal> = sqlx::query_scalar(
        "SELECT delta FROM zsg_conversion_log WHERE session_id = 'register-wrap'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(deltas, [rust_decimal::dec!(2)]);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn bulk_failure_after_storage_keeps_the_count_unknown_and_the_session_retryable() {
    use axum::http::StatusCode;
    let (app, pool, _pg) = app().await.expect("PostgreSQL for bulk retry");
    let path = "/api/v1/meter-reads/51238696012/bulk";
    let body = serde_json::json!({
        "session_id":"unconfirmed-bulk","sparte":"STROM","obis_code":"1-0:1.29.0",
        "reads":[{"dtm_from":"2026-11-24T08:00:00Z","dtm_to":"2026-11-24T08:15:00Z",
                  "quantity_kwh":"1.23","quality":"FAULTY"}]
    });
    sqlx::query("ALTER TABLE event_outbox ADD CONSTRAINT test_refuse_warning CHECK (ce_type <> 'de.mako.messwert.reading.quality.warning')")
        .execute(&pool).await.unwrap();
    let (status, failure) = call(app.clone(), json_request("POST", path, &body)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{failure}");
    assert!(failure["error_id"].is_string());
    assert!(failure.get("stored_count").is_none(), "{failure}");
    assert_eq!(failure["session_id"], "unconfirmed-bulk");
    sqlx::query("ALTER TABLE event_outbox DROP CONSTRAINT test_refuse_warning")
        .execute(&pool)
        .await
        .unwrap();
    let (status, success) = call(app.clone(), json_request("POST", path, &body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{success}");
    assert_eq!(success["stored_count"], 1);
    assert_eq!(
        call(app, json_request("POST", path, &body)).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn gas_volume_needs_both_positive_factors_on_each_push_door() {
    use axum::http::StatusCode;
    let (app, _pool, _pg) = app().await.expect("PostgreSQL for gas conversion");
    let from = "2026-11-23T08:00:00Z";
    let to = "2026-11-23T08:15:00Z";
    let route = "/api/v1/meter-reads/gas/51238696012";
    let direct = serde_json::json!({"obis_code":"7-0:3.0.0","intervals":[{"from":from,"to":to,"unit":"m3","value":"1.5"}]});
    let iot = serde_json::json!({"session_id":"volume","transport":"REST","sparte":"GAS","unit":"m3","intervals":[{"from":from,"to":to,"value":"1.5"}]});
    let zsg = serde_json::json!({"sparte":"GAS","readings":[{"at":from,"value":"10"},{"at":to,"value":"11.5"}]});
    for (path, body) in [
        (route, &direct),
        ("/api/v1/meter-reads/iot/51238696012", &iot),
        ("/api/v1/zaehlerstandsgang/51238696012", &zsg),
    ] {
        for (hs, z) in [
            (None, Some("1")),
            (Some("10"), None),
            (Some("10"), Some("0")),
            (Some("-1"), Some("1")),
        ] {
            let mut request = body.clone();
            if let Some(hs) = hs {
                request["brennwert_kwh_per_m3"] = hs.into();
            }
            if let Some(z) = z {
                request["zustandszahl"] = z.into();
            }
            let (status, failure) = call(app.clone(), json_request("POST", path, &request)).await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{path}: {failure}"
            );
            assert_eq!(
                failure["code"], "gas_conversion_factors_required",
                "{path}: {failure}"
            );
        }
    }
    let read_path = format!("/api/v1/lastgang/51238696012?from={from}&to={to}");
    let read = || {
        call(
            app.clone(),
            axum::http::Request::get(&read_path)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
    };
    assert_eq!(read().await.0, StatusCode::NOT_FOUND);
    let mut measured = direct.clone();
    measured["brennwert_kwh_per_m3"] = "10".into();
    measured["zustandszahl"] = "0.95".into();
    let (status, result) = call(app.clone(), json_request("POST", route, &measured)).await;
    assert!(status.is_success(), "{result}");
    let (status, series) = read().await;
    assert_eq!(status, StatusCode::OK, "{series}");
    let values = series[0]["werte"].as_array().expect("one gas register");
    assert_eq!(values.len(), 1);
    // The converted value is an Energiewert and says so; left under the volume
    // code it would read back as m³.
    assert_eq!(series[0]["obisKennzahl"], "7-20:99.33.17", "{series}");
    let mut contradictory = direct.clone();
    contradictory["intervals"][0]["unit"] = "kWh".into();
    let (status, refused) = call(app.clone(), json_request("POST", route, &contradictory)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(
        serde_json::from_value::<rust_decimal::Decimal>(values[0]["wert"].clone()).unwrap(),
        rust_decimal::dec!(14.25)
    );
    let mut energy = direct;
    energy["obis_code"] = "7-20:99.33.17".into();
    energy["intervals"][0]["unit"] = "kWh".into();
    energy["intervals"][0]["value"] = "14.25".into();
    let (status, result) = call(app, json_request("POST", route, &energy)).await;
    assert!(status.is_success(), "{result}");
}

/// An `SmgwSession` the compliance check finds nothing wrong with.
fn smgw_session() -> serde_json::Value {
    serde_json::json!({
        "device_id": "SMGW-2026-001", "firmware_version": "3.1.2",
        "msb_mp_id": "9900000000003", "malo_id": "51238696012", "status": "OPERATIONAL",
        "certificates": [], "cls_channels": [],
        "last_contact_at": null, "installed_at": "2025-06-01",
    })
}

/// `PUT /api/v1/smgw/{malo_id}` reads a typed `SmgwSession`: a key the session
/// does not declare is a `422` naming it, never a field silently read as
/// absent. Read as an untyped `serde_json::Value` the misspelt key would pass
/// through and the session would be stored.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_smgw_session_with_an_unknown_key_is_refused() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let mut body = smgw_session();
    body["firmware_versoin"] = serde_json::json!("3.1.3");
    let (status, problem) = call(
        app.clone(),
        json_request("PUT", "/api/v1/smgw/51238696012", &body),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "{problem}"
    );
    assert!(
        problem.to_string().contains("firmware_versoin"),
        "{problem}"
    );
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM smgw_sessions")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(stored, 0, "a refused session is not stored");

    let (status, answer) = call(
        app,
        json_request("PUT", "/api/v1/smgw/51238696012", &smgw_session()),
    )
    .await;
    assert!(status.is_success(), "{status}: {answer}");
    let gateway_status: String = sqlx::query_scalar(
        "SELECT gateway_status FROM smgw_sessions WHERE malo_id = '51238696012'",
    )
    .fetch_one(&pool)
    .await
    .expect("the session is stored");
    assert_eq!(gateway_status, "OPERATIONAL");
}

/// A `COMMUNITY_SHARE` rule whose plant and tenant both have a source.
fn virtual_meter() -> serde_json::Value {
    serde_json::json!({
        "virtual_malo_id": "10001234558",
        "display_name": "GGV MaLo2",
        "sparte": "STROM",
        "legal_basis": "§42b EnWG",
        "rule_json": { "COMMUNITY_SHARE": {
            "plant": "DE0001234567890000000000000000001",
            "tenant": "DE0001234567890000000000000000002",
            "key": { "kind": "EQUAL_SHARES" },
            "sources": {
                "DE0001234567890000000000000000001": "51238696012",
                "DE0001234567890000000000000000002": "51238696012",
            },
        } },
    })
}

/// `POST /api/v1/virtual` reads a typed request: a misspelt top-level key is a
/// `422`, not a `legal_basis` stored as absent.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_virtual_meter_with_an_unknown_key_is_refused() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let mut body = virtual_meter();
    let legal_basis = body
        .as_object_mut()
        .expect("an object")
        .remove("legal_basis")
        .expect("legal_basis");
    body["legal_bases"] = legal_basis;
    let (status, problem) = call(app.clone(), json_request("POST", "/api/v1/virtual", &body)).await;
    assert_eq!(
        status,
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "{problem}"
    );
    assert!(problem.to_string().contains("legal_bases"), "{problem}");

    let (status, answer) = call(
        app,
        json_request("POST", "/api/v1/virtual", &virtual_meter()),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CREATED, "{answer}");
    assert_eq!(answer["rule_type"], "COMMUNITY_SHARE", "{answer}");
    let legal_basis: Option<String> = sqlx::query_scalar(
        "SELECT legal_basis FROM virtual_meter_configs WHERE virtual_malo_id = '10001234558'",
    )
    .fetch_one(&pool)
    .await
    .expect("the configuration is stored");
    assert_eq!(legal_basis.as_deref(), Some("§42b EnWG"));
}

/// Insert an open Ablesung for `obis_code` on a meter, returning its id.
async fn open_reading_order(pool: &sqlx::PgPool, obis_code: &str) -> uuid::Uuid {
    sqlx::query_scalar(
        "INSERT INTO ablese_auftraege
             (malo_id, melo_id, tenant, anlass, auftraggeber_rolle, geplant_am, obis_code, sparte)
         VALUES ('51238696012', 'DE0001234567890123456789012345678', 'stadtwerke-musterstadt',
                 'ZWISCHENABLESUNG', 'LF', DATE '2026-07-01', $1, 'STROM')
         RETURNING id",
    )
    .bind(obis_code)
    .fetch_one(pool)
    .await
    .expect("insert the reading order")
}

async fn order_status(pool: &sqlx::PgPool, id: uuid::Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM ablese_auftraege WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("the order is there")
}

/// Completing an Ablesung sets the order `AUSGEFUEHRT` and files its
/// Zählerstand as one write: when the Zählerstand cannot be filed, the order
/// stays open. A completed order whose reading never reached the reading store
/// is invisible to billing and is never re-dispatched, because nothing marks it
/// as owing a value. The fault is an order whose register is not an OBIS code,
/// which the reading store refuses after the order row has been updated.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_reading_that_cannot_be_filed_leaves_the_order_open() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let id = open_reading_order(&pool, "not-an-obis-code").await;

    let (status, body) = call(
        app,
        json_request(
            "PUT",
            &format!("/api/v1/reading-orders/{id}/complete"),
            &serde_json::json!({
                "zaehlerstand_kwh": "12345.6",
                "abgelesen_am": "2026-07-01T08:00:00Z",
            }),
        ),
    )
    .await;
    assert!(!status.is_success(), "{status}: {body}");
    assert_eq!(order_status(&pool, id).await, "OFFEN", "{body}");
}

/// The other half: a Zählerstand that is filed completes the order.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_filed_reading_completes_the_order() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let id = open_reading_order(&pool, "1-0:1.8.0").await;

    let (status, body) = call(
        app,
        json_request(
            "PUT",
            &format!("/api/v1/reading-orders/{id}/complete"),
            &serde_json::json!({
                "zaehlerstand_kwh": "12345.6",
                "abgelesen_am": "2026-07-01T08:00:00Z",
            }),
        ),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
    assert_eq!(order_status(&pool, id).await, "AUSGEFUEHRT");
}

/// A refused completion changes nothing: a Strom order reported with a volume
/// register is a decode fault, answered 422, and the order stays open for the
/// reading it is still owed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_refused_completion_leaves_the_order_open() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let id = open_reading_order(&pool, "1-0:1.8.0").await;

    let (status, body) = call(
        app,
        json_request(
            "PUT",
            &format!("/api/v1/reading-orders/{id}/complete"),
            &serde_json::json!({ "zaehlerstand_qm3": "812.4" }),
        ),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "{body}"
    );
    assert_eq!(order_status(&pool, id).await, "OFFEN", "{body}");
}

/// A reading order names its Sparte or is refused: the Sparte decides the unit
/// the Zählerstand is reported in, and an order filed as electricity for a gas
/// meter files its reading in the wrong dimension.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_reading_order_without_a_sparte_is_refused() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let order = serde_json::json!({
        "malo_id": "51238696012",
        "anlass": "ZWISCHENABLESUNG",
        "auftraggeber_rolle": "LF",
        "geplant_am": "2026-07-01",
    });
    let (status, problem) = call(app, json_request("POST", "/api/v1/reading-orders", &order)).await;
    assert_eq!(
        status,
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "{problem}"
    );
    assert!(problem.to_string().contains("sparte"), "{problem}");
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM ablese_auftraege")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(stored, 0, "a refused order is not stored");
}

/// The schema holds the same rule: a row without a Sparte cannot be written,
/// so a read-back never has one to default.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_stored_reading_order_cannot_lack_a_sparte() {
    let Some((_app, pool, _pg)) = app().await else {
        return;
    };
    let inserted = sqlx::query(
        "INSERT INTO ablese_auftraege
             (malo_id, tenant, anlass, auftraggeber_rolle, geplant_am)
         VALUES ('51238696012', 'stadtwerke-musterstadt', 'ZWISCHENABLESUNG', 'LF', DATE '2026-07-01')",
    )
    .execute(&pool)
    .await;
    assert!(inserted.is_err(), "an order without a Sparte was stored");
}

/// An MSCONS delivery that names no Sparte is refused, not stored as Strom:
/// the Sparte decides the stored unit, and a redelivery of the same payload
/// cannot succeed, so the answer is a `422`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_mscons_delivery_without_a_sparte_is_refused() {
    let Some((app, _pool, _pg)) = app().await else {
        return;
    };
    let data = serde_json::json!({
        "pid": 13025,
        "malo_id": "51238696012",
        "sender": "9900987654329",
        "message_ref": "MSG-1",
        "reads": [mscons_read("2026-07-01T00:00:00Z", "2026-07-01T00:15:00Z", "1.5")],
    });
    let (status, body) = call(app, process_completed(13025, &data)).await;
    assert_eq!(
        status,
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "{body}"
    );
}

/// A day keeps the weight it was stored with: the bill before a price change
/// and the one after it divide the same reading, and under two weights their
/// parts no longer sum to it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_tagesgewicht_is_written_once() {
    let Some((app, _pool, _pg)) = app().await else {
        return;
    };
    let put = |ab: &str, werte: serde_json::Value| {
        let body = serde_json::json!({ "ab": ab, "werte": werte }).to_string();
        call(
            app.clone(),
            axum::http::Request::put("/api/v1/tagesgewichte/strom")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .expect("request"),
        )
    };
    let (status, body) = put("2026-12-31", serde_json::json!(["1.5", "2"])).await;
    assert_eq!(status, 200, "{body}");
    // The same values again, and further days behind a gap.
    let (status, _) = put("2027-01-01", serde_json::json!(["2"])).await;
    assert_eq!(status, 200);
    let (status, body) = put("2027-01-03", serde_json::json!(["3"])).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["zeiten"],
        serde_json::json!([
            { "von": "2026-12-31", "bis": "2027-01-01" },
            { "von": "2027-01-03", "bis": "2027-01-03" },
        ])
    );
    let (status, body) = put("2027-01-01", serde_json::json!(["9", "9"])).await;
    assert_eq!(
        (status.as_u16(), &body["code"]),
        (409, &"weight_fixed".into())
    );
    let (status, nachher) = call(
        app.clone(),
        axum::http::Request::get("/api/v1/tagesgewichte/STROM")
            .body(axum::body::Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        nachher["zeiten"][0]["bis"], "2027-01-01",
        "02.01. was not stored"
    );
    for (ab, werte) in [
        ("2027-02-01", serde_json::json!([])),
        ("2027-02-01", serde_json::json!(["-1"])),
    ] {
        assert_eq!(put(ab, werte).await.0, 422);
    }
}

/// The billing period of a MaLo, as `billingd` reads it.
async fn billing_day(app: axum::Router, malo: &str) -> (axum::http::StatusCode, serde_json::Value) {
    call(
        app,
        axum::http::Request::get(format!(
            "/api/v1/billing-period/{malo}?from=2026-07-01&to=2026-07-01&sparte=STROM"
        ))
        .body(axum::body::Body::empty())
        .expect("request"),
    )
    .await
}

/// The origin a delivery states (`STS+Z33`/`Z83`, carried by `makod` as
/// `herkunft`) is stored beside the quality flag and served on the billing
/// period; a delivery that states none serves none.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_self_read_reaches_the_billing_period_as_its_origin() {
    let Some((app, _pool, _pg)) = app().await else {
        return;
    };
    let delivery = |malo: &str, herkunft: Option<&str>| {
        let mut read = mscons_read("2026-06-30T22:00:00Z", "2026-06-30T22:15:00Z", "1.5");
        if let Some(h) = herkunft {
            read["herkunft"] = h.into();
        }
        serde_json::json!({
            "pid": 13025, "malo_id": malo, "sender": "9900987654329",
            "message_ref": "MSG-1", "sparte": "STROM", "reads": [read],
        })
    };
    let (status, body) = call(
        app.clone(),
        process_completed(
            13025,
            &delivery("51238696012", Some("KUNDENSELBSTABLESUNG")),
        ),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
    let (status, body) = call(
        app.clone(),
        process_completed(13025, &delivery("51238696781", None)),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");

    let (status, period) = billing_day(app.clone(), "51238696012").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{period}");
    assert_eq!(
        period["ablesung_herkunft"], "KUNDENSELBSTABLESUNG",
        "{period}"
    );
    // The cached row answers the same.
    let (_, cached) = billing_day(app.clone(), "51238696012").await;
    assert_eq!(
        cached["ablesung_herkunft"], "KUNDENSELBSTABLESUNG",
        "{cached}"
    );

    let (status, period) = billing_day(app, "51238696781").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{period}");
    assert!(period["ablesung_herkunft"].is_null(), "{period}");
}

/// Two Lastgang deliveries for one interval resolve by the version `makod`
/// reads off their `DTM+137` Nachrichtendatum, whatever order they arrive in:
/// the correction delivered first still outranks the original replayed after
/// it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_correction_outranks_an_original_that_arrives_after_it() {
    let Some((app, _pool, _pg)) = app().await else {
        return;
    };
    let delivery = |kwh: &str, version: &str| {
        serde_json::json!({
            "pid": 13025, "malo_id": "51238696012", "sender": "9900987654329",
            "message_ref": "MSG-1", "sparte": "STROM", "mscons_version": version,
            "reads": [mscons_read("2026-06-30T22:00:00Z", "2026-06-30T22:15:00Z", kwh)],
        })
    };
    for (kwh, version) in [("2.0", "20260705080000"), ("1.0", "20260702080000")] {
        let (status, body) = call(
            app.clone(),
            process_completed(13025, &delivery(kwh, version)),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
    }
    let (status, period) = billing_day(app, "51238696012").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{period}");
    assert_eq!(
        period["arbeitsmenge_kwh"]
            .as_str()
            .and_then(|s| s.parse::<rust_decimal::Decimal>().ok()),
        Some(rust_decimal::Decimal::from(2)),
        "{period}"
    );
}

/// A settlement read without `?sparte` runs on the Sparte the MaLo's readings
/// are stored under, not on Strom: a gas period is a run of Gastage, and an
/// hour on 2 July before 06:00 belongs to the Gastag of 1 July.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_billing_period_without_a_sparte_runs_on_the_stored_one() {
    let Some((app, _pool, _pg)) = app().await else {
        return;
    };
    let delivery = serde_json::json!({
        "pid": 13008, "malo_id": "51238696012", "sender": "9900987654329",
        "message_ref": "MSG-1", "sparte": "GAS",
        "reads": [{
            "dtm_from": "2026-07-02T02:00:00Z", "dtm_to": "2026-07-02T03:00:00Z",
            "quantity_kwh": "10.0", "quality": "MEASURED", "obis_code": "7-20:99.33.17",
        }],
    });
    let (status, body) = call(app.clone(), process_completed(13008, &delivery)).await;
    assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");

    let (status, period) = call(
        app.clone(),
        axum::http::Request::get(
            "/api/v1/billing-period/51238696012?from=2026-07-01&to=2026-07-01",
        )
        .body(axum::body::Body::empty())
        .expect("request"),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{period}");
    assert_eq!(period["sparte"], "GAS", "{period}");

    // A MaLo with no stored reading names no Sparte to run on.
    let (status, problem) = call(
        app,
        axum::http::Request::get(
            "/api/v1/billing-period/51238696781?from=2026-07-01&to=2026-07-01",
        )
        .body(axum::body::Body::empty())
        .expect("request"),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "{problem}"
    );
}

/// A delivery edmd refuses leaves no receipt: the receipt says the delivery
/// was taken, and a refused one was not.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_refused_mscons_delivery_leaves_no_receipt() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let mut read = mscons_read("2026-06-30T22:00:00Z", "2026-06-30T22:15:00Z", "1.5");
    read["herkunft"] = "NACHBARSCHAFTSABLESUNG".into();
    for data in [
        serde_json::json!({
            "pid": 13025, "malo_id": "51238696012", "sender": "9900987654329",
            "message_ref": "MSG-1", "sparte": "STROM", "reads": [read],
        }),
        serde_json::json!({
            "pid": 13025, "malo_id": "51238696012", "sender": "9900987654329",
            "message_ref": "MSG-2",
            "reads": [mscons_read("2026-06-30T22:00:00Z", "2026-06-30T22:15:00Z", "1.5")],
        }),
    ] {
        let (status, body) = call(app.clone(), process_completed(13025, &data)).await;
        assert_eq!(
            status,
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "{body}"
        );
    }
    let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM meter_data_receipts")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(receipts, 0, "a refused delivery is not receipted");
}

/// An INSRPT orders no reading. The Störungsbehebung in der Messlokation (WiM
/// Teil 2 Kap. 1) leaves the Zählerstand where it was — „Der von der
/// Messeinrichtung abgelesene Zählerstand wird nicht korrigiert." — and
/// transmits it through the Aufbereitung und Übermittlung von Werten, so a
/// process initiation is not a reading order.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_insrpt_orders_no_reading() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let data = serde_json::json!({
        "malo_id": "51238696012", "sparte": "STROM",
        "melo_id": "DE0001234567890123456789012345678",
    });
    let (status, body) = call(
        app,
        signed_event("de.mako.engine.process.initiated", 23005, &data),
    )
    .await;
    assert!(status.is_success(), "{status}: {body}");
    let orders: i64 = sqlx::query_scalar("SELECT count(*) FROM ablese_auftraege")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(orders, 0);
}

/// A Zählerstand the customer read (`STS+Z33`/`Z83`, carried as `herkunft`)
/// is filed as a register reading under the Marktlokation `marktd` places its
/// Messlokation in, and when both Zählerstände a billing period states are
/// self-reads the period's Ablesungsart is the customer's — whatever its
/// interval values state.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_self_read_zaehlerstand_reaches_the_billing_period() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let lastgang = serde_json::json!({
        "pid": 13025, "malo_id": "51238696012", "sender": "9900987654329",
        "message_ref": "MSG-1", "sparte": "STROM",
        "reads": [mscons_read("2026-06-30T22:00:00Z", "2026-06-30T22:15:00Z", "1.5")],
    });
    let (status, body) = call(app.clone(), process_completed(13025, &lastgang)).await;
    assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");

    let stand = |at: &str, value: &str| {
        serde_json::json!({
            "at": at, "value": value, "quality": "MEASURED",
            "obis_code": "1-0:1.8.0", "melo_id": MELO, "herkunft": "KUNDENSELBSTABLESUNG",
        })
    };
    let zaehlerstaende = serde_json::json!({
        "pid": 13017, "malo_id": MELO, "sender": "9900987654329",
        "message_ref": "MSG-2", "sparte": "STROM",
        "zaehlerstaende": [
            stand("2026-06-30T22:00:00Z", "14230.5"),
            stand("2026-07-01T22:00:00Z", "14236.0"),
        ],
    });
    let (status, body) = call(app.clone(), process_completed(13017, &zaehlerstaende)).await;
    assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
    let receipt: String =
        sqlx::query_scalar("SELECT malo_id FROM meter_data_receipts WHERE pid = 13017")
            .fetch_one(&pool)
            .await
            .expect("the Zählerstand delivery is receipted");
    assert_eq!(receipt, "51238696012", "filed under the Marktlokation");

    let (status, period) = billing_day(app, "51238696012").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{period}");
    assert_eq!(
        period["ablesung_herkunft"], "KUNDENSELBSTABLESUNG",
        "{period}"
    );
    assert!(
        period["zaehlerstand_ende"].is_string() || period["zaehlerstand_ende"].is_number(),
        "{period}"
    );
}

/// A Messlokation `marktd` places under no Marktlokation cannot be filed and
/// is refused by name, before anything is written.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_zaehlerstand_of_an_unplaced_messlokation_is_refused() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let data = serde_json::json!({
        "pid": 13017, "malo_id": "DE0009999999999999999999999999999", "sender": "9900987654329",
        "message_ref": "MSG-3", "sparte": "STROM",
        "zaehlerstaende": [{
            "at": "2026-06-30T22:00:00Z", "value": "1", "quality": "MEASURED",
            "obis_code": "1-0:1.8.0",
        }],
    });
    let (status, body) = call(app, process_completed(13017, &data)).await;
    assert_eq!(
        status,
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "{body}"
    );
    let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM meter_data_receipts")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(receipts, 0);
}

/// `marktd` announcing a MaLo refreshes the Land edmd keeps for it: a Land
/// is cached, and a refusal to name one removes the cached row, so a MaLo that
/// moved into a border PLZ does not keep the Land it left.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_malo_update_refreshes_its_cached_bundesland() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let cached = |malo: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT bundesland FROM malo_bundesland WHERE malo_id = $1",
            )
            .bind(malo)
            .fetch_optional(&pool)
            .await
            .expect("read the cache")
        }
    };
    let updated = |malo: &str| {
        let id = uuid::Uuid::new_v4().to_string();
        let body = serde_json::json!({
            "dataclassification": "confidential", "dataregulation": "GDPR", "datacategory": "standard",
            "specversion": "1.0", "type": "de.mako.markt.malo.updated",
            "source": mako_service::source("marktd","stadtwerke-musterstadt"), "id": id,
            "subject": malo, "data": { "version": 1 },
        })
        .to_string();
        let ts = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut request =
            axum::http::Request::post("/webhook").header("content-type", "application/json");
        for (name, value) in
            mako_service::webhook::headers(WEBHOOK_SECRET.as_bytes(), &id, ts, body.as_bytes())
                .expect("sign fixture")
        {
            request = request.header(name, value);
        }
        request.body(axum::body::Body::from(body)).expect("request")
    };

    let (status, body) = call(app.clone(), updated("51238696012")).await;
    assert!(status.is_success(), "{status}: {body}");
    assert_eq!(cached("51238696012").await.as_deref(), Some("NW"));

    sqlx::query(
        "INSERT INTO malo_bundesland (tenant, malo_id, bundesland, postleitzahl, quelle)
         VALUES ('stadtwerke-musterstadt', '51238696781', 'BY', '80331', 'test')",
    )
    .execute(&pool)
    .await
    .expect("a Land cached before the MaLo moved");
    let (status, body) = call(app, updated("51238696781")).await;
    assert!(status.is_success(), "{status}: {body}");
    assert_eq!(
        cached("51238696781").await,
        None,
        "a refused Land is not kept"
    );
}

/// A reading order names the role that ordered it — the NB on the 55007 it
/// sent when the LF did not answer (GPKE Teil 2 Kap. 2.5.2.2 Nr. 3, S. 62), the
/// LF on its own Zustimmung 55008 (Nr. 2) — as marktd's `marktrole` states it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_reading_order_names_the_role_that_ordered_it() {
    let Some((app, pool, _pg)) = app().await else {
        return;
    };
    let nb_process = uuid::Uuid::new_v4();
    let lf_process = uuid::Uuid::new_v4();
    let as_role = |pid: u32,
                   malo: &str,
                   role: &str,
                   ohne_antwort: bool,
                   patch: Option<(&str, serde_json::Value)>| {
        let id = uuid::Uuid::new_v4().to_string();
        let mut event = serde_json::json!({
            "specversion": "1.0",
            "dataclassification": "confidential", "dataregulation": "GDPR", "datacategory": "standard",
            "type": mako_events::mako::PROCESS_COMPLETED,
            "source": mako_service::source("marktd","stadtwerke-musterstadt"),
            "id": id,
            "subject": if role == "NB" {nb_process} else {lf_process},
            "makopid": pid,
            "marktrole": role,
            "data": {
                "pid": pid, "malo_id": malo, "process_date": "20270131",
                "accepted": true, "outcome": "accepted", "ohne_antwort": ohne_antwort,
            },
        });
        if let Some((path, value)) = patch {
            *event.pointer_mut(path).unwrap() = value;
        }
        let body = event.to_string();
        let ts = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut request =
            axum::http::Request::post("/webhook").header("content-type", "application/json");
        for (name, value) in
            mako_service::webhook::headers(WEBHOOK_SECRET.as_bytes(), &id, ts, body.as_bytes())
                .expect("sign fixture")
        {
            request = request.header(name, value);
        }
        request.body(axum::body::Body::from(body)).expect("request")
    };
    let rolle = |malo: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT auftraggeber_rolle FROM ablese_auftraege
                 WHERE malo_id = $1 AND anlass = 'LIEFERENDE'",
            )
            .bind(malo)
            .fetch_optional(&pool)
            .await
            .expect("read the order")
        }
    };

    use serde_json::json;
    for (field, value, expected) in [
        (
            "/source",
            json!(mako_service::source("processd", "stadtwerke-musterstadt")),
            401,
        ),
        ("/makopid", json!(4295022303_u64), 422),
        ("/data/pid", json!(55008), 422),
        ("/subject", json!("invalid"), 422),
        ("/data/process_date", json!("20270230"), 422),
        ("/data/malo_id", json!("invalid"), 422),
        ("/marktrole", json!(""), 422),
        ("/data/accepted", json!(null), 204),
        ("/data/outcome", json!("rejected"), 204),
    ] {
        let (status, body) = call(
            app.clone(),
            as_role(55_007, "51238696012", "NB", true, Some((field, value))),
        )
        .await;
        assert_eq!(status.as_u16(), expected, "{field}: {body}");
    }
    assert!(rolle("51238696012").await.is_none());
    for _ in 0..2 {
        let (status, body) = call(
            app.clone(),
            as_role(55_007, "51238696012", "NB", true, None),
        )
        .await;
        assert!(status.is_success(), "{status}: {body}");
    }
    let (status, body) = call(
        app.clone(),
        as_role(
            55_007,
            "51238696012",
            "NB",
            true,
            Some(("/data/process_date", json!("20270201"))),
        ),
    )
    .await;
    assert_eq!(status.as_u16(), 409, "{body}");
    assert_eq!(rolle("51238696012").await.as_deref(), Some("NB"));

    let (status, body) = call(app, as_role(55_008, "51238696781", "LF", false, None)).await;
    assert!(status.is_success(), "{status}: {body}");
    assert_eq!(rolle("51238696781").await.as_deref(), Some("LF"));
}

/// A receiver for edmd's outbound webhooks: every request's headers and body,
/// in arrival order. Returns them and the URL to configure.
async fn erp_receiver() -> (
    tokio::sync::mpsc::UnboundedReceiver<(axum::http::HeaderMap, axum::body::Bytes)>,
    String,
) {
    let (sink, got) = tokio::sync::mpsc::unbounded_channel();
    let app = axum::Router::new().route(
        "/hook",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let sink = sink.clone();
                async move {
                    sink.send((headers, body)).expect("test receiver is open");
                    axum::http::StatusCode::OK
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the receiver");
    let addr = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let _served = axum::serve(listener, app).await;
    });
    (got, format!("http://{addr}/hook"))
}

/// An event edmd emits reaches the endpoint `webhook.erp_webhook_url` names —
/// the subscription module's `default` — signed with the configured secret.
/// A stored direct push is what tells `billingd` to recompute, so one that is
/// stored and never delivered is consumption that is never billed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_edmd_event_reaches_a_subscribed_endpoint() {
    const ERP_SECRET: &str = "edmd-router-test-erp-secret";
    let Some((mut cfg, pool, _pg)) = database().await else {
        return;
    };
    let (mut got, url) = erp_receiver().await;
    let webhook = cfg["webhook"].as_table_mut().expect("a [webhook] table");
    webhook.insert("erp_webhook_url".to_owned(), url.into());
    webhook.insert("erp_webhook_secret".to_owned(), ERP_SECRET.into());
    let tenant = cfg["identity"]["tenant"]
        .as_str()
        .expect("an [identity] tenant")
        .to_owned();
    let app = mako_service::build_for_test_on::<edmd::Edmd>(edmd_config(cfg), pool.clone())
        .await
        .expect("the router builds");

    let (status, body) = call(
        app.clone(),
        json_request(
            "POST",
            "/api/v1/meter-reads/rlm/51238696012",
            &serde_json::json!({
                "intervals": [
                    { "from": "2026-06-01T00:00:00Z", "to": "2026-06-01T00:15:00Z",
                      "value": "1.0", "quality": "MEASURED" }
                ],
                "source": "DIRECT_PUSH",
                "obis_code": "1-0:1.8.0"
            }),
        ),
    )
    .await;
    assert!(status.is_success(), "the push is stored: {status} {body}");

    // The endpoint `default` is listed beside any registered one.
    let (status, endpoints) = call(
        app,
        axum::http::Request::get("/api/v1/webhooks/endpoints")
            .body(axum::body::Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{endpoints}");
    assert_eq!(endpoints["items"][0]["name"], "default", "{endpoints}");

    // The test runner requests shutdown after building the router. A second
    // worker drains pending deliveries while the first can finish its claim.
    mako_service::subscriptions::Subscriptions::new(
        pool,
        <edmd::Edmd as mako_service::Daemon>::NAME,
        tenant,
        mako_service::subscriptions::SubscriptionsConfig::default(),
    )
    .drain()
    .await;
    let (headers, bytes, event) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let (headers, bytes) = got.recv().await.expect("receiver stays open");
            let event: serde_json::Value = serde_json::from_slice(&bytes).expect("CloudEvent");
            if event["type"] == mako_events::messwert::READING_DIRECT_STORED {
                return (headers, bytes, event);
            }
        }
    })
    .await
    .expect("the stored reading reaches its subscribed endpoint");
    assert_eq!(event["subject"], "51238696012", "{event}");
    mako_service::webhook::verify_request(Some(ERP_SECRET.as_bytes()), &headers, &bytes)
        .expect("the delivery carries a valid Standard Webhooks signature");
}

/// A reading order carries the executing system's reference from its creation
/// to its last event, the reference names one order, and each order is
/// announced once — whichever path wrote it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_reading_order_echoes_its_external_ref_and_is_announced_once() {
    use axum::http::StatusCode;
    let Some((cfg, pool, _pg)) = database().await else {
        return;
    };
    let tenant = cfg["identity"]["tenant"]
        .as_str()
        .expect("an [identity] tenant")
        .to_owned();
    let app = mako_service::build_for_test_on::<edmd::Edmd>(edmd_config(cfg), pool.clone())
        .await
        .expect("the router builds");
    let order = |external_ref: Option<&str>, geplant_am: &str| {
        serde_json::json!({
            "malo_id": "51238696012", "anlass": "SONDERABLESUNG", "auftraggeber_rolle": "NB",
            "geplant_am": geplant_am, "sparte": "STROM", "external_ref": external_ref,
        })
    };

    let (status, first) = call(
        app.clone(),
        json_request(
            "POST",
            "/api/v1/reading-orders",
            &order(Some("JOB-1"), "2026-06-01"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let first = first["id"].as_str().expect("an id").to_owned();

    let (status, taken) = call(
        app.clone(),
        json_request(
            "POST",
            "/api/v1/reading-orders",
            &order(Some("JOB-1"), "2026-06-02"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{taken}");
    assert_eq!(taken["code"], "external_ref_taken");

    // An order written by another path gets its reference attached.
    let (status, second) = call(
        app.clone(),
        json_request("POST", "/api/v1/reading-orders", &order(None, "2026-06-03")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    let second = second["id"].as_str().expect("an id").to_owned();
    let attach = |id: &str, external_ref: &str| {
        json_request(
            "PUT",
            &format!("/api/v1/reading-orders/{id}/external-ref"),
            &serde_json::json!({ "external_ref": external_ref }),
        )
    };
    let (status, body) = call(app.clone(), attach(&second, "JOB-1")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = call(app.clone(), attach(&second, "JOB-2")).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let (status, found) = call(
        app.clone(),
        axum::http::Request::builder()
            .uri("/api/v1/reading-orders?external_ref=JOB-2")
            .body(axum::body::Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found.as_array().map(Vec::len), Some(1), "{found}");
    assert_eq!(found[0]["id"], second.as_str());

    // The published vocabulary is what `fail` accepts.
    let (status, reasons) = call(
        app.clone(),
        axum::http::Request::builder()
            .uri("/api/v1/reading-orders/fail-reasons")
            .body(axum::body::Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reasons}");
    let kein_zutritt = reasons
        .as_array()
        .and_then(|r| r.iter().find(|e| e["code"] == "KEIN_ZUTRITT"))
        .expect("KEIN_ZUTRITT is published");
    assert_eq!(kein_zutritt["label"], "Kein Zutritt");

    let (status, body) = call(
        app.clone(),
        json_request(
            "PUT",
            &format!("/api/v1/reading-orders/{first}/fail"),
            &serde_json::json!({ "grund": "KEIN_ZUTRITT", "notiz": "Hoftor verschlossen" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        app.clone(),
        json_request(
            "PUT",
            &format!("/api/v1/reading-orders/{second}/complete"),
            &serde_json::json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    assert_eq!(
        edmd::server::announce_created(&pool, &tenant)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        edmd::server::announce_created(&pool, &tenant)
            .await
            .unwrap(),
        0
    );

    let events: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT ce_type, envelope->'data'->>'order_id', envelope->'data'->>'external_ref' \
           FROM event_outbox WHERE ce_type LIKE 'de.mako.messwert.reading.order.%' ORDER BY ce_type",
    )
    .fetch_all(&pool)
    .await
    .expect("the outbox reads");
    let of = |ty: &str| -> Vec<(Option<&str>, Option<&str>)> {
        events
            .iter()
            .filter(|(t, _, _)| t == ty)
            .map(|(_, id, r)| (id.as_deref(), r.as_deref()))
            .collect()
    };
    assert_eq!(
        of(mako_events::messwert::READING_ORDER_FAILED),
        vec![(Some(first.as_str()), Some("JOB-1"))]
    );
    assert_eq!(
        of(mako_events::messwert::READING_ORDER_COMPLETED),
        vec![(Some(second.as_str()), Some("JOB-2"))]
    );
    let mut created = of(mako_events::messwert::READING_ORDER_CREATED);
    created.sort_unstable();
    let mut expected = vec![
        (Some(first.as_str()), Some("JOB-1")),
        (Some(second.as_str()), Some("JOB-2")),
    ];
    expected.sort_unstable();
    assert_eq!(created, expected, "each order announced once: {events:?}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn formula_revisions_survive_retries_and_match_the_public_formula() {
    use edmd::domain::virtual_meter::VirtualMeterRule;
    use metering::allocation::formula::{FlowDirection, Formula, MeloOperand};
    let (app, pool, _pg) = app()
        .await
        .expect("PostgreSQL for durable formula evidence");
    let melo = MELO.parse().unwrap();
    let malo = "51238696012".parse().unwrap();
    let rule = VirtualMeterRule::Formula {
        formula: Formula::sum([MeloOperand::new(melo, FlowDirection::Verbrauch)]).unwrap(),
        sources: [(melo, malo)].into_iter().collect(),
    };
    let mut body = serde_json::json!({"virtual_malo_id":"51238696012","sparte":"STROM","valid_from":"2026-07-01","rule_json":rule});
    let save = async |b: &serde_json::Value| {
        let (status, result) = call(app.clone(), json_request("POST", "/api/v1/virtual", b)).await;
        assert!(status.is_success(), "{status} {result}");
    };
    save(&body).await;
    body["display_name"] = "New label".into();
    save(&body).await;
    body["valid_from"] = "2026-08-01".into();
    save(&body).await;
    let (status, formula) = call(
        app.clone(),
        axum::http::Request::get("/api/v1/virtual/51238696012/berechnungsformel")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert!(status.is_success(), "{formula}");
    let revisions: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT envelope->'data' FROM event_outbox WHERE ce_type=$1 ORDER BY envelope->>'time'",
    )
    .bind(mako_events::messwert::FORMULA_CHANGED)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(revisions.len(), 2);
    assert_eq!(revisions[0]["gueltig_ab"], "2026-07-01");
    assert_eq!(revisions[1], formula);
    let delete = || {
        axum::http::Request::delete("/api/v1/virtual/51238696012")
            .body(axum::body::Body::empty())
            .unwrap()
    };
    let (active, problem) = call(app.clone(), delete()).await;
    assert_eq!(active, axum::http::StatusCode::CONFLICT, "{problem}");
    assert_eq!(problem["code"], "formula_still_active");
    body["valid_from"] = "2020-01-01".into();
    body["valid_to"] = "2020-02-01".into();
    save(&body).await;
    assert_eq!(
        call(app, delete()).await.0,
        axum::http::StatusCode::NO_CONTENT
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn signed_gateway_state_matches_the_installation_and_discards_household_meters() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::json;
    let (mut cfg, pool, _pg) = database().await.unwrap();
    let source = "https://gwa.example/tenants/lab/imsys";
    let key = "dedicated-imsys-test-secret";
    cfg.as_table_mut().unwrap().insert(
        "smgw".into(),
        toml::Value::try_from(json!({"imsys":{"source":source,"signing_secret":key}})).unwrap(),
    );
    let app = mako_service::build_for_test_on::<edmd::Edmd>(edmd_config(cfg), pool.clone())
        .await
        .unwrap();
    let id = uuid::Uuid::now_v7().to_string();
    let mut event = json!({"specversion":"1.0","id":id,"source":source,"time":"2026-11-30T06:50:02Z",
        "type":gwa_events::STATE_CHANGED.as_str(),"dataschema":gwa_events::STATE_CHANGED.dataschema(),
        "datacontenttype":"application/json","dataclassification":"confidential","dataregulation":"GDPR","datacategory":"standard",
        "authid":"operator","authtype":"user","partitionkey":"gateway:0e5453540000000001",
        "data":{"gateway":"0e5453540000000001","identification":"ETST0000000001","revision":3,"active":true,
        "tr_edition":"2.0","tr_certificate":"BSI-K-TR-1234-2026","certificate_expires":"2028-10-02T08:14:00Z","state":{"read_at":"2026-11-30T06:50:02Z",
        "manufacturer":"TST","firmware":"1.4.2","clock":{"synchronized":true,"current_time":"2026-11-30T06:50:02Z"},
        "security_module":{"root_certificates":[],"administrator_keys":[]},"firmware_update":"idle",
        "meters":[{"identification":"EMH12345678","last_seen":"2026-11-30T06:49:40Z"}]}}});
    let send = |event: &serde_json::Value, secret: &str| {
        let bytes = serde_json::to_vec(event).unwrap();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let id = event["id"].as_str().unwrap();
        let signature = mako_service::webhook::sign(secret.as_bytes(), id, now, &bytes).unwrap();
        call(
            app.clone(),
            Request::post("/webhook/imsys")
                .header("webhook-id", id)
                .header("webhook-timestamp", now.to_string())
                .header("webhook-signature", signature)
                .body(Body::from(bytes))
                .unwrap(),
        )
    };
    assert_eq!(
        send(&event, "other-publisher").await.0,
        StatusCode::UNAUTHORIZED
    );
    let mut foreign = event.clone();
    foreign["tenantid"] = json!("foreign");
    assert_eq!(send(&foreign, key).await.0, StatusCode::FORBIDDEN);
    let response = send(&event, key).await;
    assert_eq!(response.0, StatusCode::NO_CONTENT, "{}", response.1);
    assert_eq!(send(&event, key).await.0, StatusCode::NO_CONTENT);
    event["data"]["active"] = json!(false);
    assert_eq!(send(&event, key).await.0, StatusCode::CONFLICT);
    event["id"] = json!(uuid::Uuid::now_v7());
    event["data"]["revision"] = json!(2);
    assert_eq!(send(&event, key).await.0, StatusCode::NO_CONTENT);
    let inventory:serde_json::Value=sqlx::query_scalar("SELECT facts FROM imsys_gateway_state WHERE tenant='stadtwerke-musterstadt' AND identification='ETST0000000001'").fetch_one(&pool).await.unwrap();
    assert_eq!(inventory["revision"], 3);
    assert_eq!(inventory["active"], true);
    assert!(inventory["state"].get("meters").is_none());
    sqlx::query("INSERT INTO smgw_sessions(malo_id,tenant,device_id,msb_mp_id,session) VALUES ('51238696012','stadtwerke-musterstadt','ETST0000000001','9900987654329','{}')")
        .execute(&pool).await.unwrap();
    let response = call(
        app,
        Request::get("/api/v1/smgw/51238696012")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.0, StatusCode::OK, "{}", response.1);
    assert_eq!(
        response.1["imsys"]["certificate_expires"],
        "2028-10-02T08:14:00Z"
    );
    assert_eq!(response.1["imsys"]["tr_certificate"], "BSI-K-TR-1234-2026");
}
