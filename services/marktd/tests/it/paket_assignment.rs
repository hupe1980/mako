//! Signed synthetic completions exercise the authoritative timeline through HTTP and PostgreSQL.

use super::write_and_event_commit_together::{Harness, TENANT, harness};
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

const MALO: &str = "51238696012";
const NBA: &str = "9900357000004";
const RECEIVER: &str = "9900555000005";

fn set(wire: &str, prefix: &str, value: &str) -> String {
    let (head, rest) = wire.split_once(prefix).unwrap();
    let (_, tail) = rest.split_once('\'').unwrap();
    format!("{head}{prefix}{value}'{tail}")
}

fn completion(id: &str, date: &str, withdrawal: bool) -> Value {
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .filter(|p| p.anwendungsfall(55_691).is_some())
        .max_by_key(|p| p.valid_from())
        .unwrap();
    let wire = String::from_utf8(
        profile
            .skeleton_interchange(
                profile.anwendungsfall(55_691).unwrap(),
                &edi_energy::profile::SkeletonParties {
                    sender: NBA.into(),
                    receiver: RECEIVER.into(),
                },
            )
            .unwrap(),
    )
    .unwrap();
    let wire = set(&wire, "LOC+Z16+", MALO);
    let wire = set(
        &wire,
        "CCI+Z67++",
        rubo4e::identifiers::PaketId::from_base("P900000001")
            .unwrap()
            .as_ref(),
    );
    let wire = set(&wire, "DTM+Z25:", date);
    let wire = if withdrawal {
        let (head, rest) = wire.split_once("SEQ+Z01").unwrap();
        let (_, party) = rest.split_once("NAD+").unwrap();
        let changed = format!("{}NAD+{party}", head.replace("RFF+Z49", "RFF+Z53"));
        let edi_energy::AnyMessage::Utilmd(parsed) = edi_energy::parse(changed.as_bytes()).unwrap()
        else {
            unreachable!()
        };
        use edi_energy::EdiEnergyMessage as _;
        set(
            &changed,
            "UNT+",
            &format!(
                "{}+{}",
                parsed
                    .segments()
                    .iter()
                    .skip_while(|s| s.tag != "UNH")
                    .take_while(|s| s.tag != "UNT")
                    .count()
                    + 1,
                parsed.message_ref()
            ),
        )
    } else {
        wire
    };
    let edi_energy::AnyMessage::Utilmd(u) = edi_energy::parse(wire.as_bytes()).unwrap() else {
        unreachable!()
    };
    let changes = mako_markt::paket_assignment::decode_paket_changes(&u).unwrap();
    let process = mako_engine::ids::ProcessId::new();
    let engine_tenant = mako_engine::ids::TenantId::from_tenant(TENANT).to_string();
    let references = json!([{"uri":"cid:payload","digest_algorithm":"sha256","digest":"AQID"}]);
    let audit = json!({"record_id":id,"protocol":"as4","direction":"inbound","outcome":"accepted",
        "service":"https://www.bdew.de/as4/communication/services/MP",
        "action":"http://docs.oasis-open.org/ebxml-msg/as4/200902/action","references":references,
        "partner":NBA,"local_party":RECEIVER,"message_id":id,"handed_off_at":"2026-12-12T10:00:00Z",
        "signer":{"certificate_der":"synthetic-certificate"},"signal":{"nrr":references,"signed":true,"ref_to_message_id":id,"bytes":"synthetic-signal"}});
    let origin = json!({"process_id":process,"tenant":engine_tenant,"malo_id":MALO,"nba":NBA,"receiver":RECEIVER,
        "pid":55691,"fv":format!("FV{}", profile.valid_from().unwrap()),"receipt_ref":format!("as4:{id}:0"),
        "receipt_digest":hex::encode(Sha256::digest(wire.as_bytes())),"wire_base64":base64::engine::general_purpose::STANDARD.encode(wire.as_bytes()),"audit":audit});
    let data = json!({"pid":55691, "malo_id":MALO,"objekt":"PAKET_ID","aenderungsdatum":"","stammdaten_patch":{},
        "paket":{"changes":changes,"origin":origin}});
    json!({"dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion":"1.0", "id":id, "source":mako_service::source("makod", &engine_tenant),
        "type":mako_events::mako::PROCESS_COMPLETED, "time":"2026-12-12T10:00:00Z", "subject":process,
        "makopid":55691, "makoworkflow":"gpke-stammdatenaenderung", "data":data})
}

