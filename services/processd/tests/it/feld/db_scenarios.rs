//! DB-backed scenarios of the Feldauftrag: what commits together, what a
//! repeated or late message does, and who sees what.
//!
//! Run with `just test-processd-db`, or:
//! `cargo test -p processd --test it -- feld:: --include-ignored`

use std::sync::{Arc, Mutex};

use processd::feld::ergebnis::{self, Ergebnis};
use processd::feld::model::{
    Art, Einsatzort, Feldschritt, Feldzeitraum, Meldung, Rolle, Sparte, Status, Termin,
};
use processd::feld::pg::{self, Abgelehnt, Auswahl, Neu};
use processd::feld::{ingest, model::Feldauftrag};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::macros::{date, datetime};
use uuid::Uuid;

const TENANT: &str = "9900555000005";
const MELO: &str = "DE00056266802AO6G56M11SN51G21M24S";
const MSB: &[Rolle] = &[Rolle::Msb];

type PgContainer = testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>;

async fn setup() -> (PgPool, PgContainer) {
    let (pool, container) = crate::pg_pool(4).await;
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    (pool, container)
}

/// makod's notice on a 17011 of the NB.
fn notice(process: Uuid, ce_type: &str, extra: Value) -> Value {
    let mut data = json!({
        "pid": 17011, "sparte": "STROM", "own_role": "MSB",
        "own_mp_id": "9900555000005", "partner_mp_id": "9900357000004",
        "answer_context": "owed", "document_number": "TECH-4711", "melo_id": MELO, "produkte": ["9991000002305"],
        "fruehestens_am": "2026-12-07", "spaetestens_am": "2026-12-11",
        "market_reference": {
            "document": format!("TECH-{process}"), "direction": "inbound",
            "pruefidentifikator": "17011",
            "sender": { "id": "9900357000004", "role": "NB" },
            "receiver": { "id": "9900555000005", "role": "MSB" },
        },
    });
    data.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    json!({ "type": ce_type, "subject": process.to_string(), "data": data })
}

fn confirmed(process: Uuid) -> Value {
    notice(process, mako_events::mako::PROCESS_ANSWERED, json!({}))
}

async fn alle(pool: &PgPool, rollen: &[Rolle]) -> Vec<Feldauftrag> {
    pg::liste(pool, TENANT, rollen, &Auswahl::default(), 100)
        .await
        .unwrap()
        .0
}

/// The order of a confirmed 17011.
async fn market_order(pool: &PgPool) -> Feldauftrag {
    let process = Uuid::new_v4();
    assert!(
        ingest::ingest(pool, TENANT, &confirmed(process))
            .await
            .unwrap()
    );
    alle(pool, MSB)
        .await
        .into_iter()
        .find(|a| a.process_id == Some(process))
        .expect("the confirmed 17011 is an order")
}

fn neu(external_ref: Option<&str>) -> Neu {
    Neu {
        art: Art::Technikaenderung,
        rolle: Rolle::Msb,
        sparte: Sparte::Strom,
        einsatzort: Einsatzort {
            melo_id: Some(MELO.to_owned()),
            ..Einsatzort::default()
        },
        zeitraum: Feldzeitraum::default(),
        beschreibung: None,
        external_ref: external_ref.map(ToOwned::to_owned),
        markt: None,
    }
}

async fn own_order(pool: &PgPool, external_ref: Option<&str>) -> Feldauftrag {
    pg::anlegen(pool, TENANT, &neu(external_ref))
        .await
        .unwrap()
        .unwrap()
}

fn erledigt(bericht: &str) -> Ergebnis {
    ergebnis::pruefen(
        Art::Technikaenderung,
        json!({
            "ausgang": "erledigt", "besuch_am": "2026-12-08", "bericht": bericht,
            "angaben": { "ausgefuehrt": "Wandler eingebaut" },
        }),
    )
    .expect("a valid result")
}

async fn stand(pool: &PgPool, id: Uuid) -> Feldauftrag {
    pg::einer(pool, TENANT, MSB, id).await.unwrap().unwrap()
}

