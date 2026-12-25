//! The sales edge against real PostgreSQL: the § 14a module at intake, the
//! Netzbetreiber's Beendigung der Zuordnung written back, an Ersatzversorgung
//! opened from its 55013, and the Kündigung beim Vorversorger holding the
//! Anmeldung until its answer.
//!
//! ```bash
//! just test-vertragd-db
//! ```

use std::sync::Arc;

use reqwest::StatusCode;
use sqlx::PgPool;
use time::macros::date;
use uuid::Uuid;
use vertragd::pg;

use super::dispatch_integration::{make_kunde, owed, test_pool, vertrag_input};

const TENANT: &str = "9900357000004";
/// The Netzbetreiber `vertrag_input` names.
const NB: &str = "9900000000001";
const MALO: &str = "51238696012";
const VORVERSORGER: &str = "9900357000011";

fn app(pool: &PgPool, policy: &str) -> axum::Router {
    let cfg: vertragd::config::VertragdConfig = serde_json::from_value(serde_json::json!({
        "database": { "url": "postgres://unused" },
        "tenant": TENANT,
        "lf_mp_id": TENANT,
        "processd_url": "http://processd.invalid",
        "accountingd_url": "http://accountingd.invalid",
        "edmd_url": "http://edmd.invalid",
        "ersatzversorgung_produkt": "STROM-ERSATZ-2026",
        "allow_insecure_no_auth": true,
        "inbound_secret": super::inbound_marker::KEY,
        "policy": { "nach_kuendigungsablehnung": policy },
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
    // The operator routes as `build` mounts them: a disabled verifier answers
    // every request as the dev principal.
    .layer(axum::Extension(mako_service::oidc::OidcVerifier::disabled(
        TENANT,
    )))
}

async fn post(
    pool: &PgPool,
    policy: &str,
    path: &str,
    body: &serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app(pool, policy);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let request = reqwest::Client::new().post(format!("http://{addr}{path}"));
    let r = if path == "/api/v1/events" {
        super::inbound_marker::signed_event(request, body)
    } else {
        request.json(body)
    }
    .send()
    .await
    .unwrap();
    let status = r.status();
    (status, r.json().await.unwrap_or(serde_json::Value::Null))
}

async fn events_of(pool: &PgPool, ce_type: &str) -> Vec<serde_json::Value> {
    sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE ce_type = $1 ORDER BY seq")
        .bind(ce_type)
        .fetch_all(pool)
        .await
        .unwrap()
}

fn ce(id: &str, ce_type: &str, subject: &str, data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0",
        "id": id,
        "source": mako_service::source("marktd", TENANT),
        "type": ce_type,
        "subject": subject,
        "data": data,
    })
}

/// A Strom contract, its component confirmed and supplying.
async fn laufender_vertrag(pool: &PgPool, erp: &str) -> Uuid {
    let kunde = make_kunde(pool, TENANT).await;
    let v = pg::insert_versorgungsvertrag(pool, kunde, TENANT, TENANT, &vertrag_input(erp))
        .await
        .expect("create");
    sqlx::query("UPDATE vertragskomponenten SET status = 'BESTAETIGT' WHERE vertrag_id = $1")
        .bind(v.id)
        .execute(pool)
        .await
        .unwrap();
    v.id
}

async fn lieferende(pool: &PgPool, vertrag_id: Uuid) -> Option<time::Date> {
    sqlx::query_scalar("SELECT lieferende FROM vertragskomponenten WHERE vertrag_id = $1")
        .bind(vertrag_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

// ── § 14a at intake ───────────────────────────────────────────────────────────

/// The module set a contract states is recorded from its Lieferbeginn; a set
/// BK8-22/010-A does not offer writes no contract at all.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_sect14a_module_set_travels_with_the_contract() {
    let (pool, _pg) = test_pool().await;
    let kunde = make_kunde(&pool, TENANT).await;
    let mut input = serde_json::to_value(vertrag_body("C-14A")).unwrap();
    input["komponenten"][0]["sect14a"] = serde_json::json!({ "module": ["MODUL_3", "MODUL_1"] });
    let (status, _) = post(
        &pool,
        "halten",
        &format!("/api/v1/kunden/{kunde}/vertraege"),
        &input,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (module, ab): (Vec<String>, time::Date) =
        sqlx::query_as("SELECT module, gueltig_von FROM komponenten_sect14a")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(module, vec!["MODUL_1", "MODUL_3"]);
    assert_eq!(ab, date!(2026 - 10 - 01));

    input["erp_contract_id"] = "C-14A-2".into();
    input["komponenten"][0]["sect14a"] = serde_json::json!({ "module": ["MODUL_1", "MODUL_2"] });
    let (status, body) = post(
        &pool,
        "halten",
        &format!("/api/v1/kunden/{kunde}/vertraege"),
        &input,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "sect14a_kombination_unzulaessig");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM versorgungsvertraege")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 1, "the refused contract is not written");
}

/// `vertrag_input` as the contract route's JSON body.
fn vertrag_body(erp: &str) -> serde_json::Value {
    serde_json::json!({
        "kundentyp": "B2C",
        "vertragsbeginn": "2026-10-01",
        "erp_contract_id": erp,
        "komponenten": [{
            "sparte": "STROM",
            "malo_id": MALO,
            "nb_mp_id": NB,
            "product_code": "STROM-BASIS-2026",
            "lieferbeginn": "2026-10-01",
            "lieferbeginn_anlass": "WECHSEL",
            "enfg_grundlage": "ZG1",
        }],
    })
}

// ── The Netzbetreiber ends the Zuordnung (55037) ──────────────────────────────

fn beendigung(id: &str, nb: &str, datum: Option<&str>) -> serde_json::Value {
    ce(
        id,
        mako_events::mako::PROCESS_INITIATED,
        "11111111-1111-4111-8111-111111111111",
        serde_json::json!({
            "pid": 55037, "malo_id": MALO, "grid_operator": nb,
            "transaktionsgrund": "E03", "process_date": datum,
        }),
    )
}

/// SR-086: the Zuordnungsende becomes the Lieferende of the component the
/// sender is the Netzbetreiber of — and nothing else's.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_zuordnungsende_is_written_back_from_its_netzbetreiber_only() {
    let (pool, _pg) = test_pool().await;
    let v = laufender_vertrag(&pool, "C-LOSS").await;

    let fremd = beendigung("ce-z-1", "9900000000002", Some("20270401"));
    assert_eq!(
        post(&pool, "halten", "/api/v1/events", &fremd).await.0,
        StatusCode::OK
    );
    assert_eq!(lieferende(&pool, v).await, None, "another NB ends nothing");

    let ohne_datum = beendigung("ce-z-2", NB, None);
    assert_eq!(
        post(&pool, "halten", "/api/v1/events", &ohne_datum).await.0,
        StatusCode::OK
    );
    assert_eq!(lieferende(&pool, v).await, None, "no date is guessed");

    let eigene = beendigung("ce-z-3", NB, Some("20270401"));
    assert_eq!(
        post(&pool, "halten", "/api/v1/events", &eigene).await.0,
        StatusCode::OK
    );
    // Ended zum 01.04.: the 31.03. is the last supplied day, so a successor
    // beginning on 01.04. neither overlaps nor leaves a day unbilled.
    assert_eq!(lieferende(&pool, v).await, Some(date!(2027 - 03 - 31)));
    let ev = events_of(&pool, mako_events::vertrag::ZUORDNUNG_BEENDET).await;
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["data"]["wechsel"], true);
    assert_eq!(ev[0]["data"]["zuordnungsende"], "2027-03-31");
    assert_eq!(ev[0]["data"]["erp_contract_id"], "C-LOSS");
    assert_eq!(
        owed(&pool, TENANT, "ABLESUNG_ENDE").await,
        1,
        "the Schlussablesung is ordered"
    );

    // A later Zuordnungsende does not extend a supply that already ends.
    let spaeter = beendigung("ce-z-4", NB, Some("20270701"));
    assert_eq!(
        post(&pool, "halten", "/api/v1/events", &spaeter).await.0,
        StatusCode::OK
    );
    assert_eq!(lieferende(&pool, v).await, Some(date!(2027 - 03 - 31)));
}

// ── Ersatzversorgung (55013) ──────────────────────────────────────────────────

fn eog(id: &str) -> serde_json::Value {
    ce(
        id,
        mako_events::mako::PROCESS_COMPLETED,
        "22222222-2222-4222-8222-222222222222",
        serde_json::json!({
            "pid": 55013, "malo_id": MALO, "new_supplier": TENANT, "grid_operator": NB,
            "process_date": "20261201", "eog_art": "ERSATZVERSORGUNG", "haushaltskunde": true,
            "ohne_antwort": false,
            "kunde_name": { "namensformat": "Z01", "teile": ["Mustermann", "Erika"] },
        }),
    )
}

/// SR-091: an accepted Ersatzversorgung opens one contract, three months long
/// and never registered, however often its outcome is delivered.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_ersatzversorgung_opens_one_contract() {
    let (pool, _pg) = test_pool().await;
    for (field, value) in [
        ("haushaltskunde", serde_json::Value::Null),
        ("accepted", false.into()),
        ("malo_id", "51238696782".into()),
        ("process_date", "invalid".into()),
    ] {
        let mut invalid = eog("ce-e-1");
        invalid["data"][field] = value;
        let (status, body) = post(&pool, "halten", "/api/v1/events", &invalid).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}");
        assert_eq!(body["code"], "market_answer_invalid");
    }
    let mut crossed = eog("ce-e-1");
    crossed["makopid"] = 55003.into();
    assert_eq!(
        post(&pool, "halten", "/api/v1/events", &crossed).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        post(&pool, "halten", "/api/v1/events", &eog("ce-e-1"))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        post(&pool, "halten", "/api/v1/events", &eog("ce-e-2"))
            .await
            .0,
        StatusCode::OK
    );

    let vertraege: Vec<(String, time::Date, Option<time::Date>)> = sqlx::query_as(
        "SELECT v.vertragsart, k.lieferbeginn, k.lieferende
           FROM versorgungsvertraege v JOIN vertragskomponenten k ON k.vertrag_id = v.id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        vertraege,
        vec![(
            "ERSATZVERSORGUNG".to_owned(),
            date!(2026 - 12 - 01),
            // Three months from 01.12.: the last day is 28.02.
            Some(date!(2027 - 02 - 28))
        )]
    );
    let ev = events_of(&pool, mako_events::vertrag::ERSATZVERSORGUNG_BEGONNEN).await;
    assert_eq!(ev.len(), 1);
    let data = &ev[0]["data"];
    assert_eq!(
        ev[0]["dataschema"],
        "urn:open-utility-stack:product-lifecycle:1"
    );
    assert_eq!(ev[0]["subject"], data["product"]["id"]);
    assert_eq!(data["state"], "active");
    assert_eq!(data["effective"]["date"], "2026-12-01");
    assert_eq!(data["reason"]["code"], "ersatzversorgung");
    assert!(data.get("client_reference").is_none());
    assert_eq!(
        data["extensions"]["de.mako"]["kunde_name"],
        "Erika Mustermann"
    );
    assert_eq!(data["extensions"]["de.mako"]["quelle"], "55013");
    assert_eq!(
        owed(&pool, TENANT, "LIEFERBEGINN").await,
        0,
        "the NB assigned it"
    );
    super::capture_sales_events(&pool).await;
}

