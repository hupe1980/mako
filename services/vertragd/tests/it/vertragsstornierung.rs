//! The contract Stornierung on `POST /api/v1/vertraege/{id}/stornieren`, with
//! verified tokens: who may make it, what it records, and what a market
//! answer finds afterwards.

use std::sync::Arc;

use mako_service::oidc::{OidcVerifier, demo};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt as _;
use uuid::Uuid;
use vertragd::pg;

use super::dispatch_integration::{make_kunde, test_pool, vertrag_input};

const TENANT: &str = demo::TENANT;
const LF_MP_ID: &str = "9900357000028";
const KEY: &str = "the-configured-contract-webhook-key";

fn app(pool: &PgPool) -> axum::Router {
    let mut cfg: vertragd::config::VertragdConfig =
        toml::from_str(include_str!("../../../../deploy/demo/vertragd.toml")).unwrap();
    cfg.allow_insecure_no_auth = false;
    cfg.inbound_secret = Some(KEY.to_owned());
    assert_eq!(cfg.lf_mp_id, LF_MP_ID);
    vertragd::handlers::router(
        Arc::new(vertragd::handlers::Ctx {
            pool: pool.clone(),
            cfg: Arc::new(cfg),
            http: reqwest::Client::new(),
        }),
        Arc::new(
            mako_service::cedar::CedarEnforcer::from_policy_str(include_str!(
                "../../policies/vertragd.cedar"
            ))
            .unwrap(),
        ),
    )
    .layer(axum::Extension(mako_service::oidc::ExpectedTenant(
        TENANT.to_owned(),
    )))
    .layer(axum::Extension(OidcVerifier::from_jwks_for_testing(
        demo::ISSUER,
        demo::AUDIENCE,
        demo::jwks(),
    )))
}

/// `POST …/stornieren` as `persona`, or with no token.
async fn stornieren(pool: &PgPool, id: Uuid, persona: Option<&demo::Persona>) -> (u16, Value) {
    let mut request = axum::http::Request::post(format!("/api/v1/vertraege/{id}/stornieren"));
    if let Some(persona) = persona {
        request = request.header("authorization", format!("Bearer {}", demo::mint(persona)));
    }
    let response = app(pool)
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// Deliver a signed market event.
async fn market_event(pool: &PgPool, event: &Value) -> u16 {
    let body = serde_json::to_vec(event).unwrap();
    let mut request = axum::http::Request::post("/api/v1/events")
        .header("content-type", "application/cloudevents+json");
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
    app(pool)
        .oneshot(request.body(axum::body::Body::from(body)).unwrap())
        .await
        .unwrap()
        .status()
        .as_u16()
}

fn answer(id: &str, process: &str, pid: u32, outcome: &str) -> Value {
    json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0", "id": id, "source": mako_service::source("marktd", TENANT),
        "type": mako_events::mako::PROCESS_COMPLETED,
        "data": { "process_id": process, "pid": pid, "accepted": outcome != "rejected",
                  "outcome": outcome, "antwortcode": "E15", "codeliste": "S_0086" },
    })
}