async fn announced(pool: &PgPool, ce_type: &str, id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox
          WHERE ce_type = $1 AND envelope->'data'->>'id' = $2",
    )
    .bind(ce_type)
    .bind(id.to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn commands(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = 'command'")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// makod answering every command with `status`, and what it was sent.
async fn makod(status: u16) -> (String, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let rec = Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/api/v1/commands",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let rec = Arc::clone(&rec);
            async move {
                rec.lock().unwrap().push(body);
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    axum::Json(json!({
                        "process_id": Uuid::nil(), "idempotency_key": "k",
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, seen)
}

async fn deliver(pool: &PgPool, url: &str) {
    processd::makod_worker(pool.clone(), url, secrecy::SecretString::from("test"))
        .with_config(mako_service::outbox::OutboxConfig {
            backoff: vec![std::time::Duration::ZERO],
            lease: std::time::Duration::ZERO,
            ..Default::default()
        })
        .flush_once()
        .await
        .unwrap();
}

/// A redelivered notice is the same order.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_confirmed_17011_is_one_order() {
    let (pool, _pg) = setup().await;
    let auftrag = market_order(&pool).await;
    assert!(
        ingest::ingest(&pool, TENANT, &confirmed(auftrag.process_id.unwrap()))
            .await
            .unwrap()
    );
    assert_eq!(alle(&pool, MSB).await.len(), 1);
    assert_eq!(
        announced(&pool, mako_events::feld::AUFTRAG_ANGELEGT, auftrag.id).await,
        1
    );
    assert_eq!(
        auftrag.fenster.letzter_arbeitstag,
        Some(date!(2026 - 12 - 11))
    );
    assert_eq!(auftrag.produkte.len(), 1);
    assert_eq!(auftrag.meldung, Meldung::Offen);
}

/// The result, its event and the report owed to makod are one commit, and the
/// order says where the report stands.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_result_commits_with_the_report_it_owes() {
    let (pool, _pg) = setup().await;
    let auftrag = market_order(&pool).await;
    let ergebnis = erledigt("MT-1");
    let done = pg::berichten(&pool, TENANT, MSB, auftrag.id, &ergebnis)
        .await
        .unwrap();
    assert_eq!(
        (done.status, done.meldung),
        (Status::Erledigt, Meldung::Unterwegs)
    );
    // The tool repeats itself: same answer, nothing sent twice.
    let again = pg::berichten(&pool, TENANT, MSB, auftrag.id, &ergebnis)
        .await
        .unwrap();
    assert_eq!(again.abgeschlossen_at, done.abgeschlossen_at);
    assert_eq!(commands(&pool).await, 1);
    assert_eq!(
        announced(&pool, mako_events::feld::AUFTRAG_ERLEDIGT, auftrag.id).await,
        1
    );
    assert!(matches!(
        pg::berichten(&pool, TENANT, MSB, auftrag.id, &erledigt("MT-2")).await,
        Err(Abgelehnt::Geschlossen(_))
    ));

    let (down, _) = makod(503).await;
    deliver(&pool, &down).await;
    assert_eq!(stand(&pool, auftrag.id).await.meldung, Meldung::Unterwegs);
    let (up, seen) = makod(202).await;
    deliver(&pool, &up).await;
    deliver(&pool, &up).await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0]["command"],
        mako_markt::commands::WIM_TECHNIK_AUSFUEHRUNG_MELDEN
    );
    assert_eq!(seen[0]["payload"]["outcome"], "ERFOLGREICH");
    assert_eq!(seen[0]["payload"]["visit_on"], "2026-12-08");
    assert_eq!(stand(&pool, auftrag.id).await.meldung, Meldung::Zugestellt);
}

/// A report makod refuses says so on the order until makod has the outcome.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_refused_report_shows_on_the_order() {
    let (pool, _pg) = setup().await;
    let auftrag = market_order(&pool).await;
    pg::berichten(&pool, TENANT, MSB, auftrag.id, &erledigt("MT-1"))
        .await
        .unwrap();
    let (refusing, _) = makod(422).await;
    for _ in 0..=mako_service::outbox::OutboxConfig::default().max_attempts {
        deliver(&pool, &refusing).await;
    }
    let refused = stand(&pool, auftrag.id).await;
    assert_eq!(refused.meldung, Meldung::Abgewiesen);
    assert!(refused.meldung_fehler.is_some());
    assert_eq!(refused.schritt, Some(Feldschritt::Klaeren));
    own_order(&pool, None).await;
    assert_eq!(
        alle(&pool, MSB).await[0].id,
        auftrag.id,
        "a refused report stands above every open order"
    );

    let completed = notice(
        auftrag.process_id.unwrap(),
        mako_events::mako::PROCESS_COMPLETED,
        json!({ "outcome": "executed", "besuch_am": "2026-12-08" }),
    );
    ingest::ingest(&pool, TENANT, &completed).await.unwrap();
    let done = stand(&pool, auftrag.id).await;
    assert_eq!(done.meldung, Meldung::Zugestellt);
    assert_eq!(done.schritt, None);
}