// ── Kündigung beim Vorversorger ───────────────────────────────────────────────

/// A contract asking for the Kündigung; its process id set as processd would.
async fn mit_kuendigung(pool: &PgPool, erp: &str) -> (Uuid, Uuid) {
    let kunde = make_kunde(pool, TENANT).await;
    let mut input = vertrag_input(erp);
    input.komponenten[0].vorversorger = Some(vertragd::kuendigung_vorversorger::Vorversorger {
        mp_id: VORVERSORGER.to_owned(),
        kundennummer: None,
        vollmacht: Some(vertragd::kuendigung_vorversorger::Vollmacht {
            erteilt_am: date!(2026 - 09 - 01),
            referenz: "sha256:ab".to_owned(),
        }),
    });
    input.komponenten[0].kuendigung_beim_vorversorger = Some(
        vertragd::kuendigung_vorversorger::KuendigungBeimVorversorger {
            zum: date!(2026 - 10 - 31),
        },
    );
    let v = pg::insert_versorgungsvertrag(pool, kunde, TENANT, TENANT, &input)
        .await
        .expect("create");
    let komp = v.komponenten[0].id;
    sqlx::query("UPDATE vertragskomponenten SET kuendigung_process_id = $2 WHERE id = $1")
        .bind(komp)
        .bind(format!("K-{erp}"))
        .execute(pool)
        .await
        .unwrap();
    (v.id, komp)
}

fn antwort(id: &str, process: &str, accepted: bool, code: &str) -> serde_json::Value {
    ce(
        id,
        mako_events::mako::PROCESS_COMPLETED,
        process,
        serde_json::json!({
            "pid": if accepted { 55017 } else { 55018 }, "malo_id": MALO,
            "accepted": accepted, "outcome": if accepted { "accepted" } else { "rejected" },
            "antwortcode": code, "codeliste": "E_0614",
        }),
    )
}