/// A contract whose every component's Anmeldung is with the market, as
/// process `{prefix}-{n}`.
async fn angemeldeter_vertrag(pool: &PgPool, erp: &str, komponenten: usize) -> pg::InsertedVertrag {
    let kunde = make_kunde(pool, TENANT).await;
    let mut input = vertrag_input(erp);
    for _ in 1..komponenten {
        let mut second = vertrag_input(erp).komponenten.remove(0);
        second.malo_id = Some("51238696020".to_owned());
        input.komponenten.push(second);
    }
    let created = pg::insert_versorgungsvertrag(pool, kunde, TENANT, LF_MP_ID, &input)
        .await
        .expect("create");
    for (n, k) in created.komponenten.iter().enumerate() {
        sqlx::query(
            "UPDATE vertragskomponenten SET status = 'ANGEMELDET', mako_process_id = $2
              WHERE id = $1",
        )
        .bind(k.id)
        .bind(format!("{erp}-{n}"))
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE versorgungsvertraege SET status = 'IN_BEARBEITUNG' WHERE id = $1")
        .bind(created.id)
        .execute(pool)
        .await
        .unwrap();
    created
}

async fn events_of(pool: &PgPool, ce_type: &str, contract: Uuid) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT envelope FROM event_outbox
          WHERE ce_type = $1 AND envelope->>'correlationid' = $2 ORDER BY seq",
    )
    .bind(ce_type)
    .bind(contract.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn stand(pool: &PgPool, contract: Uuid) -> (String, String, Option<String>) {
    sqlx::query_as(
        "SELECT v.status, k.status, k.storno_anmeldung FROM vertragskomponenten k
           JOIN versorgungsvertraege v ON v.id = k.vertrag_id
          WHERE v.id = $1 ORDER BY k.mako_process_id DESC LIMIT 1",
    )
    .bind(contract)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The Stornierung of a contract withdraws no Anmeldung that already left, so
/// the market process must stay on record until the market has answered it:
/// marked on the component, announced for a person, and moved by the
/// Netzbetreiber's confirmation instead of that confirmation being answered
/// 200 and dropped — which leaves the Marktlokation zugeordnet to this
/// Lieferant with no contract and nobody told. A redelivery records nothing
/// twice, and the contract names the credential that storniert it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_late_confirmation_after_the_contract_stornierung_is_recorded_once() {
    let (pool, _pg) = test_pool().await;
    let created = angemeldeter_vertrag(&pool, "S-SPAET", 1).await;
    let lf = demo::persona("lf").unwrap();

    let (status, body) = stornieren(&pool, created.id, Some(lf)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "STORNIERT");
    assert_eq!(
        body["marktprozesse_offen"],
        json!([{ "vorgang": "anmeldung", "process_id": "S-SPAET-0", "stand": "offen" }])
    );
    assert_eq!(
        stand(&pool, created.id).await,
        (
            "STORNIERT".to_owned(),
            "STORNIERT".to_owned(),
            Some("OFFEN".to_owned())
        )
    );

    // Who and when, on the contract and nowhere outward.
    let (von, am): (Option<String>, Option<time::OffsetDateTime>) = sqlx::query_as(
        "SELECT storniert_von, storniert_am FROM versorgungsvertraege WHERE id = $1",
    )
    .bind(created.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(von.as_deref(), Some(lf.sub));
    assert!(am.is_some());
    let outward: Vec<String> =
        sqlx::query_scalar("SELECT envelope::text FROM event_outbox WHERE kind <> 'command'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(!outward.is_empty());
    assert!(
        outward.iter().all(|e| !e.contains(lf.sub)),
        "the actor's subject leaves the service: {outward:?}"
    );

    let marktprozess = mako_events::vertrag::STORNIERUNG_MARKTPROZESS;
    let events = events_of(&pool, marktprozess, created.id).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["data"]["stand"], "offen");
    assert_eq!(events[0]["data"]["process_id"], "S-SPAET-0");
    assert_eq!(events[0]["data"]["erp_contract_id"], "S-SPAET");
    assert!(events[0]["data"]["antwortcode"].is_null());

    let owed = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM event_outbox
                  WHERE kind = 'command' AND delivered_at IS NULL AND dead_lettered_at IS NULL",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let owed_before = owed().await;

    // The Netzbetreiber confirms the Anmeldung nobody storniert.
    let confirmation = answer("ce-spaet-1", "S-SPAET-0", 55_002, "accepted");
    assert_eq!(market_event(&pool, &confirmation).await, 200);
    assert_eq!(
        stand(&pool, created.id).await,
        (
            "STORNIERT".to_owned(),
            "STORNIERT".to_owned(),
            Some("BESTAETIGT".to_owned())
        ),
        "the contract stays ended; the confirmation is on the mark"
    );
    let events = events_of(&pool, marktprozess, created.id).await;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[1]["data"]["stand"], "bestaetigt");
    assert_eq!(events[1]["causationid"], "ce-spaet-1");
    assert!(
        events_of(
            &pool,
            mako_events::vertrag::LIEFERBEGINN_BESTAETIGT,
            created.id
        )
        .await
        .is_empty(),
        "no supply begins under an ended contract"
    );
    assert_eq!(
        owed().await,
        owed_before,
        "no reading order, no billing account"
    );

    // The same delivery again, and the same answer under a new event id.
    assert_eq!(market_event(&pool, &confirmation).await, 200);
    let again = answer("ce-spaet-2", "S-SPAET-0", 55_002, "accepted");
    assert_eq!(market_event(&pool, &again).await, 200);
    assert_eq!(events_of(&pool, marktprozess, created.id).await.len(), 2);

    // The operator storniert the process in processd; the receiver confirms.
    let storniert = answer("ce-spaet-3", "S-SPAET-0", 55_023, "cancelled");
    assert_eq!(market_event(&pool, &storniert).await, 200);
    assert_eq!(stand(&pool, created.id).await.2.as_deref(), Some("BEENDET"));
    let events = events_of(&pool, marktprozess, created.id).await;
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[2]["data"]["stand"], "beendet");
    assert_eq!(events[2]["data"]["antwortcode"], "E15");
    assert_eq!(events[2]["data"]["codeliste"], "S_0086");
    assert_eq!(
        events_of(
            &pool,
            mako_events::vertrag::LIEFERBEGINN_STORNIERT,
            created.id
        )
        .await
        .len(),
        2,
        "the component's end and the product's, announced by the Stornierung alone"
    );
}