/// Every order names what it waits for and until when; the queue lists the
/// first due on top, and `zu_tun` leaves out the visits still ahead.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_order_says_what_it_waits_for() {
    let (pool, _pg) = setup().await;
    let now = time::OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .unwrap();
    let hours = time::Duration::hours;
    let unplanned = own_order(&pool, None).await;
    assert_eq!(unplanned.schritt, Some(Feldschritt::Planen));
    assert_eq!(
        unplanned.schritt_faellig_at, None,
        "no last day, no due date"
    );

    let mut planned = Vec::new();
    for (reference, von, bis) in [("next", 48, 50), ("past", -4, -2)] {
        let id = own_order(&pool, None).await.id;
        let termin = Termin {
            von: now + hours(von),
            bis: now + hours(bis),
        };
        planned.push(
            pg::planen(&pool, TENANT, MSB, id, Some(reference), Some(termin))
                .await
                .unwrap(),
        );
    }
    let [ahead, over] = planned.try_into().unwrap_or_else(|_| unreachable!());
    assert_eq!(ahead.schritt, Some(Feldschritt::Besuch));
    assert_eq!(ahead.schritt_faellig_at, Some(now + hours(50)));
    assert_eq!(over.schritt, Some(Feldschritt::Melden));

    // Taken by a contractor, and the last day is over.
    let lapsed = pg::anlegen(
        &pool,
        TENANT,
        &Neu {
            zeitraum: Feldzeitraum {
                spaetestens_am: mako_fristen::heute().previous_day(),
                ..Feldzeitraum::default()
            },
            ..neu(Some("MT-9"))
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(lapsed.schritt, Some(Feldschritt::Melden));

    let ids = async |auswahl: Auswahl<'_>| -> Vec<Uuid> {
        pg::liste(&pool, TENANT, MSB, &auswahl, 100)
            .await
            .unwrap()
            .0
            .iter()
            .map(|a| a.id)
            .collect()
    };
    let queue = ids(Auswahl::default()).await;
    assert_eq!(queue[2..], [ahead.id, unplanned.id]);
    assert_eq!(
        ids(Auswahl {
            zu_tun: true,
            ..Auswahl::default()
        })
        .await
        .len(),
        3,
        "the visit ahead waits for nobody here"
    );
    assert_eq!(
        ids(Auswahl {
            schritt: Some(Feldschritt::Besuch),
            ..Auswahl::default()
        })
        .await,
        [ahead.id]
    );
}

/// SR-9801: a result after the withdrawal stays on the withdrawn order. The
/// other order at the same Messlokation, and the process it runs in, keep
/// waiting for their own.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_late_result_reaches_no_other_order() {
    let (pool, _pg) = setup().await;
    let withdrawn = own_order(&pool, None).await;
    let active = market_order(&pool).await;
    pg::stornieren(&pool, TENANT, MSB, withdrawn.id, "Kunde sagt ab")
        .await
        .unwrap();
    let late = pg::berichten(&pool, TENANT, MSB, withdrawn.id, &erledigt("MT-1"))
        .await
        .unwrap();
    assert_eq!(late.status, Status::Storniert);
    assert!(late.ergebnis.is_none() && late.ergebnis_nach_storno.is_some());
    pg::berichten(&pool, TENANT, MSB, withdrawn.id, &erledigt("MT-1"))
        .await
        .unwrap();
    assert_eq!(
        announced(&pool, mako_events::feld::ERGEBNIS_NACH_STORNO, withdrawn.id).await,
        1
    );
    assert_eq!(commands(&pool).await, 0, "no report reaches makod");
    assert_eq!(stand(&pool, active.id).await.status, Status::Angelegt);
}

/// An order of the other Marktrolle does not exist for the caller, on any path.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn another_roles_order_does_not_exist() {
    let (pool, _pg) = setup().await;
    let id = market_order(&pool).await.id;
    let nb = &[Rolle::Nb];
    assert!(alle(&pool, nb).await.is_empty());
    assert!(pg::einer(&pool, TENANT, nb, id).await.unwrap().is_none());
    assert!(
        pg::einer(&pool, "another", MSB, id)
            .await
            .unwrap()
            .is_none()
    );
    for refused in [
        pg::planen(&pool, TENANT, nb, id, Some("MT-1"), None).await,
        pg::stornieren(&pool, TENANT, nb, id, "x").await,
        pg::berichten(&pool, TENANT, nb, id, &erledigt("MT-1")).await,
        pg::berichten(&pool, "another", MSB, id, &erledigt("MT-1")).await,
    ] {
        assert!(matches!(refused, Err(Abgelehnt::Unbekannt)));
    }
    assert_eq!(stand(&pool, id).await.status, Status::Angelegt);
}