/// The Kündigung runs first and the Anmeldung waits for its answer; a
/// Vertragsbindung refusal under `halten` keeps it until a person releases it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_vertragsbindung_refusal_holds_the_anmeldung_until_released() {
    let (pool, _pg) = test_pool().await;
    let (v, komp) = mit_kuendigung(&pool, "BIND").await;
    assert_eq!(owed(&pool, TENANT, "KUENDIGUNG_VORVERSORGER").await, 1);
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 0);

    let refusal = antwort("ce-k-1", "K-BIND", false, "A06");
    for invalid in [antwort("ce-k-1", "K-BIND", true, "A06"), {
        let mut gas = refusal.clone();
        gas["data"]["pid"] = serde_json::json!(44018);
        gas
    }] {
        let (status, body) = post(&pool, "halten", "/api/v1/events", &invalid).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["code"], "market_answer_invalid");
        assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 0);
    }
    assert_eq!(
        post(&pool, "halten", "/api/v1/events", &refusal).await.0,
        StatusCode::OK
    );
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 0, "held");
    let ev = events_of(
        &pool,
        mako_events::vertrag::KUENDIGUNG_VORVERSORGER_ABGELEHNT,
    )
    .await;
    assert_eq!(ev[0]["data"]["klasse"], "vertragsbindung");
    assert_eq!(ev[0]["data"]["reaktion"], "gehalten");

    let path =
        format!("/api/v1/vertraege/{v}/komponenten/{komp}/kuendigung-vorversorger/freigeben");
    let (status, body) = post(&pool, "halten", &path, &serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 1, "released");
    let (status, body) = post(&pool, "halten", &path, &serde_json::json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "kuendigung_nicht_gehalten");
}

/// A confirmed Stornierung of the Kündigung (55023) is not the old supplier's
/// answer to it: no Kündigung is in force, the Anmeldung stays held, and a
/// person releases it. Refusing the event would have makod redeliver it for
/// good.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_storniert_kuendigung_holds_the_anmeldung_for_a_person() {
    let (pool, _pg) = test_pool().await;
    let (v, komp) = mit_kuendigung(&pool, "STORNO").await;
    let storno = |id: &str, pid: u32| {
        ce(
            id,
            mako_events::mako::PROCESS_COMPLETED,
            "K-STORNO",
            serde_json::json!({
                "pid": pid, "malo_id": MALO, "accepted": true, "outcome": "cancelled",
                "antwortcode": "E15", "codeliste": "S_0086",
            }),
        )
    };
    let (status, body) = post(
        &pool,
        "anmelden",
        "/api/v1/events",
        &storno("ce-s-0", 44_023),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "market_answer_invalid");

    let (status, body) = post(
        &pool,
        "anmelden",
        "/api/v1/events",
        &storno("ce-s-1", 55_023),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 0, "held");
    let kuendigung: String =
        sqlx::query_scalar("SELECT kuendigung_status FROM vertragskomponenten WHERE id = $1")
            .bind(komp)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(kuendigung, "STORNIERT");
    let ev = events_of(
        &pool,
        mako_events::vertrag::KUENDIGUNG_VORVERSORGER_STORNIERT,
    )
    .await;
    assert_eq!(ev[0]["data"]["reaktion"], "gehalten");
    assert_eq!(ev[0]["data"]["antwortcode"], "E15");

    let path =
        format!("/api/v1/vertraege/{v}/komponenten/{komp}/kuendigung-vorversorger/freigeben");
    let (status, body) = post(&pool, "anmelden", &path, &serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 1, "released");

    // A component the contract's own Stornierung already ended holds nothing
    // to release: sent, its Anmeldung would register a cancelled contract.
    let (v, komp) = mit_kuendigung(&pool, "STORNO2").await;
    sqlx::query(
        "UPDATE vertragskomponenten SET status = 'STORNIERT', kuendigung_status = 'STORNIERT'
          WHERE id = $1",
    )
    .bind(komp)
    .execute(&pool)
    .await
    .unwrap();
    let path =
        format!("/api/v1/vertraege/{v}/komponenten/{komp}/kuendigung-vorversorger/freigeben");
    let (status, body) = post(&pool, "anmelden", &path, &serde_json::json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "kuendigung_nicht_gehalten");
}

