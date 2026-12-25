//! Receiving a CloudEvent commits its source-scoped marker with all of its contract writes.

use std::sync::Arc;

use reqwest::StatusCode;
use sqlx::PgPool;
use vertragd::pg;

use super::dispatch_integration::{make_kunde, test_pool, vertrag_input};

const TENANT: &str = "9800000000023";

const OFFER_KEY: &str = "productd-quotation-key";
pub(super) const KEY: &str = "the-configured-contract-webhook-key";

pub(super) fn signed_event(
    request: reqwest::RequestBuilder,
    event: &serde_json::Value,
) -> reqwest::RequestBuilder {
    let body = serde_json::to_vec(event).unwrap();
    let mut request = request.header("content-type", "application/cloudevents+json");
    for (name, value) in mako_service::webhook::configured_headers(
        KEY,
        event["id"].as_str().unwrap(),
        time::OffsetDateTime::now_utc().unix_timestamp(),
        &body,
    )
    .unwrap()
    {
        request = request.header(name, value);
    }
    request.body(body)
}

fn app(pool: &PgPool) -> axum::Router {
    let cfg: vertragd::config::VertragdConfig = serde_json::from_value(serde_json::json!({
        "database": { "url": "postgres://unused" },
        "tenant": TENANT,
        "lf_mp_id": TENANT,
        "processd_url": "http://processd.invalid",
        "accountingd_url": "http://accountingd.invalid",
        "edmd_url": "http://edmd.invalid",
        "allow_insecure_no_auth": true,
        "inbound_secret": KEY,
        "angebot_secret": OFFER_KEY,
    }))
    .expect("config");
    let enforcer = mako_service::cedar::CedarEnforcer::from_policy_str(include_str!(
        "../../policies/vertragd.cedar"
    ))
    .expect("policies");
    vertragd::handlers::router(
        Arc::new(vertragd::handlers::Ctx {
            pool: pool.clone(),
            cfg: Arc::new(cfg),
            http: reqwest::Client::new(),
        }),
        Arc::new(enforcer),
    )
}

async fn post(pool: &PgPool, path: &str, body: &serde_json::Value) -> StatusCode {
    signed_post(
        pool,
        path,
        body,
        if path == "/api/v1/events" {
            KEY
        } else {
            OFFER_KEY
        },
    )
    .await
}

async fn signed_post(pool: &PgPool, path: &str, body: &serde_json::Value, key: &str) -> StatusCode {
    signed_as(
        pool,
        path,
        body,
        key,
        body["id"].as_str().unwrap_or("missing"),
    )
    .await
}

async fn signed_as(
    pool: &PgPool,
    path: &str,
    body: &serde_json::Value,
    key: &str,
    id: &str,
) -> StatusCode {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app(pool);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let body = serde_json::to_vec(body).unwrap();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let signature =
        mako_service::webhook::sign_all(&[key, "another-active-webhook-key"], id, now, &body)
            .unwrap();
    let status = reqwest::Client::new()
        .post(format!("http://{addr}{path}"))
        .header(mako_service::webhook::ID_HEADER, id)
        .header(mako_service::webhook::TIMESTAMP_HEADER, now)
        .header(mako_service::webhook::SIGNATURE_HEADER, signature)
        .body(body)
        .send()
        .await
        .unwrap()
        .status();
    server.abort();
    status
}