async fn seed(h: &Harness) {
    sqlx::query("INSERT INTO malo (malo_id, sparte, data) VALUES ($1,'STROM','{}')")
        .bind(MALO)
        .execute(&h.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO nb_contracts (contract_id,malo_id,nb_mp_id,sparte,netzebene,bilanzierungsmethode,billing_schedule,netznutzer_mp_id,valid_from,tenant)
        VALUES ('nba-authority',$1,$2,'STROM','NSP','SLP','MONTHLY',$3,'2026-01-01',$4)")
        .bind(MALO).bind(NBA).bind(RECEIVER).bind(TENANT).execute(&h.pool).await.unwrap();
}

#[test]
fn a_signed_completion_must_match_every_origin_binding_and_the_archived_operation() {
    let good = completion("verified", "202701010000?+00:303", false);
    let check = |value: Value, signed| {
        marktd::pg::paket_assignment::verify(
            &serde_json::from_value(value).unwrap(),
            signed,
            TENANT,
        )
    };
    assert!(check(good.clone(), true).is_ok());
    assert!(check(good.clone(), false).is_err());
    for (field, value) in [
        (
            "/service",
            json!("https://www.bdew.de/as4/communication/services/FP"),
        ),
        (
            "/action",
            json!("http://docs.oasis-open.org/ebxml-msg/ebms/v3.0/ns/core/200704/test"),
        ),
        ("/signal/nrr", json!([])),
        ("/signal/nrr/0/digest", json!("BAUG")),
        ("/references", json!([])),
        ("/message_id", json!(null)),
    ] {
        let mut bad = good.clone();
        *bad["data"]["paket"]["origin"]["audit"]
            .pointer_mut(field)
            .unwrap() = value;
        assert!(check(bad, true).is_err(), "{field}");
    }
    for (field, value) in [
        ("tenant", json!("other")),
        ("process_id", json!(mako_engine::ids::ProcessId::new())),
        ("pid", json!(55692)),
        ("malo_id", json!("51238696781")),
        ("nba", json!(RECEIVER)),
        ("receipt_digest", json!("0".repeat(64))),
        ("receipt_ref", json!("as4:another:0")),
        ("fv", json!("FV2025-10-01")),
    ] {
        let mut bad = good.clone();
        bad["data"]["paket"]["origin"][field] = value;
        assert!(check(bad, true).is_err(), "{field}");
    }
    for field in ["effective_at", "operation"] {
        let mut bad = good.clone();
        let value = if field == "effective_at" {
            json!("2027-02-01T00:00:00Z")
        } else {
            json!({"status":"withdrawn"})
        };
        bad["data"]["paket"]["changes"][0][field] = value;
        assert!(check(bad, true).is_err(), "{field}");
    }
}

#[tokio::test]
async fn operator_read_refuses_invalid_input_and_unauthenticated_access_before_database_io() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt as _;
    let app = mako_service::build_for_test::<marktd::daemon::Marktd>(super::router_builds::load(
        "../../deploy/demo/marktd.toml",
    ))
    .await
    .unwrap();
    let token = format!(
        "Bearer {}",
        mako_service::oidc::demo::mint(mako_service::oidc::demo::persona("nb").unwrap())
    );
    for (path, authorization, status) in [
        (
            "/api/v1/malos/invalid/paket-id?at=2027-01-01T00:00:00Z",
            token.as_str(),
            422,
        ),
        (
            "/api/v1/malos/51238696012/paket-id?at=2027-01-01",
            token.as_str(),
            422,
        ),
        ("/api/v1/malos/51238696012/paket-id", token.as_str(), 422),
        (
            "/api/v1/malos/51238696012/paket-id?at=2027-01-01T00:00:00Z",
            "Bearer e30.e30.invalid",
            401,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("authorization", authorization)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status, "{path}");
    }
    let mut event = completion("tampered", "202701010000?+00:303", false);
    let body = event.to_string();
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/v1/events")
        .header("content-type", "application/cloudevents+json");
    for (name, value) in mako_service::webhook::headers(
        b"dev-webhook-secret",
        "tampered",
        time::OffsetDateTime::now_utc().unix_timestamp(),
        body.as_bytes(),
    )
    .unwrap()
    {
        request = request.header(name, value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(format!("{body} "))).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    event["makopid"] = json!(55616);
    event["data"]["pid"] = json!(55616);
    event["data"].as_object_mut().unwrap().remove("paket");
    let body = event.to_string();
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/v1/events")
        .header("content-type", "application/cloudevents+json");
    for (name, value) in mako_service::webhook::headers(
        b"dev-webhook-secret",
        "tampered",
        time::OffsetDateTime::now_utc().unix_timestamp(),
        body.as_bytes(),
    )
    .unwrap()
    {
        request = request.header(name, value);
    }
    let response = app
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), 422);
}