/// Mark the queued Kündigung delivered, as the worker does once `processd`
/// took it.
async fn kuendigung_versandt(pool: &PgPool) {
    sqlx::query(
        "UPDATE event_outbox SET delivered_at = now()
          WHERE kind = 'command' AND ce_type = 'KUENDIGUNG_VORVERSORGER'",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// What the Stornierung left of a component's Kündigung: its status, the
/// held Anmeldung, and the Kündigung's mark.
async fn kuendigung_stand(pool: &PgPool, komp: Uuid) -> (String, String, bool, Option<String>) {
    sqlx::query_as(
        "SELECT status, kuendigung_status, kuendigung_wartende_anmeldung IS NOT NULL,
                storno_kuendigung
           FROM vertragskomponenten WHERE id = $1",
    )
    .bind(komp)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn commands(pool: &PgPool, kind: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox
          WHERE kind = 'command' AND ce_type = $1 AND dead_lettered_at IS NULL",
    )
    .bind(kind)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// An entry of `marktprozesse_offen`.
fn offener(vorgang: &str, process: &str, stand: &str) -> serde_json::Value {
    serde_json::json!({ "vorgang": vorgang, "process_id": process, "stand": stand })
}

/// Both marks of a component: its Anmeldung's and its Kündigung's.
async fn marken(pool: &PgPool, komp: Uuid) -> (Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT storno_anmeldung, storno_kuendigung FROM vertragskomponenten WHERE id = $1",
    )
    .bind(komp)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Every `stornierung.marktprozess` announcement of a contract, in order:
/// `(vorgang, stand, antwortcode)`.
async fn marktprozesse(pool: &PgPool, vertrag: Uuid) -> Vec<(String, String, String)> {
    events_of(pool, mako_events::vertrag::STORNIERUNG_MARKTPROZESS)
        .await
        .iter()
        .filter(|e| e["correlationid"] == vertrag.to_string())
        .map(|e| {
            let text = |key: &str| e["data"][key].as_str().unwrap_or_default().to_owned();
            (text("vorgang"), text("stand"), text("antwortcode"))
        })
        .collect()
}

fn drei(vorgang: &str, stand: &str, code: &str) -> (String, String, String) {
    (vorgang.to_owned(), stand.to_owned(), code.to_owned())
}

/// The queued Anmeldung of `komp` reaches `processd`, which names `process`.
async fn anmeldung_versandt(pool: &PgPool, komp: Uuid, process: &str) {
    sqlx::query(
        "UPDATE event_outbox SET delivered_at = now()
          WHERE kind = 'command' AND ce_type = 'LIEFERBEGINN' AND delivered_at IS NULL",
    )
    .execute(pool)
    .await
    .unwrap();
    let delivered = mako_service::outbox::Delivered {
        ce_type: "LIEFERBEGINN".to_owned(),
        subject: Some(format!("{TENANT}/LIEFERBEGINN:{komp}")),
        reply: Some(serde_json::json!({ "process_id": process })),
    };
    let mut conn = pool.acquire().await.unwrap();
    vertragd::outbound::follow_up(&mut conn, &delivered)
        .await
        .unwrap();
}

/// The confirmed Stornierung (55023 / 44023) of `process`.
fn storniert(id: &str, process: &str, pid: u32) -> serde_json::Value {
    ce(
        id,
        mako_events::mako::PROCESS_COMPLETED,
        process,
        serde_json::json!({
            "pid": pid, "malo_id": MALO, "accepted": true, "outcome": "cancelled",
            "antwortcode": "E15", "codeliste": "S_0086",
        }),
    )
}

async fn ok(pool: &PgPool, path: &str, body: &serde_json::Value) -> serde_json::Value {
    let (status, answer) = post(pool, "anmelden", path, body).await;
    assert_eq!(status, StatusCode::OK, "{path}: {answer}");
    answer
}

/// A Kündigung the old supplier confirmed stays in force when the contract
/// is storniert, so the Stornierung must name it although no Anmeldung ever
/// left: the Gas „Zustimmung mit Terminänderung" holds the Anmeldung, and
/// with it dropped the customer's old supply contract ends with no new one.
/// The record starts `bestaetigt`, with the answer it rests on, and only the
/// confirmed Stornierung of the Kündigung closes it, once.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_stornierung_names_a_confirmed_kuendigung_whose_anmeldung_is_held() {
    let (pool, _pg) = test_pool().await;
    let (v, komp) = mit_kuendigung(&pool, "SK-Z01").await;
    sqlx::query("UPDATE vertragskomponenten SET sparte = 'GAS' WHERE id = $1")
        .bind(komp)
        .execute(&pool)
        .await
        .unwrap();
    kuendigung_versandt(&pool).await;
    let zustimmung = |id: &str| {
        ce(
            id,
            mako_events::mako::PROCESS_COMPLETED,
            "K-SK-Z01",
            serde_json::json!({
                "pid": 44017, "malo_id": MALO, "accepted": true, "outcome": "accepted",
                "antwortcode": "Z01", "codeliste": "E_3001",
            }),
        )
    };
    ok(&pool, "/api/v1/events", &zustimmung("ce-z01-1")).await;
    assert_eq!(
        kuendigung_stand(&pool, komp).await,
        ("ANGELEGT".to_owned(), "BESTAETIGT".to_owned(), true, None),
        "confirmed for another date: the Anmeldung is held"
    );
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 0);

    let body = ok(
        &pool,
        &format!("/api/v1/vertraege/{v}/stornieren"),
        &serde_json::json!({}),
    )
    .await;
    assert_eq!(
        body["marktprozesse_offen"],
        serde_json::json!([offener("kuendigung_vorversorger", "K-SK-Z01", "bestaetigt")])
    );
    assert!(body["hinweis"].is_string());
    assert_eq!(
        kuendigung_stand(&pool, komp).await,
        (
            "STORNIERT".to_owned(),
            "BESTAETIGT".to_owned(),
            false,
            Some("BESTAETIGT".to_owned())
        )
    );
    assert_eq!(
        marken(&pool, komp).await,
        (None, Some("BESTAETIGT".to_owned()))
    );
    let announced = vec![drei("kuendigung_vorversorger", "bestaetigt", "Z01")];
    assert_eq!(marktprozesse(&pool, v).await, announced);

    // The confirmation again, under a new event id: nothing moves.
    ok(&pool, "/api/v1/events", &zustimmung("ce-z01-2")).await;
    assert_eq!(marktprozesse(&pool, v).await, announced);

    // A person storniert the Kündigung in processd; the old supplier confirms.
    for id in ["ce-z01-s1", "ce-z01-s2"] {
        ok(&pool, "/api/v1/events", &storniert(id, "K-SK-Z01", 44_023)).await;
    }
    assert_eq!(
        kuendigung_stand(&pool, komp).await,
        (
            "STORNIERT".to_owned(),
            "STORNIERT".to_owned(),
            false,
            Some("BEENDET".to_owned())
        )
    );
    assert_eq!(
        marktprozesse(&pool, v).await,
        vec![
            drei("kuendigung_vorversorger", "bestaetigt", "Z01"),
            drei("kuendigung_vorversorger", "beendet", "E15"),
        ]
    );
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 0);
}

/// Withdrawing the held Anmeldung ends the component as a Stornierung does,
/// and leaves the contract `STORNIERT`, which `/stornieren` then refuses. The
/// confirmed Kündigung must be named by the withdrawal itself: it ends the
/// customer's old contract with no new one, and nothing names it afterwards.
/// A refused Kündigung is in force nowhere and is not named.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_withdrawn_anmeldung_names_the_kuendigung_that_stands() {
    let (pool, _pg) = test_pool().await;
    for (erp, pid, accepted, code) in [
        ("ZZ-Z01", 44017, true, "Z01"),
        ("ZZ-Z34", 44018, false, "Z34"),
    ] {
        let process = format!("K-{erp}");
        let (v, komp) = mit_kuendigung(&pool, erp).await;
        sqlx::query("UPDATE vertragskomponenten SET sparte = 'GAS' WHERE id = $1")
            .bind(komp)
            .execute(&pool)
            .await
            .unwrap();
        kuendigung_versandt(&pool).await;
        ok(
            &pool,
            "/api/v1/events",
            &ce(
                &format!("ce-{erp}"),
                mako_events::mako::PROCESS_COMPLETED,
                &process,
                serde_json::json!({
                    "pid": pid, "malo_id": MALO, "accepted": accepted,
                    "outcome": if accepted { "accepted" } else { "rejected" },
                    "antwortcode": code, "codeliste": "E_3001",
                }),
            ),
        )
        .await;
        let body = ok(
            &pool,
            &format!(
                "/api/v1/vertraege/{v}/komponenten/{komp}/kuendigung-vorversorger/zurueckziehen"
            ),
            &serde_json::json!({}),
        )
        .await;
        let (offen, marke, angekuendigt) = if accepted {
            (
                serde_json::json!([offener("kuendigung_vorversorger", &process, "bestaetigt")]),
                Some("BESTAETIGT".to_owned()),
                vec![drei("kuendigung_vorversorger", "bestaetigt", code)],
            )
        } else {
            (serde_json::json!([]), None, vec![])
        };
        assert_eq!(body["marktprozesse_offen"], offen, "{erp}");
        assert_eq!(marken(&pool, komp).await, (None, marke), "{erp}");
        assert_eq!(marktprozesse(&pool, v).await, angekuendigt, "{erp}");
        let gemeldet: Vec<bool> = events_of(&pool, mako_events::vertrag::LIEFERBEGINN_STORNIERT)
            .await
            .iter()
            .filter(|e| e.to_string().contains(&komp.to_string()))
            .map(|e| e["data"]["profile"] == "product-lifecycle@1")
            .collect();
        assert_eq!(
            gemeldet,
            [false, true],
            "{erp}: the component's end once, then its product's"
        );
        assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 0);
        if accepted {
            for id in ["ce-zz-s1", "ce-zz-s2"] {
                ok(&pool, "/api/v1/events", &storniert(id, &process, 44_023)).await;
            }
            assert_eq!(
                marktprozesse(&pool, v).await,
                vec![
                    drei("kuendigung_vorversorger", "bestaetigt", "Z01"),
                    drei("kuendigung_vorversorger", "beendet", "E15"),
                ]
            );
        }
    }
}