/// The contract Stornierung is the Lieferant's: an MSB or ESA credential of
/// the tenant is refused before anything is read or written, and a refused
/// second Stornierung answers a stable code and none of the storage layer's
/// text.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_msb_credential_is_refused_the_contract_stornierung() {
    let (pool, _pg) = test_pool().await;
    let created = angemeldeter_vertrag(&pool, "S-MSB", 1).await;
    assert_eq!(stornieren(&pool, created.id, None).await.0, 401);
    for role in ["MSB", "ESA"] {
        let persona = demo::Persona {
            id: "fremd",
            name: "Fremde Rolle",
            sub: "fremde-rolle",
            roles: if role == "MSB" { &["MSB"] } else { &["ESA"] },
        };
        let (status, body) = stornieren(&pool, created.id, Some(&persona)).await;
        assert_eq!(status, 403, "{role}: {body}");
    }
    assert_eq!(
        stand(&pool, created.id).await,
        ("IN_BEARBEITUNG".to_owned(), "ANGEMELDET".to_owned(), None)
    );
    let announced: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();

    let lf = demo::persona("lf").unwrap();
    assert_eq!(stornieren(&pool, created.id, Some(lf)).await.0, 200);
    let (status, body) = stornieren(&pool, created.id, Some(lf)).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "vertrag_nicht_stornierbar");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        after - announced,
        3,
        "one Stornierung: component, product, market process"
    );
}

/// The two routes that end a component before supply began must leave the
/// same contract behind — the status its components derive, stored by the
/// one function. A contract holding a component the market refused ends
/// `ABGELEHNT` when its last open component is storniert; one holding a
/// component whose supply already ended keeps its status for the closing
/// worker, which alone stores `ABGELAUFEN` with its event. Neither closes the
/// product stream `cancelled` from `created`: two routes to the same
/// component states that disagree leave a consumer unable to tell what the
/// contract is, and a product that was supplied was never only `created`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn both_routes_store_the_status_the_components_derive() {
    let (pool, _pg) = test_pool().await;
    for (mix, vertrag_status) in [("ABGELEHNT", "ABGELEHNT"), ("BEENDET", "IN_BEARBEITUNG")] {
        let seen = mixed_contract_on_both_routes(&pool, mix, vertrag_status).await;
        assert_eq!(seen[0], seen[1], "the routes disagree on {mix}");
        assert_eq!(
            seen[0],
            (
                vertrag_status.to_owned(),
                false,
                vec![mix.to_owned(), "STORNIERT".to_owned()],
                1,
                0
            ),
            "{mix}"
        );
    }
}