async fn sql(pool: &PgPool, stmt: &'static str) {
    sqlx::raw_sql(stmt).execute(pool).await.unwrap();
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_confirmation_that_fails_once_is_applied_on_redelivery() {
    let (pool, _pg) = test_pool().await;
    let kunde = make_kunde(&pool, TENANT).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, TENANT, TENANT, &vertrag_input("C-IN"))
            .await
            .expect("create");
    sqlx::query("UPDATE vertragskomponenten SET mako_process_id = 'P-1' WHERE vertrag_id = $1")
        .bind(created.id)
        .execute(&pool)
        .await
        .unwrap();
    let ce = serde_json::json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0",
        "id": "ce-confirm-1",
        "source": mako_service::source("marktd", TENANT),
        "type": mako_events::mako::PROCESS_COMPLETED,
        "data": { "process_id": "P-1", "accepted": true, "malo_id": "51238696012" },
    });

    assert_eq!(
        signed_post(&pool, "/api/v1/events", &ce, "retired-contract-webhook-key").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        signed_as(&pool, "/api/v1/events", &ce, KEY, "other").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        signed_post(&pool, "/api/v1/events", &ce, OFFER_KEY).await,
        StatusCode::UNAUTHORIZED
    );
    for source in [
        mako_service::source("productd", TENANT),
        mako_service::cloudevent::engine_source(TENANT),
    ] {
        let mut wrong = ce.clone();
        wrong["source"] = source.into();
        assert_eq!(
            post(&pool, "/api/v1/events", &wrong).await,
            StatusCode::UNAUTHORIZED
        );
    }
    for source in [
        mako_service::cloudevent::engine_source("south"),
        mako_service::source("productd", "south"),
    ] {
        let mut foreign = ce.clone();
        foreign["source"] = source.into();
        foreign["tenantid"] = TENANT.into();
        assert_eq!(
            post(&pool, "/api/v1/events", &foreign).await,
            StatusCode::FORBIDDEN
        );
    }
    let mut invalid = ce.clone();
    invalid["specversion"] = "0.3".into();
    assert_eq!(
        post(&pool, "/api/v1/events", &invalid).await,
        StatusCode::BAD_REQUEST
    );
    let mut ce = ce;
    ce["dataclassification"] = "restricted".into();
    ce["datacategory"] = "sensitive".into();
    for label in ["public", "internal", "unknown"] {
        let mut invalid = ce.clone();
        invalid["dataclassification"] = label.into();
        assert_eq!(
            post(&pool, "/api/v1/events", &invalid).await,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    for patch in [
        serde_json::json!({"pid":4295022298_u64}),
        serde_json::json!({"accepted":null}),
        serde_json::json!({"outcome":"rejected"}),
        serde_json::json!({"pid":55003}),
        serde_json::json!({"pid":44002}),
        serde_json::json!({"pid":55017}),
        serde_json::json!({"new_supplier":"9900357000004"}),
        serde_json::json!({"malo_id":"51238696782"}),
    ] {
        let mut invalid = ce.clone();
        invalid["data"]
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert_eq!(
            post(&pool, "/api/v1/events", &invalid).await,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{invalid}"
        );
    }
    let mut crossed = ce.clone();
    crossed["subject"] = "P-2".into();
    assert_eq!(
        post(&pool, "/api/v1/events", &crossed).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut unrelated = ce.clone();
    unrelated["type"] = mako_events::vpp::DISPATCH_CONFIRMED.into();
    unrelated["id"] = "other-workflow".into();
    assert_eq!(
        post(&pool, "/api/v1/events", &unrelated).await,
        StatusCode::OK
    );
    let before: String =
        sqlx::query_scalar("SELECT status FROM vertragskomponenten WHERE vertrag_id=$1")
            .bind(created.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(before, "ANGELEGT");
    // The work after the marker fails: the follow-up obligations cannot be
    // enqueued.
    sql(
        &pool,
        "ALTER TABLE event_outbox RENAME TO event_outbox_away",
    )
    .await;
    assert!(post(&pool, "/api/v1/events", &ce).await.is_server_error());
    sql(
        &pool,
        "ALTER TABLE event_outbox_away RENAME TO event_outbox",
    )
    .await;

    // makod redelivers the same event.
    assert_eq!(post(&pool, "/api/v1/events", &ce).await, StatusCode::OK);
    assert_eq!(post(&pool, "/api/v1/events", &ce).await, StatusCode::OK);
    let mut changed = ce.clone();
    changed["data"]["accepted"] = false.into();
    assert_eq!(
        post(&pool, "/api/v1/events", &changed).await,
        StatusCode::CONFLICT
    );
    changed["id"] = "late-verdict".into();
    assert_eq!(
        post(&pool, "/api/v1/events", &changed).await,
        StatusCode::OK
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM vertragskomponenten WHERE vertrag_id = $1")
            .bind(created.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        status, "BESTAETIGT",
        "the redelivery must apply the confirmation, not be deduplicated away"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_accepted_angebot_that_fails_once_is_contracted_on_redelivery() {
    let (pool, _pg) = test_pool().await;
    let angebot_id = uuid::Uuid::new_v4();
    let ce = serde_json::json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0",
        "id": "ce-angebot-1",
        "source": mako_service::source("productd", TENANT),
        "type": mako_events::tarif::ANGEBOT_ANGENOMMEN,
        "subject": angebot_id.to_string(),
        "data": {
            "angebot_id": angebot_id.to_string(),
            "angebotsnummer": "A-1",
            "interessent_name": "Muster GmbH",
            "lieferbeginn": "2027-01-01",
            "positionen": [
                {"standort_bezeichnung":"A","sparte":"STROM","product_code":"ONE"},
                {"standort_bezeichnung":"B","sparte":"STROM","product_code":"TWO"}
            ],
            "laufzeit_monate": 12,
        },
    });

    assert_eq!(
        signed_post(&pool, "/api/v1/webhooks/angebot", &ce, KEY).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(&pool, "/api/v1/events", &ce).await,
        StatusCode::BAD_REQUEST
    );
    sql(
        &pool,
        "ALTER TABLE versorgungsvertraege ADD CONSTRAINT reject_second_site CHECK (standort_bezeichnung <> 'B')",
    )
    .await;
    assert!(
        post(&pool, "/api/v1/webhooks/angebot", &ce)
            .await
            .is_server_error()
    );
    let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM received_events), (SELECT count(*) FROM kunden),
                (SELECT count(*) FROM rahmenvertraege), (SELECT count(*) FROM versorgungsvertraege),
                (SELECT count(*) FROM event_outbox)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0, 0, 0, 0));
    sql(
        &pool,
        "ALTER TABLE versorgungsvertraege DROP CONSTRAINT reject_second_site",
    )
    .await;

    assert_eq!(
        post(&pool, "/api/v1/webhooks/angebot", &ce).await,
        StatusCode::CREATED,
        "the redelivery must contract the Angebot, not be deduplicated away"
    );
    let mut another = ce.clone();
    let another_offer = uuid::Uuid::new_v4().to_string();
    another["id"] = "offer-2".into();
    let mut wrong = another.clone();
    wrong["source"] = mako_service::source("marktd", TENANT).into();
    assert_eq!(
        post(&pool, "/api/v1/webhooks/angebot", &wrong).await,
        StatusCode::UNAUTHORIZED
    );
    another["subject"] = serde_json::json!(another_offer);
    another["data"]["angebot_id"] = serde_json::json!(another_offer);
    another["data"]["angebotsnummer"] = serde_json::json!("A-2");
    let route = "/api/v1/webhooks/angebot";
    let mut crossed = another.clone();
    crossed["subject"] = ce["subject"].clone();
    assert_eq!(
        post(&pool, route, &crossed).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (first, replay) = tokio::join!(post(&pool, route, &another), post(&pool, route, &another));
    let mut statuses = [first.as_u16(), replay.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 201]);
    let mut changed = another.clone();
    changed["data"]["angebotsnummer"] = "altered".into();
    assert_eq!(post(&pool, route, &changed).await, StatusCode::CONFLICT);
    let counts: (i64,i64) = sqlx::query_as("SELECT (SELECT count(*) FROM received_events), (SELECT count(*) FROM versorgungsvertraege)").fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (2, 4));
    for invalid in [
        serde_json::json!({"id":"1"}),
        serde_json::json!({"source":"/mako","id":"a".repeat(257)}),
    ] {
        assert_eq!(
            post(&pool, "/api/v1/events", &invalid).await,
            StatusCode::BAD_REQUEST
        );
    }
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM rahmenvertraege WHERE erp_rahmenvertrag_id = $1")
            .bind(angebot_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(n, 1);

    // A third delivery is a replay.
    assert_eq!(
        post(&pool, "/api/v1/webhooks/angebot", &ce).await,
        StatusCode::OK
    );
}

/// The contract's § 13 BGB Verbraucher status reaches accountingd with its own
/// command when the NB confirms, as a value or as an explicit `null` — the
/// contract is its one source, so an unrecorded status clears a stale one
/// rather than leaving it in place.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_confirmation_sends_the_contracts_verbraucher_status() {
    let (pool, _pg) = test_pool().await;
    let kunde = make_kunde(&pool, TENANT).await;
    for (n, status) in [Some(false), Some(true), None].into_iter().enumerate() {
        let mut input = vertrag_input(&format!("C-VB-{n}"));
        input.verbraucher = status;
        let created = pg::insert_versorgungsvertrag(&pool, kunde, TENANT, TENANT, &input)
            .await
            .expect("create");
        let process = format!("P-VB-{n}");
        sqlx::query("UPDATE vertragskomponenten SET mako_process_id = $1 WHERE vertrag_id = $2")
            .bind(&process)
            .bind(created.id)
            .execute(&pool)
            .await
            .unwrap();
        let ce = serde_json::json!({
            "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0",
            "id": format!("ce-vb-{n}"),
            "source": mako_service::source("marktd", TENANT),
            "type": mako_events::mako::PROCESS_COMPLETED,
            "data": { "process_id": process, "accepted": true, "malo_id": "51238696012" },
        });
        assert_eq!(post(&pool, "/api/v1/events", &ce).await, StatusCode::OK);
        let body: serde_json::Value = sqlx::query_scalar(
            "SELECT envelope->'body' FROM event_outbox
              WHERE kind = 'command' AND ce_type = 'VERBRAUCHER'
                AND event_id LIKE '%' || $1",
        )
        .bind(created.komponenten[0].id.to_string())
        .fetch_one(&pool)
        .await
        .expect("one Verbraucher command per confirmed component");
        assert_eq!(
            body,
            serde_json::json!({ "verbraucher": status }),
            "{status:?}"
        );
    }
}