/// The status follows the plan, inside the period the MSB confirmed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_visit_is_planned_inside_the_confirmed_period() {
    let (pool, _pg) = setup().await;
    let id = market_order(&pool).await.id;
    let termin = |von, bis| Some(Termin { von, bis });
    let plan = pg::planen(&pool, TENANT, MSB, id, Some("MT-1"), None)
        .await
        .unwrap();
    assert_eq!(plan.status, Status::Vergeben);
    let good = termin(
        datetime!(2026-12-08 08:00 UTC),
        datetime!(2026-12-08 10:00 UTC),
    );
    for _ in 0..2 {
        let plan = pg::planen(&pool, TENANT, MSB, id, Some("MT-1"), good)
            .await
            .unwrap();
        assert_eq!(plan.status, Status::Terminiert);
    }
    assert_eq!(
        announced(&pool, mako_events::feld::AUFTRAG_GEAENDERT, id).await,
        2,
        "the plan it already has announces nothing"
    );
    // 23:30 UTC on the 11th is the 12th in Berlin.
    let late = termin(
        datetime!(2026-12-11 22:30 UTC),
        datetime!(2026-12-11 23:30 UTC),
    );
    assert!(matches!(
        pg::planen(&pool, TENANT, MSB, id, Some("MT-1"), late).await,
        Err(Abgelehnt::AusserhalbFenster(_))
    ));
    assert!(matches!(
        pg::stornieren(&pool, TENANT, MSB, id, "x").await,
        Err(Abgelehnt::VomMarkt)
    ));
    // Another order may not take the reference.
    let other = own_order(&pool, None).await;
    assert!(matches!(
        pg::planen(&pool, TENANT, MSB, other.id, Some("MT-1"), None).await,
        Err(Abgelehnt::ReferenzVergeben)
    ));
}

/// The market is told the day of the visit as it was: a visit after the
/// confirmed period closes the order, one before its first day is refused.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_late_visit_closes_a_market_order_with_its_real_day() {
    let (pool, _pg) = setup().await;
    let id = market_order(&pool).await.id;
    let am = |besuch_am| {
        let mut ergebnis = erledigt("MT-1");
        ergebnis.besuch_am = besuch_am;
        ergebnis
    };
    assert!(matches!(
        pg::berichten(&pool, TENANT, MSB, id, &am(date!(2026 - 12 - 01))).await,
        Err(Abgelehnt::BesuchVorFenster(_))
    ));
    assert_eq!(commands(&pool).await, 0);
    let auftrag = pg::berichten(&pool, TENANT, MSB, id, &am(date!(2026 - 12 - 14)))
        .await
        .unwrap();
    assert_eq!(auftrag.status, Status::Erledigt);
    assert_eq!(auftrag.besuch_am, Some(date!(2026 - 12 - 14)));
    assert_eq!(commands(&pool).await, 1, "makod is owed the report");
}

/// An outcome reported at makod directly closes the order; one that overtook
/// its confirmation is sent again.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_outcome_at_makod_closes_the_order() {
    let (pool, _pg) = setup().await;
    let process = Uuid::new_v4();
    let failed = notice(
        process,
        mako_events::mako::PROCESS_COMPLETED,
        json!({ "outcome": "failed", "besuch_am": "2026-12-09" }),
    );
    assert!(ingest::ingest(&pool, TENANT, &failed).await.is_err());
    ingest::ingest(&pool, TENANT, &confirmed(process))
        .await
        .unwrap();
    for _ in 0..2 {
        ingest::ingest(&pool, TENANT, &failed).await.unwrap();
    }
    let auftrag = alle(&pool, MSB).await.remove(0);
    assert_eq!(auftrag.status, Status::Gescheitert);
    assert_eq!(auftrag.meldung, Meldung::Zugestellt);
    assert_eq!(auftrag.besuch_am, Some(date!(2026 - 12 - 09)));
    assert_eq!(commands(&pool).await, 0);
    assert_eq!(
        announced(&pool, mako_events::feld::AUFTRAG_GESCHEITERT, auftrag.id).await,
        1
    );
}