/// The confirmed Stornierung of the Anmeldung (55023) ends the component on
/// the market's word. A Kündigung the old supplier never answered is still
/// with it, and the contract is `STORNIERT` from here on, so this event is
/// the last moment that can name it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_confirmed_stornierung_of_the_anmeldung_names_the_open_kuendigung() {
    let (pool, _pg) = test_pool().await;
    let (v, komp) = mit_kuendigung(&pool, "MS-FRIST").await;
    kuendigung_versandt(&pool).await;
    sqlx::query(
        "UPDATE vertragskomponenten
            SET kuendigung_status = 'FRIST_ABGELAUFEN', kuendigung_wartende_anmeldung = NULL,
                status = 'ANGEMELDET', mako_process_id = 'A-MS-FRIST'
          WHERE id = $1",
    )
    .bind(komp)
    .execute(&pool)
    .await
    .unwrap();
    for id in ["ce-ms-1", "ce-ms-2"] {
        ok(
            &pool,
            "/api/v1/events",
            &storniert(id, "A-MS-FRIST", 55_023),
        )
        .await;
    }
    assert_eq!(marken(&pool, komp).await, (None, Some("OFFEN".to_owned())));
    let genannt = marktprozesse(&pool, v).await;
    assert_eq!(genannt.len(), 1, "{genannt:?}");
    assert_eq!(genannt[0].0, "kuendigung_vorversorger");
    assert_eq!(genannt[0].1, "offen");
}

/// The lapse of the old supplier's Antwortfrist releases the Anmeldung and
/// leaves the Kündigung unanswered, so a component can have two processes
/// with the market at once. A Stornierung must name each one that left —
/// one record cannot — and each later answer must move its own record only,
/// once: naming the Anmeldung alone hides a Kündigung that still ends the
/// customer's old contract.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_stornierung_after_the_lapsed_kuendigung_frist_names_both_processes() {
    let (pool, _pg) = test_pool().await;
    for fall in ["gesendet", "wartend"] {
        let erp = format!("SF-{fall}");
        let (kuendigung, anmeldung) = (format!("K-{erp}"), format!("A-{erp}"));
        let (v, komp) = mit_kuendigung(&pool, &erp).await;
        kuendigung_versandt(&pool).await;
        let lapse = ce(
            &format!("ce-sf-{fall}-frist"),
            mako_events::mako::ANTWORTFRIST_ABGELAUFEN,
            &kuendigung,
            serde_json::json!({ "pid": 55016 }),
        );
        ok(&pool, "/api/v1/events", &lapse).await;
        assert_eq!(
            owed(&pool, TENANT, "LIEFERBEGINN").await,
            1,
            "{fall}: released"
        );
        let k_offen = offener("kuendigung_vorversorger", &kuendigung, "offen");
        let mut erwartet = vec![drei("kuendigung_vorversorger", "offen", "")];
        let offen = if fall == "gesendet" {
            anmeldung_versandt(&pool, komp, &anmeldung).await;
            erwartet.insert(0, drei("anmeldung", "offen", ""));
            vec![offener("anmeldung", &anmeldung, "offen"), k_offen]
        } else {
            vec![k_offen]
        };
        let a_marke = (fall == "gesendet").then(|| "OFFEN".to_owned());

        let body = ok(
            &pool,
            &format!("/api/v1/vertraege/{v}/stornieren"),
            &serde_json::json!({}),
        )
        .await;
        assert_eq!(
            body["marktprozesse_offen"],
            serde_json::json!(offen),
            "{fall}"
        );
        assert_eq!(
            marken(&pool, komp).await,
            (a_marke.clone(), Some("OFFEN".to_owned())),
            "{fall}"
        );
        assert_eq!(
            owed(&pool, TENANT, "LIEFERBEGINN").await,
            0,
            "{fall}: an Anmeldung still queued is parked"
        );
        assert_eq!(marktprozesse(&pool, v).await, erwartet, "{fall}");

        // The old supplier confirms late: the Kündigung's record moves, the
        // Anmeldung's does not.
        for n in 1..=2 {
            let id = format!("ce-sf-{fall}-k{n}");
            ok(
                &pool,
                "/api/v1/events",
                &antwort(&id, &kuendigung, true, "A03"),
            )
            .await;
        }
        assert_eq!(
            marken(&pool, komp).await,
            (a_marke, Some("BESTAETIGT".to_owned())),
            "{fall}"
        );
        erwartet.push(drei("kuendigung_vorversorger", "bestaetigt", "A03"));
        assert_eq!(marktprozesse(&pool, v).await, erwartet, "{fall}");
        if fall == "wartend" {
            continue;
        }

        // The Netzbetreiber confirms the Anmeldung: its record moves alone.
        for n in 1..=2 {
            let bestaetigung = ce(
                &format!("ce-sf-a{n}"),
                mako_events::mako::PROCESS_COMPLETED,
                &anmeldung,
                serde_json::json!({
                    "pid": 55002, "malo_id": MALO, "accepted": true, "outcome": "accepted",
                    "antwortcode": "E15", "codeliste": "S_0086",
                }),
            );
            ok(&pool, "/api/v1/events", &bestaetigung).await;
        }
        assert_eq!(
            marken(&pool, komp).await,
            (Some("BESTAETIGT".to_owned()), Some("BESTAETIGT".to_owned()))
        );
        erwartet.push(drei("anmeldung", "bestaetigt", "E15"));
        // Each process is storniert on its own.
        ok(
            &pool,
            "/api/v1/events",
            &storniert("ce-sf-ks", &kuendigung, 55_023),
        )
        .await;
        assert_eq!(
            marken(&pool, komp).await,
            (Some("BESTAETIGT".to_owned()), Some("BEENDET".to_owned()))
        );
        erwartet.push(drei("kuendigung_vorversorger", "beendet", "E15"));
        assert_eq!(marktprozesse(&pool, v).await, erwartet);
        assert_eq!(kuendigung_stand(&pool, komp).await.0, "STORNIERT");
    }
}