/// A confirmed Stornierung of a component's Anmeldung — 55023 for Strom,
/// 44023 for Gas — ends the component `STORNIERT` and the contract with it;
/// redelivered against the stornierte component it changes nothing. A
/// cancellation of the other Sparte's PID is not this component's answer.
/// The end is announced once, with the caller's reference and `anlass` =
/// `marktantwort`, and the product ends `cancelled` with it: a silent end
/// leaves the ERP waiting on an Anmeldung that no longer exists.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_confirmed_stornierung_of_the_anmeldung_ends_the_component() {
    let (pool, _pg) = test_pool().await;
    let kunde = make_kunde(&pool, TENANT).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, TENANT, TENANT, &vertrag_input("C-STORNO"))
            .await
            .expect("create");
    let sparte: String =
        sqlx::query_scalar("SELECT sparte FROM vertragskomponenten WHERE vertrag_id = $1")
            .bind(created.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let (own, other) = if sparte == "STROM" {
        (55_023, 44_023)
    } else {
        (44_023, 55_023)
    };
    sqlx::query(
        "UPDATE vertragskomponenten SET mako_process_id = 'P-STORNO', status = 'ANGEMELDET'
          WHERE vertrag_id = $1",
    )
    .bind(created.id)
    .execute(&pool)
    .await
    .unwrap();
    let ce = |id: &str, pid: u32| {
        serde_json::json!({
            "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
            "specversion": "1.0", "id": id, "source": mako_service::source("marktd", TENANT),
            "type": mako_events::mako::PROCESS_COMPLETED,
            "data": { "process_id": "P-STORNO", "pid": pid, "accepted": true,
                      "outcome": "cancelled", "antwortcode": "E15",
                      "codeliste": if pid == 55_023 { "S_0086" } else { "G_0004" } },
        })
    };
    let status = || {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, String)>(
                "SELECT k.status, v.status FROM vertragskomponenten k
                   JOIN versorgungsvertraege v ON v.id = k.vertrag_id WHERE v.id = $1",
            )
            .bind(created.id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(
        post(&pool, "/api/v1/events", &ce("ce-storno-other", other)).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(status().await.0, "ANGEMELDET");
    assert_eq!(
        post(&pool, "/api/v1/events", &ce("ce-storno-1", own)).await,
        StatusCode::OK
    );
    assert_eq!(
        status().await,
        ("STORNIERT".to_owned(), "STORNIERT".to_owned())
    );
    let announced = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT envelope FROM event_outbox WHERE ce_type = $1
                  ORDER BY envelope->'data' ? 'profile'",
            )
            .bind(mako_events::vertrag::LIEFERBEGINN_STORNIERT)
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    // The component's own end, then the product's: this Stornierung leaves
    // the whole contract STORNIERT.
    let events = announced().await;
    assert_eq!(events.len(), 2, "{events:?}");
    for event in &events {
        assert_eq!(event["causationid"], "ce-storno-1");
        assert_eq!(event["subject"], created.id.to_string());
    }
    let product = &events[1]["data"];
    assert_eq!(product["profile"], "product-lifecycle@1");
    assert_eq!(product["state"], "cancelled");
    assert_eq!(product["previous_state"], "created");
    assert_eq!(product["reason"]["code"], "withdrawn");
    assert_eq!(product["extensions"]["de.mako"]["anlass"], "marktantwort");
    let data = &events[0]["data"];
    assert!(data.get("profile").is_none(), "{data}");
    assert_eq!(data["erp_contract_id"], "C-STORNO");
    assert_eq!(data["komp_id"], created.komponenten[0].id.to_string());
    assert_eq!(data["anlass"], "marktantwort");
    assert_eq!(data["antwortcode"], "E15");
    assert_eq!(
        data["codeliste"],
        if own == 55_023 { "S_0086" } else { "G_0004" }
    );
    assert_eq!(
        post(&pool, "/api/v1/events", &ce("ce-storno-2", own)).await,
        StatusCode::OK
    );
    assert_eq!(
        status().await,
        ("STORNIERT".to_owned(), "STORNIERT".to_owned())
    );
    assert_eq!(announced().await.len(), 2);
}

/// The grid operator's answer to one component is announced with the
/// references of whoever handed the contract over — and a refusal carries the
/// Antwortcode with the Codeliste that defines it, which is also what the
/// component stores.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_grid_operators_answer_is_announced_with_the_callers_reference() {
    let (pool, _pg) = test_pool().await;
    let kunde = make_kunde(&pool, TENANT).await;
    for (reference, process, data) in [
        (
            "C-OK",
            "P-OK",
            serde_json::json!({ "process_id": "P-OK", "accepted": true, "malo_id": "51238696012" }),
        ),
        (
            "C-NO",
            "P-NO",
            serde_json::json!({
                "process_id": "P-NO", "accepted": false, "outcome": "rejected",
                "antwortcode": "A02", "codeliste": "E_0622", "reason": "abgelehnt",
            }),
        ),
    ] {
        let created =
            pg::insert_versorgungsvertrag(&pool, kunde, TENANT, TENANT, &vertrag_input(reference))
                .await
                .expect("create");
        sqlx::query("UPDATE vertragskomponenten SET mako_process_id = $1 WHERE vertrag_id = $2")
            .bind(process)
            .bind(created.id)
            .execute(&pool)
            .await
            .unwrap();
        let ce = serde_json::json!({
            "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0", "id": format!("ce-{process}"), "source": mako_service::source("marktd", TENANT),
            "type": mako_events::mako::PROCESS_COMPLETED, "data": data,
        });
        assert_eq!(post(&pool, "/api/v1/events", &ce).await, StatusCode::OK);
    }

    let event = |ce_type: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT envelope FROM event_outbox WHERE ce_type = $1",
            )
            .bind(ce_type)
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    let confirmed = event(mako_events::vertrag::LIEFERBEGINN_BESTAETIGT).await;
    assert_eq!(confirmed.len(), 1, "{confirmed:?}");
    let data = &confirmed[0]["data"]["extensions"]["de.mako"];
    assert_eq!(data["erp_contract_id"], "C-OK");
    assert_eq!(data["customer_id"], kunde.to_string());
    assert_eq!(data["malo_id"], "51238696012");
    assert!(data["lieferbeginn"].is_string() && data["komp_id"].is_string());
    assert_eq!(confirmed[0]["subject"], data["vertrag_id"]);
    assert_eq!(
        confirmed[0]["dataschema"],
        "urn:open-utility-stack:product-lifecycle:1"
    );
    assert_eq!(confirmed[0]["data"]["state"], "pendingActive");

    let refused = event(mako_events::vertrag::LIEFERBEGINN_ABGELEHNT).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    let data = &refused[0]["data"];
    assert_eq!(data["erp_contract_id"], "C-NO");
    assert_eq!(data["antwortcode"], "A02");
    assert_eq!(data["codeliste"], "E_0622");
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT k.abgelehnt_erc FROM vertragskomponenten k
           JOIN versorgungsvertraege v ON v.id = k.vertrag_id WHERE v.erp_contract_id = 'C-NO'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored.as_deref(),
        Some("A02"),
        "the component keeps the code"
    );

    // The caller finds its contract by its own reference, whatever became of it.
    let found = pg::list_vertraege_by_referenz(&pool, TENANT, Some("C-NO"), None)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert!(
        pg::list_vertraege_by_referenz(&pool, "another-tenant", Some("C-NO"), None)
            .await
            .unwrap()
            .is_empty()
    );
    // The portfolio row says what the contract is.
    let portfolio = pg::list_portfolio_by_kunde(&pool, kunde, TENANT)
        .await
        .unwrap();
    assert!(
        portfolio
            .iter()
            .all(|row| row.vertragsart == "SONDERVERTRAG"),
        "{portfolio:?}"
    );
    assert!(!portfolio.is_empty());
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn one_process_per_operation_identifies_one_component_within_its_tenant() {
    let (pool, _pg) = test_pool().await;
    for (tenant, erp, collision) in [
        (TENANT, "A", false),
        ("other", "B", false),
        (TENANT, "C", true),
    ] {
        let kunde = make_kunde(&pool, tenant).await;
        let contract =
            pg::insert_versorgungsvertrag(&pool, kunde, tenant, TENANT, &vertrag_input(erp))
                .await
                .unwrap();
        for statement in [
            "UPDATE vertragskomponenten SET mako_process_id='supply' WHERE vertrag_id=$1",
            "UPDATE vertragskomponenten SET kuendigung_process_id='termination' WHERE vertrag_id=$1",
        ] {
            let update = sqlx::query(statement)
                .bind(contract.id)
                .execute(&pool)
                .await;
            if collision {
                assert!(
                    update
                        .unwrap_err()
                        .as_database_error()
                        .unwrap()
                        .is_unique_violation()
                );
            } else {
                assert_eq!(update.unwrap().rows_affected(), 1);
            }
        }
    }
}