async fn read(h: &Harness, at: &str) -> Value {
    let response = h
        .http
        .get(format!("{}/api/v1/malos/{MALO}/paket-id", h.base))
        .query(&[("at", at)])
        .bearer_auth(mako_service::oidc::demo::mint(
            mako_service::oidc::demo::persona("nb").unwrap(),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    response.json().await.unwrap()
}

async fn snapshot(h: &Harness) -> Value {
    let changes: Value = sqlx::query_scalar("SELECT COALESCE(jsonb_agg(to_jsonb(c) ORDER BY effective_at),'[]') FROM paket_changes c WHERE tenant = $1")
        .bind(TENANT).fetch_one(&h.pool).await.unwrap();
    let sources: Value = sqlx::query_scalar("SELECT COALESCE(jsonb_agg(to_jsonb(s) ORDER BY source_id),'[]') FROM paket_sources s WHERE tenant = $1")
        .bind(TENANT).fetch_one(&h.pool).await.unwrap();
    json!({"changes":changes,"sources":sources})
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn future_reverse_arrival_and_exact_boundaries_retain_the_accepted_signed_source() {
    let h = harness().await;
    seed(&h).await;
    let assigned = completion("assign", "202701010000?+00:303", false);
    let withdrawn = completion("withdraw", "202702010000?+00:303", true);
    assert_eq!(h.ingest(&withdrawn).await.status(), 202);
    assert_eq!(h.ingest(&assigned).await.status(), 202);
    let notices: Vec<Value> = sqlx::query_scalar(
        "SELECT envelope->'data'->'paket' FROM event_outbox WHERE envelope->'data' ? 'paket'",
    )
    .fetch_all(&h.pool)
    .await
    .unwrap();
    assert_eq!(notices.len(), 2);
    assert!(notices.iter().all(|notice| {
        notice.get("origin").is_none()
            && notice["changes"]
                .as_array()
                .is_some_and(|changes| !changes.is_empty())
    }));

    let baseline = snapshot(&h).await;
    assert_eq!(h.ingest(&assigned).await.status(), 202);
    assert_eq!(snapshot(&h).await, baseline);
    for (at, status, delivery) in [
        ("2026-12-31T23:59:59.999999Z", "unrecorded", None),
        ("2027-01-01T00:00:00Z", "assigned", Some("assign")),
        ("2027-01-01T00:00:00.000001Z", "assigned", Some("assign")),
        ("2027-01-31T23:59:59.999999Z", "assigned", Some("assign")),
        ("2027-02-01T00:00:00Z", "withdrawn", Some("withdraw")),
        ("2027-02-01T00:00:00.000001Z", "withdrawn", Some("withdraw")),
    ] {
        let state = read(&h, at).await;
        assert_eq!(state["status"], status);
        if let Some(delivery) = delivery {
            assert_eq!(state["source"]["delivery_id"], delivery);
            let source = &state["source"];
            let mut headers = axum::http::HeaderMap::new();
            for name in ["webhook-id", "webhook-timestamp", "webhook-signature"] {
                headers.insert(
                    axum::http::HeaderName::from_static(name),
                    source["signature_metadata"][name]
                        .as_str()
                        .unwrap()
                        .parse()
                        .unwrap(),
                );
            }
            mako_service::webhook::verify_retained_record(
                b"dev-webhook-secret",
                &headers,
                source["signed_bytes"].as_str().unwrap().as_bytes(),
            )
            .unwrap();
            assert_eq!(
                source["origin"]["receipt_digest"],
                hex::encode(Sha256::digest(
                    base64::engine::general_purpose::STANDARD
                        .decode(source["origin"]["wire_base64"].as_str().unwrap())
                        .unwrap()
                ))
            );
        } else {
            assert!(state["source"].is_null());
        }
    }
    for pid in [55692, 55691] {
        for quality in ["expected", "recorded", "absent"] {
            let mut clearing = withdrawn.clone();
            clearing["id"] = format!("clearing-{pid}-{quality}").into();
            clearing["makopid"] = 55692.into();
            clearing["data"]["pid"] = pid.into();
            clearing["data"]["paket"] = Value::Null;
            clearing["data"]["quality"] = quality.into();
            clearing["data"]["stammdaten_patch"] = json!({"netzebene":"HSP"});
            assert_eq!(h.ingest(&clearing).await.status(), 422);
            assert_eq!(snapshot(&h).await, baseline);
            clearing["data"]["stammdaten_patch"] = json!({});
            clearing["data"]["pid"] = 55692.into();
            assert_eq!(h.ingest(&clearing).await.status(), 202);
            assert_eq!(snapshot(&h).await, baseline);
        }
    }
    let cfg = super::router_builds::load("../../deploy/demo/marktd.toml");
    let app = mako_service::build_for_test_on::<marktd::daemon::Marktd>(cfg, h.pool.clone())
        .await
        .unwrap();
    let endpoint = mako_service::mcp::conformance::Endpoint::serve(app, "/mcp").await;
    let token = format!(
        "Bearer {}",
        mako_service::oidc::demo::mint(mako_service::oidc::demo::persona("nb").unwrap())
    );
    let reply = endpoint.post(&[("MCP-Protocol-Version","2025-11-25"),("Authorization",&token)],
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_paket_id_at","arguments":{"malo_id":MALO,"at":"2027-02-01T00:00:00Z"}}})).await;
    assert_eq!(
        reply.message["result"]["structuredContent"],
        read(&h, "2027-02-01T00:00:00Z").await
    );
    sqlx::query("INSERT INTO malo (malo_id, sparte, data) VALUES ('51238696781','STROM','{}')")
        .execute(&h.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO nb_contracts (contract_id,malo_id,nb_mp_id,sparte,netzebene,bilanzierungsmethode,billing_schedule,netznutzer_mp_id,valid_from,tenant)
        VALUES ('foreign-authority','51238696781',$1,'STROM','NSP','SLP','MONTHLY',$2,'2026-01-01','other')")
        .bind(NBA).bind(RECEIVER).execute(&h.pool).await.unwrap();
    assert_eq!(
        h.http
            .get(format!(
                "{}/api/v1/malos/51238696781/paket-id?at=2027-02-01T00:00:00Z",
                h.base
            ))
            .bearer_auth(mako_service::oidc::demo::mint(
                mako_service::oidc::demo::persona("nb").unwrap()
            ))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn invalid_bindings_and_changed_delivery_bytes_leave_corrected_delivery_retryable() {
    let h = harness().await;
    seed(&h).await;
    let good = completion("retriable", "202701010000?+00:303", false);
    let baseline = snapshot(&h).await;
    for (field, value) in [
        ("tenantid", json!("foreign")),
        ("tenantid", Value::Null),
        (
            "source",
            json!(mako_service::cloudevent::engine_source("foreign")),
        ),
    ] {
        let mut bad = good.clone();
        bad[field] = value;
        assert_eq!(h.ingest(&bad).await.status(), 403, "{field}");
        assert_eq!(snapshot(&h).await, baseline);
    }
    for field in [
        "tenant",
        "process_id",
        "pid",
        "malo_id",
        "nba",
        "receipt_digest",
        "fv",
    ] {
        let mut bad = good.clone();
        bad["data"]["paket"]["origin"][field] = json!("invalid");
        assert_eq!(h.ingest(&bad).await.status(), 422, "{field}");
        assert_eq!(snapshot(&h).await, baseline);
    }
    for field in ["operation", "effective_at"] {
        let mut bad = good.clone();
        bad["data"]["paket"]["changes"][0]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert_eq!(h.ingest(&bad).await.status(), 422);
        assert_eq!(snapshot(&h).await, baseline);
    }
    assert_eq!(
        h.http
            .post(format!("{}/api/v1/events", h.base))
            .json(&good)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(h.ingest(&good).await.status(), 202);
    let accepted = snapshot(&h).await;
    let mut changed = good.clone();
    changed["time"] = "2026-12-12T11:00:00Z".into();
    assert_eq!(h.ingest(&changed).await.status(), 409);
    assert_eq!(snapshot(&h).await, accepted);
    let mut disguised = good.clone();
    disguised["makopid"] = json!(55692);
    disguised["data"]["pid"] = json!(55692);
    disguised["data"]["paket"] = Value::Null;
    assert_eq!(h.ingest(&disguised).await.status(), 409);
    assert_eq!(snapshot(&h).await, accepted);
    let competing = completion("competing", "202701010000?+00:303", true);
    assert_eq!(h.ingest(&competing).await.status(), 409);
    assert_eq!(snapshot(&h).await, accepted);
    sqlx::query("DELETE FROM nb_contracts WHERE tenant = $1")
        .bind(TENANT)
        .execute(&h.pool)
        .await
        .unwrap();
    assert_eq!(h.ingest(&good).await.status(), 202);
    assert_eq!(snapshot(&h).await, accepted);
    assert_eq!(read(&h, "2027-01-01T00:00:00Z").await["status"], "assigned");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn writes_and_notifications_roll_back_and_concurrent_conflicts_have_one_winner() {
    let h = harness().await;
    seed(&h).await;
    let event = completion("rollback", "202701010000?+00:303", false);
    let baseline = snapshot(&h).await;
    for (break_sql, restore_sql) in [
        (
            "ALTER TABLE paket_changes RENAME TO paket_changes_unavailable",
            "ALTER TABLE paket_changes_unavailable RENAME TO paket_changes",
        ),
        (
            "ALTER TABLE event_outbox RENAME TO event_outbox_unavailable",
            "ALTER TABLE event_outbox_unavailable RENAME TO event_outbox",
        ),
    ] {
        sqlx::raw_sql(break_sql).execute(&h.pool).await.unwrap();
        assert_eq!(h.ingest(&event).await.status(), 500);
        sqlx::raw_sql(restore_sql).execute(&h.pool).await.unwrap();
        assert_eq!(snapshot(&h).await, baseline);
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM processed_events WHERE tenant = $1 AND event_id = 'rollback'",
        )
        .bind(TENANT)
        .fetch_one(&h.pool)
        .await
        .unwrap();
        assert_eq!(count, 0);
    }
    assert_eq!(h.ingest(&event).await.status(), 202);
    let a = completion("race-a", "202702010000?+00:303", false);
    let b = completion("race-b", "202702010000?+00:303", true);
    let (a, b) = tokio::join!(h.ingest(&a), h.ingest(&b));
    let mut statuses = [a.status().as_u16(), b.status().as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [202, 409]);
    assert_eq!(snapshot(&h).await["changes"].as_array().unwrap().len(), 2);
}