/// A confirmed Kündigung releases the Anmeldung, so the contract's
/// Stornierung finds the confirmation in force beside an Anmeldung that is
/// queued or sent. The confirmation is named either way — parked or not, the
/// Anmeldung does not undo it — and the sent Anmeldung beside it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_stornierung_names_the_confirmed_kuendigung_beside_its_anmeldung() {
    let (pool, _pg) = test_pool().await;
    for fall in ["gesendet", "wartend"] {
        let erp = format!("SB-{fall}");
        let (kuendigung, anmeldung) = (format!("K-{erp}"), format!("A-{erp}"));
        let (v, komp) = mit_kuendigung(&pool, &erp).await;
        kuendigung_versandt(&pool).await;
        let id = format!("ce-sb-{fall}");
        ok(
            &pool,
            "/api/v1/events",
            &antwort(&id, &kuendigung, true, "A03"),
        )
        .await;
        assert_eq!(
            owed(&pool, TENANT, "LIEFERBEGINN").await,
            1,
            "{fall}: released"
        );
        let k = offener("kuendigung_vorversorger", &kuendigung, "bestaetigt");
        let (offen, a_marke) = if fall == "gesendet" {
            anmeldung_versandt(&pool, komp, &anmeldung).await;
            (
                vec![offener("anmeldung", &anmeldung, "offen"), k],
                Some("OFFEN".to_owned()),
            )
        } else {
            (vec![k], None)
        };

        let body = ok(
            &pool,
            &format!("/api/v1/vertraege/{v}/stornieren"),
            &serde_json::json!({}),
        )
        .await;
        assert_eq!(
            body["marktprozesse_offen"],
            serde_json::json!(offen),
            "{fall}"
        );
        assert_eq!(
            marken(&pool, komp).await,
            (a_marke, Some("BESTAETIGT".to_owned())),
            "{fall}"
        );
        assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 0, "{fall}");
        let mut erwartet = vec![drei("kuendigung_vorversorger", "bestaetigt", "A03")];
        if fall == "gesendet" {
            erwartet.insert(0, drei("anmeldung", "offen", ""));
        }
        assert_eq!(marktprozesse(&pool, v).await, erwartet, "{fall}");
    }
}

/// A Kündigung the old supplier refused, or whose Stornierung it confirmed,
/// is in force nowhere: the Stornierung of the contract names only an
/// Anmeldung that left, and nothing where it parks or drops the Anmeldung. A
/// person's release keeps what it followed — a held confirmation released is
/// still a confirmation in force.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_stornierung_names_no_kuendigung_that_is_not_in_force() {
    let (pool, _pg) = test_pool().await;
    let stornieren = |v: Uuid| {
        let pool = pool.clone();
        async move {
            ok(
                &pool,
                &format!("/api/v1/vertraege/{v}/stornieren"),
                &serde_json::json!({}),
            )
            .await["marktprozesse_offen"]
                .clone()
        }
    };
    let leer = serde_json::json!([]);

    // Refused „kein Vertrag mehr": the Anmeldung is released, then queued …
    let (v, komp) = mit_kuendigung(&pool, "SN-A04").await;
    kuendigung_versandt(&pool).await;
    ok(
        &pool,
        "/api/v1/events",
        &antwort("ce-sn-1", "K-SN-A04", false, "A04"),
    )
    .await;
    assert_eq!(stornieren(v).await, leer);
    assert_eq!(marken(&pool, komp).await, (None, None));
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 0);

    // … or sent.
    let (v, komp) = mit_kuendigung(&pool, "SN-A04S").await;
    kuendigung_versandt(&pool).await;
    ok(
        &pool,
        "/api/v1/events",
        &antwort("ce-sn-2", "K-SN-A04S", false, "A04"),
    )
    .await;
    anmeldung_versandt(&pool, komp, "A-SN-A04S").await;
    assert_eq!(
        stornieren(v).await,
        serde_json::json!([offener("anmeldung", "A-SN-A04S", "offen")])
    );
    assert_eq!(marken(&pool, komp).await, (Some("OFFEN".to_owned()), None));

    // Refused and held, and released by a person: still refused.
    let (v, komp) = mit_kuendigung(&pool, "SN-A08").await;
    kuendigung_versandt(&pool).await;
    ok(
        &pool,
        "/api/v1/events",
        &antwort("ce-sn-3", "K-SN-A08", false, "A08"),
    )
    .await;
    let freigeben =
        format!("/api/v1/vertraege/{v}/komponenten/{komp}/kuendigung-vorversorger/freigeben");
    ok(&pool, &freigeben, &serde_json::json!({})).await;
    assert_eq!(stornieren(v).await, leer);
    assert_eq!(marken(&pool, komp).await, (None, None));

    // Stornierung of the Kündigung confirmed, the Anmeldung held.
    let (v, komp) = mit_kuendigung(&pool, "SN-STO").await;
    kuendigung_versandt(&pool).await;
    ok(
        &pool,
        "/api/v1/events",
        &storniert("ce-sn-4", "K-SN-STO", 55_023),
    )
    .await;
    assert_eq!(stornieren(v).await, leer);
    assert_eq!(
        kuendigung_stand(&pool, komp).await,
        ("STORNIERT".to_owned(), "STORNIERT".to_owned(), false, None)
    );

    // A held confirmation, released by a person: the confirmation stands.
    let (v, komp) = mit_kuendigung(&pool, "SN-Z01").await;
    sqlx::query("UPDATE vertragskomponenten SET sparte = 'GAS' WHERE id = $1")
        .bind(komp)
        .execute(&pool)
        .await
        .unwrap();
    kuendigung_versandt(&pool).await;
    let z01 = ce(
        "ce-sn-5",
        mako_events::mako::PROCESS_COMPLETED,
        "K-SN-Z01",
        serde_json::json!({
            "pid": 44017, "malo_id": MALO, "accepted": true, "outcome": "accepted",
            "antwortcode": "Z01", "codeliste": "E_3001",
        }),
    );
    ok(&pool, "/api/v1/events", &z01).await;
    let freigeben =
        format!("/api/v1/vertraege/{v}/komponenten/{komp}/kuendigung-vorversorger/freigeben");
    ok(&pool, &freigeben, &serde_json::json!({})).await;
    assert_eq!(
        stornieren(v).await,
        serde_json::json!([offener("kuendigung_vorversorger", "K-SN-Z01", "bestaetigt")])
    );
    assert_eq!(
        marken(&pool, komp).await,
        (None, Some("BESTAETIGT".to_owned()))
    );
    assert_eq!(
        kuendigung_stand(&pool, komp).await.1,
        "FREIGEGEBEN",
        "the release stays on record"
    );
}