/// What each route leaves of a contract whose first component is `mix` and
/// whose second is storniert: the contract's status, whether it is completed,
/// the component statuses, and the `lieferbeginn.storniert` events — all and
/// those closing the product.
async fn mixed_contract_on_both_routes(
    pool: &PgPool,
    mix: &str,
    vertrag_status: &str,
) -> Vec<(String, bool, Vec<String>, usize, usize)> {
    let pool = pool.clone();
    let lf = demo::persona("lf").unwrap();
    let mut seen = Vec::new();
    for route in ["vertrag", "markt"] {
        let erp = format!("S-{mix}-{route}");
        let created = angemeldeter_vertrag(&pool, &erp, 2).await;
        // An ended supply names its last day.
        sqlx::query(
            "UPDATE vertragskomponenten
                SET status = $2, lieferende = CASE WHEN $2 = 'BEENDET' THEN lieferbeginn END
              WHERE id = $1",
        )
        .bind(created.komponenten[0].id)
        .bind(mix)
        .execute(&pool)
        .await
        .unwrap();
        if route == "vertrag" {
            let (status, body) = stornieren(&pool, created.id, Some(lf)).await;
            assert_eq!(status, 200, "{body}");
            assert_eq!(body["status"], vertrag_status);
        } else {
            let ce = answer(
                &format!("ce-{mix}"),
                &format!("{erp}-1"),
                55_023,
                "cancelled",
            );
            assert_eq!(market_event(&pool, &ce).await, 200);
        }
        let komponenten: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM vertragskomponenten WHERE vertrag_id = $1
              ORDER BY mako_process_id",
        )
        .bind(created.id)
        .fetch_all(&pool)
        .await
        .unwrap();
        let (vertrag, completed): (String, bool) = sqlx::query_as(
            "SELECT status, completed_at IS NOT NULL FROM versorgungsvertraege WHERE id = $1",
        )
        .bind(created.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let storniert = events_of(
            &pool,
            mako_events::vertrag::LIEFERBEGINN_STORNIERT,
            created.id,
        )
        .await;
        let products = storniert
            .iter()
            .filter(|e| e["data"]["profile"] == "product-lifecycle@1")
            .count();
        seen.push((vertrag, completed, komponenten, storniert.len(), products));
    }
    seen
}

/// An Anmeldung delivered while the contract was being storniert reaches
/// `processd` after the component ended. Its process must still be named on
/// the component and announced: dropped, the Netzbetreiber's answer finds no
/// component and nobody knows a process is open.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_anmeldung_delivered_during_the_stornierung_names_its_process() {
    let (pool, _pg) = test_pool().await;
    let kunde = make_kunde(&pool, TENANT).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, TENANT, LF_MP_ID, &vertrag_input("S-RACE"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;
    let mut tx = pool.begin().await.unwrap();
    pg::storniere_vertrag_tx(&mut tx, created.id, TENANT, "svc-test")
        .await
        .expect("storniere");
    tx.commit().await.unwrap();
    assert_eq!(stand(&pool, created.id).await.2, None);

    let delivered = mako_service::outbox::Delivered {
        ce_type: "LIEFERBEGINN".to_owned(),
        subject: Some(format!("{TENANT}/LIEFERBEGINN:{komp}")),
        reply: Some(json!({ "process_id": "P-RACE" })),
    };
    let mut conn = pool.acquire().await.unwrap();
    vertragd::outbound::follow_up(&mut conn, &delivered)
        .await
        .unwrap();
    vertragd::outbound::follow_up(&mut conn, &delivered)
        .await
        .unwrap();

    let (status, process, mark): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, mako_process_id, storno_anmeldung FROM vertragskomponenten
          WHERE id = $1",
    )
    .bind(komp)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "STORNIERT");
    assert_eq!(process.as_deref(), Some("P-RACE"));
    assert_eq!(mark.as_deref(), Some("OFFEN"));
    let events = events_of(
        &pool,
        mako_events::vertrag::STORNIERUNG_MARKTPROZESS,
        created.id,
    )
    .await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["data"]["process_id"], "P-RACE");
    assert_eq!(events[0]["data"]["vorgang"], "anmeldung");
    assert_eq!(events[0]["data"]["stand"], "offen");
}