/// The lapse of the Antwortfrist is no answer: the Kündigung is still with
/// the old supplier, and what it answers afterwards must reach the record a
/// later Stornierung reads. Dropped, a late confirmation leaves the Kündigung
/// `FRIST_ABGELAUFEN` for good and a Stornierung waits on an answer that
/// already came. The Anmeldung left with the lapse, so the answer sends none.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_answer_after_the_lapsed_frist_is_recorded_once() {
    let (pool, _pg) = test_pool().await;
    let (v, komp) = mit_kuendigung(&pool, "SL").await;
    kuendigung_versandt(&pool).await;
    let lapse = ce(
        "ce-sl-frist",
        mako_events::mako::ANTWORTFRIST_ABGELAUFEN,
        "K-SL",
        serde_json::json!({ "pid": 55016 }),
    );
    ok(&pool, "/api/v1/events", &lapse).await;
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 1);

    for id in ["ce-sl-1", "ce-sl-2"] {
        ok(&pool, "/api/v1/events", &antwort(id, "K-SL", true, "A03")).await;
    }
    assert_eq!(
        kuendigung_stand(&pool, komp).await,
        ("ANGELEGT".to_owned(), "BESTAETIGT".to_owned(), false, None)
    );
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 1, "sent once");
    let bestaetigt: Vec<serde_json::Value> = events_of(
        &pool,
        mako_events::vertrag::KUENDIGUNG_VORVERSORGER_BESTAETIGT,
    )
    .await;
    assert_eq!(bestaetigt.len(), 1, "{bestaetigt:?}");
    assert_eq!(bestaetigt[0]["data"]["reaktion"], "angemeldet");

    // The confirmed Kündigung is storniert: the confirmation stands no more.
    for id in ["ce-sl-s1", "ce-sl-s2"] {
        ok(&pool, "/api/v1/events", &storniert(id, "K-SL", 55_023)).await;
    }
    let (status, zum): (String, Option<time::Date>) = sqlx::query_as(
        "SELECT kuendigung_status, kuendigung_bestaetigt_zum FROM vertragskomponenten
          WHERE id = $1",
    )
    .bind(komp)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((status.as_str(), zum), ("STORNIERT", None));
    let storno = events_of(
        &pool,
        mako_events::vertrag::KUENDIGUNG_VORVERSORGER_STORNIERT,
    )
    .await;
    assert_eq!(storno.len(), 1, "{storno:?}");
    assert_eq!(storno[0]["data"]["reaktion"], "angemeldet");

    let body = ok(
        &pool,
        &format!("/api/v1/vertraege/{v}/stornieren"),
        &serde_json::json!({}),
    )
    .await;
    assert_eq!(body["marktprozesse_offen"], serde_json::json!([]));
    assert_eq!(marken(&pool, komp).await, (None, None));
}

/// A contract storniert while its Kündigung beim Vorversorger is unanswered
/// must leave nothing releasable: neither the old supplier's confirmation nor
/// the lapse of its Antwortfrist may send the held Anmeldung, which would
/// register a Marktlokation for a contract that no longer exists. The
/// Kündigung that already left stays on record as an open market process —
/// the Stornierung withdraws none — and its answer moves that record.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_stornierung_during_a_pending_kuendigung_releases_nothing() {
    let (pool, _pg) = test_pool().await;
    for fall in ["antwort", "frist"] {
        let erp = format!("SK-{fall}");
        let process = format!("K-{erp}");
        let (v, komp) = mit_kuendigung(&pool, &erp).await;
        kuendigung_versandt(&pool).await;

        let path = format!("/api/v1/vertraege/{v}/stornieren");
        let (status, body) = post(&pool, "anmelden", &path, &serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["marktprozesse_offen"],
            serde_json::json!([offener("kuendigung_vorversorger", &process, "offen")])
        );
        assert_eq!(
            kuendigung_stand(&pool, komp).await,
            (
                "STORNIERT".to_owned(),
                "AUSSTEHEND".to_owned(),
                false,
                Some("OFFEN".to_owned())
            )
        );

        let bestaetigung = |id: &str| antwort(id, &process, true, "A03");
        if fall == "frist" {
            let lapse = ce(
                "ce-sk-frist",
                mako_events::mako::ANTWORTFRIST_ABGELAUFEN,
                &process,
                serde_json::json!({ "pid": 55016 }),
            );
            let (status, body) = post(&pool, "anmelden", "/api/v1/events", &lapse).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(commands(&pool, "LIEFERBEGINN").await, 0, "{fall}");
            assert_eq!(
                kuendigung_stand(&pool, komp).await,
                (
                    "STORNIERT".to_owned(),
                    "FRIST_ABGELAUFEN".to_owned(),
                    false,
                    Some("OFFEN".to_owned())
                ),
                "the lapse is recorded and the Kündigung stays open"
            );
        }
        // The confirmation, and its redelivery under a new event id.
        for id in [format!("ce-sk-{fall}-1"), format!("ce-sk-{fall}-2")] {
            let (status, body) =
                post(&pool, "anmelden", "/api/v1/events", &bestaetigung(&id)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        assert_eq!(commands(&pool, "LIEFERBEGINN").await, 0, "{fall}");
        assert_eq!(
            kuendigung_stand(&pool, komp).await,
            (
                "STORNIERT".to_owned(),
                "BESTAETIGT".to_owned(),
                false,
                Some("BESTAETIGT".to_owned())
            )
        );
        assert_eq!(
            marktprozesse(&pool, v).await,
            vec![
                drei("kuendigung_vorversorger", "offen", ""),
                drei("kuendigung_vorversorger", "bestaetigt", "A03"),
            ],
            "{fall}"
        );
        let answers: Vec<serde_json::Value> = events_of(
            &pool,
            mako_events::vertrag::KUENDIGUNG_VORVERSORGER_BESTAETIGT,
        )
        .await
        .into_iter()
        .filter(|e| e["correlationid"] == v.to_string())
        .collect();
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0]["data"]["reaktion"], "entfallen");
    }
}

/// A Kündigung still in the queue when its contract is storniert must not
/// leave it: sent, it terminates the customer's old supply contract for a
/// new one that no longer exists.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_queued_kuendigung_is_parked_with_the_contract_stornierung() {
    let (pool, _pg) = test_pool().await;
    let (v, komp) = mit_kuendigung(&pool, "SK-QUEUE").await;
    sqlx::query("UPDATE vertragskomponenten SET kuendigung_process_id = NULL WHERE id = $1")
        .bind(komp)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(owed(&pool, TENANT, "KUENDIGUNG_VORVERSORGER").await, 1);

    let path = format!("/api/v1/vertraege/{v}/stornieren");
    let (status, body) = post(&pool, "anmelden", &path, &serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["marktprozesse_offen"], serde_json::json!([]));
    assert_eq!(
        owed(&pool, TENANT, "KUENDIGUNG_VORVERSORGER").await,
        0,
        "the worker sends nothing"
    );
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 0);
    assert_eq!(
        kuendigung_stand(&pool, komp).await,
        ("STORNIERT".to_owned(), "AUSSTEHEND".to_owned(), false, None)
    );
    assert!(
        events_of(&pool, mako_events::vertrag::STORNIERUNG_MARKTPROZESS)
            .await
            .is_empty()
    );
}

/// A Kündigung delivered while the contract was being storniert reaches
/// `processd` after the component ended. Its process must still be named and
/// announced: dropped, the old supplier terminates the customer's contract
/// and nobody knows a process is open.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_kuendigung_delivered_during_the_stornierung_names_its_process() {
    let (pool, _pg) = test_pool().await;
    let (v, komp) = mit_kuendigung(&pool, "SK-RACE").await;
    sqlx::query("UPDATE vertragskomponenten SET kuendigung_process_id = NULL WHERE id = $1")
        .bind(komp)
        .execute(&pool)
        .await
        .unwrap();
    kuendigung_versandt(&pool).await;
    let mut tx = pool.begin().await.unwrap();
    pg::storniere_vertrag_tx(&mut tx, v, TENANT, "svc-test")
        .await
        .expect("storniere");
    tx.commit().await.unwrap();
    assert_eq!(kuendigung_stand(&pool, komp).await.3, None);

    let delivered = mako_service::outbox::Delivered {
        ce_type: "KUENDIGUNG_VORVERSORGER".to_owned(),
        subject: Some(format!("{TENANT}/KUENDIGUNG_VORVERSORGER:{komp}")),
        reply: Some(serde_json::json!({ "process_id": "K-RACE" })),
    };
    let mut conn = pool.acquire().await.unwrap();
    for _ in 0..2 {
        vertragd::outbound::follow_up(&mut conn, &delivered)
            .await
            .unwrap();
    }
    assert_eq!(
        kuendigung_stand(&pool, komp).await.3.as_deref(),
        Some("OFFEN")
    );
    let events = events_of(&pool, mako_events::vertrag::STORNIERUNG_MARKTPROZESS).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["data"]["process_id"], "K-RACE");
    assert_eq!(events[0]["data"]["vorgang"], "kuendigung_vorversorger");
    assert_eq!(events[0]["data"]["stand"], "offen");
}

/// „Kein Vertrag mehr" leaves nothing to terminate, and `anmelden` sends the
/// Anmeldung even on a Vertragsbindung refusal.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_class_and_the_policy_decide_the_reaction() {
    let (pool, _pg) = test_pool().await;
    mit_kuendigung(&pool, "KEIN").await;
    let kein = antwort("ce-k-2", "K-KEIN", false, "A04");
    assert_eq!(
        post(&pool, "halten", "/api/v1/events", &kein).await.0,
        StatusCode::OK
    );
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 1);

    mit_kuendigung(&pool, "ANM").await;
    let bindung = antwort("ce-k-3", "K-ANM", false, "A06");
    assert_eq!(
        post(&pool, "anmelden", "/api/v1/events", &bindung).await.0,
        StatusCode::OK
    );
    assert_eq!(owed(&pool, TENANT, "LIEFERBEGINN").await, 2);

    mit_kuendigung(&pool, "VOLL").await;
    let vollmacht = antwort("ce-k-4", "K-VOLL", false, "A08");
    assert_eq!(
        post(&pool, "anmelden", "/api/v1/events", &vollmacht)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        owed(&pool, TENANT, "LIEFERBEGINN").await,
        2,
        "a Vollmacht refusal holds"
    );
}

/// A new supplier's 55016 is announced for the running contract with its
/// date, weeks before the 55037 — and changes nothing on the contract.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_new_suppliers_kuendigung_is_announced_and_changes_nothing() {
    let (pool, _pg) = test_pool().await;
    let v = laufender_vertrag(&pool, "C-WIN").await;
    let kuendigung = ce(
        "ce-n-1",
        mako_events::mako::PROCESS_INITIATED,
        "33333333-3333-4333-8333-333333333333",
        serde_json::json!({
            "pid": 55016, "malo_id": MALO, "sender": "9900357000011",
            "receiver": TENANT, "process_date": "20270131",
        }),
    );
    assert_eq!(
        post(&pool, "halten", "/api/v1/events", &kuendigung).await.0,
        StatusCode::OK
    );
    let ev = events_of(
        &pool,
        mako_events::vertrag::KUENDIGUNG_NEULIEFERANT_EINGEGANGEN,
    )
    .await;
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["data"]["neulieferant"], "9900357000011");
    assert_eq!(ev[0]["data"]["kuendigung_zum"], "2027-01-31");
    assert_eq!(ev[0]["data"]["erp_contract_id"], "C-WIN");
    assert_eq!(
        lieferende(&pool, v).await,
        None,
        "the 55037 ends supply, not this"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn contract_ownership_refusals_do_not_disclose_the_original_customer() {
    let (pool, _db) = test_pool().await;
    let owner = make_kunde(&pool, TENANT).await;
    let second = make_kunde(&pool, TENANT).await;
    let framework = serde_json::json!({"gueltig_von":"2026-01-01","erp_rahmenvertrag_id":"parent"});
    for (resource, input) in [
        ("rahmenvertraege", framework),
        ("vertraege", vertrag_body("site")),
    ] {
        let path = |id| format!("/api/v1/kunden/{id}/{resource}");
        let (created, original) = post(&pool, "halten", &path(owner), &input).await;
        assert_eq!(created, StatusCode::CREATED, "{original}");
        let (status, error) = post(&pool, "halten", &path(second), &input).await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["code"], "contract_owner_conflict");
        assert!(!error.to_string().contains(&owner.to_string()));
        if resource == "rahmenvertraege" {
            let mut site = vertrag_body("foreign-site");
            site["rahmenvertrag_id"] = original["rahmenvertrag_id"].clone();
            let (status, error) = post(
                &pool,
                "halten",
                &format!("/api/v1/kunden/{second}/vertraege"),
                &site,
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
            assert_eq!(error["code"], "invalid_contract_reference");
            assert!(!error.to_string().contains(&owner.to_string()));
        }
    }
}
