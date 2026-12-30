//! DB-backed scenarios for the Sperrauftrag queue.
//!
//! Run with `just test-processd-db`, or:
//! `cargo test -p processd --test it -- db_scenarios:: --include-ignored`

use processd::sperr::model::{Arbeitszeit, OrderStatus, OrderType, Sparte};
use processd::sperr::pg::{self, CreateOrderRequest, Treffpunkt};
use sqlx::PgPool;
use time::macros::date;
use uuid::Uuid;

const TENANT: &str = "9900357000004";

type PgContainer = testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>;

async fn setup() -> (PgPool, PgContainer) {
    let (pool, container) = crate::pg_pool(4).await;
    // `event_outbox` is created by mako-service at startup, not by a migration,
    // so the harness has to create it too — otherwise any path that announces a
    // CloudEvent fails here and works in production.
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    (pool, container)
}

async fn pending_iftsta_escalations(pool: &PgPool) -> anyhow::Result<Vec<pg::StuckIftsta>> {
    let mut tx = pool.begin().await?;
    let orders = pg::claim_stuck_iftsta(&mut tx, TENANT).await?;
    tx.rollback().await?;
    Ok(orders)
}

fn prozess() -> String {
    Uuid::new_v4().to_string()
}

/// The orders a read of the queue returns.
async fn liste(
    pool: &sqlx::PgPool,
    tenant: &str,
    auswahl: &pg::Auswahl<'_>,
) -> anyhow::Result<Vec<pg::SperrOrderRow>> {
    pg::list_orders_pg(pool, tenant, auswahl, 100)
        .await
        .map(|s| s.orders)
}

/// Queue `req`, and confirm it to the Lieferant where one ordered it.
async fn feldauftrag(pool: &PgPool, req: &CreateOrderRequest) -> Uuid {
    let id = pg::create_order_pg(pool, TENANT, req)
        .await
        .unwrap()
        .expect("inserted");
    if let Some(process) = &req.process_id {
        assert_eq!(
            pg::record_antwort(
                pool,
                TENANT,
                process.parse().unwrap(),
                true,
                Some("A08"),
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap(),
            pg::Vermerkt::Neu
        );
    }
    id
}

async fn stand(pool: &PgPool, id: Uuid) -> pg::SperrOrderRow {
    pg::fetch_order_pg(pool, id, TENANT)
        .await
        .unwrap()
        .expect("found")
}

async fn announced(pool: &PgPool, ce_type: &str, id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox
          WHERE ce_type = $1 AND envelope->'data'->>'order_id' = $2",
    )
    .bind(ce_type)
    .bind(id.to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

fn order(process_id: Option<String>) -> CreateOrderRequest {
    CreateOrderRequest {
        malo_id: "51238696012".to_owned(),
        lf_mp_id: "9900012345678".to_owned(),
        sparte: Sparte::Strom,
        order_type: OrderType::Sperrung,
        process_id,
        beauftragt_at: None,
        ausfuehrung_am: Some(date!(2026 - 09 - 01)),
        ausfuehrung_um: None,
        fruehestens_am: None,
        arbeitszeit: None,
        treffpunkt: Treffpunkt {
            hinweis: Some("Zählerschrank im Hof".to_owned()),
            strasse: Some("Musterstraße 12".to_owned()),
            plz: Some("10115".to_owned()),
            ort: Some("Berlin".to_owned()),
            land: Some("DE".to_owned()),
        },
        hinweis: Some("Hund im Garten".to_owned()),
        external_ref: None,
    }
}

/// The ORDERS fields the field team needs survive the round-trip: which date is
/// a requirement and which an earliest-start, and where the technician goes.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_order_round_trips_with_its_orders_fields() {
    let (pool, _pg) = setup().await;
    let req = order(Some(prozess()));
    let id = pg::create_order_pg(&pool, TENANT, &req)
        .await
        .unwrap()
        .expect("inserted");

    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .expect("found");
    assert_eq!(row.order_type, OrderType::Sperrung);
    assert_eq!(row.status, OrderStatus::Pending);
    assert_eq!(row.ausfuehrung_am, Some(date!(2026 - 09 - 01)));
    assert_eq!(row.fruehestens_am, None);
    assert_eq!(row.treffpunkt_ort.as_deref(), Some("Berlin"));
    assert_eq!(row.hinweis.as_deref(), Some("Hund im Garten"));
    assert_eq!(
        row.pruefidentifikator,
        Some(17115),
        "an order with a market process records the PID it arrived on"
    );
    assert_eq!(row.iftsta_attempts, 0);
}

/// A redelivered ORDERS must not queue a second disconnection.
///
/// BDEW AS4 mandates ReceptionAwareness retry with a stable MessageId, so a
/// duplicate is the expected case, not an anomaly.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_redelivered_orders_does_not_queue_a_second_disconnection() {
    let (pool, _pg) = setup().await;
    let process = prozess();
    let first = pg::create_order_pg(&pool, TENANT, &order(Some(process.clone())))
        .await
        .unwrap();
    assert!(first.is_some());
    let second = pg::create_order_pg(&pool, TENANT, &order(Some(process)))
        .await
        .unwrap();
    assert!(
        second.is_none(),
        "the same market process must map to exactly one work order"
    );

    // Two operator-created orders, which have no process, are *not* duplicates
    // of each other — NULL is distinct under a plain UNIQUE.
    assert!(
        pg::create_order_pg(&pool, TENANT, &order(None))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        pg::create_order_pg(&pool, TENANT, &order(None))
            .await
            .unwrap()
            .is_some()
    );
}

/// An outcome commits with the IFTSTA 21039 it owes: the field team's report
/// never waits on makod, and the Auftragsstatus cannot be lost behind it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_outcome_commits_with_its_iftsta_command() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;
    let outcome = pg::Outcome::Failed {
        reason: "Zutritt verweigert",
        pruefschritt_code: Some("A04"),
        endgueltig: true,
        msb_refused: false,
        responsible: None,
        bisherige_versuche: None,
    };
    let reported = pg::report_outcome(&pool, id, TENANT, &outcome)
        .await
        .unwrap();
    assert_eq!(
        reported,
        pg::Reported::Recorded {
            iftsta_queued: true
        }
    );
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, OrderStatus::Failed);
    assert_eq!(row.pruefschritt_code.as_deref(), Some("A04"));
    assert!(row.iftsta_dispatched_at.is_none(), "not delivered yet");
    assert_eq!(row.iftsta_attempts, 0);

    let body: serde_json::Value = sqlx::query_scalar(
        "SELECT envelope->'body' FROM event_outbox WHERE kind = 'command' AND event_id = $1",
    )
    .bind(pg::iftsta_key(id))
    .fetch_one(&pool)
    .await
    .expect("the IFTSTA is owed in the outbox");
    assert_eq!(
        body["command"],
        mako_markt::commands::GPKE_SPERRUNG_AUSFUEHRUNG_MELDEN
    );
    let payload: mako_markt::commands::SperrungAusfuehrungMelden =
        serde_json::from_value(body["payload"].clone()).expect("the body makod reads");
    assert_eq!(
        payload.ergebnis,
        mako_engine::sperrung_nb::Ausfuehrung::Failed {
            code: "A04".into(),
            reason: "Zutritt verweigert".into(),
        }
    );
}

/// A second outcome for the same order is refused.
///
/// Execute and fail race in the field. Without the claim guard the Lieferant
/// receives an Ausführungs- *and* a Fehlmeldung for one order, with no way to
/// tell which is true.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_order_reaches_exactly_one_terminal_outcome() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;

    let executed = pg::Outcome::Executed {
        at: time::OffsetDateTime::now_utc(),
        note: Some("TW-2026-0714-001"),
        pruefschritt_code: Some("A07"),
    };
    assert!(matches!(
        pg::report_outcome(&pool, id, TENANT, &executed)
            .await
            .unwrap(),
        pg::Reported::Recorded { .. }
    ));

    let failed = pg::Outcome::Failed {
        reason: "Zutritt verweigert",
        pruefschritt_code: Some("A04"),
        endgueltig: true,
        msb_refused: false,
        responsible: None,
        bisherige_versuche: None,
    };
    assert_eq!(
        pg::report_outcome(&pool, id, TENANT, &failed)
            .await
            .unwrap(),
        pg::Reported::NichtOffen {
            status: OrderStatus::Executed,
            executed_at: pg::fetch_order_pg(&pool, id, TENANT)
                .await
                .unwrap()
                .unwrap()
                .executed_at,
        },
        "the claim guard refuses the second outcome and says what the order became"
    );
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, OrderStatus::Executed);
    assert!(row.fail_reason.is_none());
}

/// Only an operator's own `pending` order can be withdrawn, and the cancellation announces itself.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn cancelling_is_pending_only_and_announced() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(None)).await;

    let mut tx = pool.begin().await.unwrap();
    let pg::Cancelled::Done(betroffen) = pg::cancel_order_pg(&mut tx, id, TENANT).await.unwrap()
    else {
        panic!("a pending order is withdrawn");
    };
    processd::sperr::events::storniert(&mut tx, TENANT, id, &betroffen)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let queued: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM event_outbox WHERE ce_type = $1 AND envelope->'data'->>'order_id' = $2",
    )
    .bind(mako_events::sperr::STORNIERT)
    .bind(id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(queued, 1, "de.mako.sperr.storniert is on the outbox");

    // A terminal order stays terminal.
    let mut conn = pool.acquire().await.unwrap();
    let again = pg::cancel_order_pg(&mut conn, id, TENANT).await.unwrap();
    assert!(
        matches!(
            again,
            pg::Cancelled::NichtOffen {
                status: OrderStatus::Cancelled,
                executed_at: None,
            }
        ),
        "a cancelled order cannot be cancelled twice: {again:?}"
    );
    assert!(matches!(
        pg::cancel_order_pg(&mut conn, Uuid::new_v4(), TENANT)
            .await
            .unwrap(),
        pg::Cancelled::NotFound
    ));
}

/// A cancel that reaches an order already carried out says so, with the
/// instant of the act: the caller has to know which came first.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_cancel_after_the_act_answers_with_the_instant_of_the_act() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(None)).await;
    pg::report_outcome(&pool, id, TENANT, &executed())
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let late = pg::cancel_order_pg(&mut conn, id, TENANT).await.unwrap();
    assert!(
        matches!(
            late,
            pg::Cancelled::NichtOffen {
                status: OrderStatus::Executed,
                executed_at: Some(_),
            }
        ),
        "{late:?}"
    );
}

/// An execution reported for a withdrawn order is kept and announced, not
/// refused: the supply was interrupted whatever the queue says. No IFTSTA is
/// queued, and a second report changes nothing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_execution_reported_after_the_withdrawal_is_kept_as_a_conflict() {
    let (pool, _pg) = setup().await;
    let mut req = order(Some(prozess()));
    req.external_ref = Some("JOB-4711".to_owned());
    let id = feldauftrag(&pool, &req).await;
    let process = req.process_id.as_deref().unwrap().parse().unwrap();
    let at = time::OffsetDateTime::now_utc();
    pg::record_stornierung(&pool, TENANT, process, at)
        .await
        .unwrap();
    pg::record_stornierungsantwort(&pool, TENANT, process, true, Some("A03"), at)
        .await
        .unwrap();

    let reported = pg::report_outcome(&pool, id, TENANT, &executed())
        .await
        .unwrap();
    assert!(
        matches!(
            reported,
            pg::Reported::NachStorno {
                cancelled_at: Some(_)
            }
        ),
        "{reported:?}"
    );

    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, OrderStatus::Cancelled, "the withdrawal stands");
    assert!(
        row.executed_at.is_some(),
        "and the report is kept beside it"
    );
    assert!(
        row.iftsta_faellig_am.is_none(),
        "no IFTSTA is owed by default"
    );
    let lesart = mako_service::policy::Policy::default();
    assert_eq!(
        pg::SperrOrderView::new(row, &lesart).conflict,
        Some(pg::EXECUTED_AFTER_CANCEL)
    );

    let (announced, external_ref): (i64, Option<String>) = sqlx::query_as(
        "SELECT COUNT(*), MAX(envelope->'data'->>'external_ref') FROM event_outbox \
         WHERE ce_type = $1 AND envelope->'data'->>'order_id' = $2",
    )
    .bind(mako_events::sperr::AUSFUEHRUNG_NACH_STORNO)
    .bind(id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(announced, 1);
    assert_eq!(external_ref.as_deref(), Some("JOB-4711"));
    let commands: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE event_id = $1")
        .bind(pg::iftsta_key(id))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        commands, 0,
        "which Auftragsstatus a withdrawn order owes is a person's decision"
    );

    let again = pg::report_outcome(&pool, id, TENANT, &executed())
        .await
        .unwrap();
    assert!(
        matches!(
            again,
            pg::Reported::NichtOffen {
                status: OrderStatus::Cancelled,
                executed_at: Some(_),
            }
        ),
        "{again:?}"
    );
}

/// The executing system's reference is unique per tenant, found by the list,
/// attachable to an order that arrived without one, and echoed on its events.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_external_ref_names_one_order_and_is_echoed() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;
    assert_eq!(
        pg::set_external_ref(&pool, id, TENANT, "JOB-1")
            .await
            .unwrap(),
        pg::RefSet::Done
    );
    assert_eq!(
        pg::set_external_ref(&pool, Uuid::new_v4(), TENANT, "JOB-2")
            .await
            .unwrap(),
        pg::RefSet::NotFound
    );

    let mut second = order(Some(prozess()));
    second.external_ref = Some("JOB-1".to_owned());
    let taken = pg::create_order_pg(&pool, TENANT, &second)
        .await
        .unwrap_err();
    assert!(taken.is::<pg::ExternalRefTaken>(), "{taken:#}");
    second.external_ref = None;
    let other = feldauftrag(&pool, &second).await;
    assert_eq!(
        pg::set_external_ref(&pool, other, TENANT, "JOB-1")
            .await
            .unwrap(),
        pg::RefSet::Taken
    );
    // Another tenant's reference is its own.
    let mut foreign = order(Some(prozess()));
    foreign.external_ref = Some("JOB-1".to_owned());
    pg::create_order_pg(&pool, "other-tenant", &foreign)
        .await
        .unwrap()
        .unwrap();

    let found = liste(
        &pool,
        TENANT,
        &pg::Auswahl {
            external_ref: Some("JOB-1"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, id.to_string());

    let failed = pg::Outcome::Failed {
        reason: "niemand angetroffen",
        pruefschritt_code: None,
        endgueltig: false,
        msb_refused: false,
        responsible: Some(processd::sperr::model::Responsible::Nobody),
        bisherige_versuche: None,
    };
    pg::report_outcome(&pool, id, TENANT, &failed)
        .await
        .unwrap();
    let (external_ref, responsible): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT envelope->'data'->>'external_ref', envelope->'data'->>'responsible' \
         FROM event_outbox WHERE ce_type = $1 AND envelope->'data'->>'order_id' = $2",
    )
    .bind(mako_events::sperr::VERSUCH_GESCHEITERT)
    .bind(id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(external_ref.as_deref(), Some("JOB-1"));
    assert_eq!(responsible.as_deref(), Some("nobody"));
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.responsible,
        Some(processd::sperr::model::Responsible::Nobody),
        "the first visit's party is on the order while it is still open"
    );
    assert_eq!(
        row.letzter_versuch_grund.as_deref(),
        Some("niemand angetroffen")
    );
}

/// The day an order may be carried out is announced once, with the Treffpunkt
/// and the window — and an Entsperrauftrag, which names no date, is due at once.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_order_becoming_due_is_announced_once_with_where_to_go() {
    let (pool, _pg) = setup().await;
    let mut past = order(Some(prozess()));
    past.ausfuehrung_am = Some(date!(2020 - 01 - 01));
    past.external_ref = Some("JOB-DUE".to_owned());
    let due_id = feldauftrag(&pool, &past).await;

    let mut future = order(Some(prozess()));
    future.ausfuehrung_am = None;
    future.fruehestens_am = Some(date!(2099 - 01 - 01));
    let future_id = feldauftrag(&pool, &future).await;

    let mut entsperrung = order(Some(prozess()));
    entsperrung.order_type = OrderType::Entsperrung;
    entsperrung.ausfuehrung_am = None;
    entsperrung.arbeitszeit = Some(Arbeitszeit::AuchAusserhalb);
    let entsperr_id = feldauftrag(&pool, &entsperrung).await;

    let listed: Vec<String> = liste(
        &pool,
        TENANT,
        &pg::Auswahl {
            status: Some(OrderStatus::Pending),
            due: true,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .into_iter()
    .map(|r| r.id)
    .collect();
    assert!(listed.contains(&due_id.to_string()));
    assert!(
        listed.contains(&entsperr_id.to_string()),
        "an Entsperrauftrag names no date and is owed unverzüglich: due at once, not never"
    );
    assert!(!listed.contains(&future_id.to_string()));

    assert!(processd::sperr::worker::sweep(&pool, TENANT).await.unwrap());
    processd::sperr::worker::sweep(&pool, TENANT).await.unwrap();

    let rows: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT envelope->>'subject', envelope->'data' FROM event_outbox WHERE ce_type = $1",
    )
    .bind(mako_events::sperr::AUFTRAG_FAELLIG)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows.len(),
        2,
        "each due order once, the future one not: {rows:?}"
    );
    let (_, data) = rows
        .iter()
        .find(|(subject, _)| *subject == due_id.to_string())
        .expect("the due order is announced under its own id");
    assert_eq!(data["external_ref"], "JOB-DUE");
    assert_eq!(data["sparte"], "STROM");
    assert_eq!(data["treffpunkt"]["strasse"], "Musterstraße 12");
    assert_eq!(data["ausfuehrung_am"], "2020-01-01");
    assert_eq!(data["order_type"], "sperrung");
    let (_, entsperr) = rows
        .iter()
        .find(|(subject, _)| *subject == entsperr_id.to_string())
        .expect("the Entsperrauftrag is announced");
    assert_eq!(entsperr["arbeitszeit"], "Z54");
}

/// A dead-lettered IFTSTA is escalated, once.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_dead_lettered_iftsta_is_escalated_once() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;
    pg::report_outcome(&pool, id, TENANT, &executed())
        .await
        .unwrap();
    // Still being delivered: not stuck.
    assert!(pending_iftsta_escalations(&pool).await.unwrap().is_empty());
    sqlx::query(
        "UPDATE event_outbox SET dead_lettered_at = now(), attempts = 8, \
         last_error = 'connection refused' WHERE event_id = $1",
    )
    .bind(pg::iftsta_key(id))
    .execute(&pool)
    .await
    .unwrap();

    let stuck = pending_iftsta_escalations(&pool).await.unwrap();
    assert_eq!(stuck.len(), 1);
    assert_eq!(stuck[0].attempts, 8, "the attempts actually made");
    assert_eq!(stuck[0].last_error, "connection refused");
    assert!(processd::sperr::worker::sweep(&pool, TENANT).await.unwrap());
    assert!(
        pending_iftsta_escalations(&pool).await.unwrap().is_empty(),
        "an escalated order is announced once, not on every sweep"
    );
    assert_eq!(ausstehend(&pool).await, 1);

    let s = pg::stats_pg(&pool, TENANT).await.unwrap();
    assert_eq!(s.iftsta_outstanding, 1);
    assert_eq!(s.iftsta_stuck, 1);
}

fn executed() -> pg::Outcome<'static> {
    pg::Outcome::Executed {
        at: time::OffsetDateTime::now_utc(),
        note: None,
        pruefschritt_code: Some("A07"),
    }
}

async fn ausstehend(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE ce_type = $1")
        .bind(mako_events::sperr::IFTSTA_AUSSTEHEND)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Tenants do not see each other's disconnection queue.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_queue_is_tenant_isolated() {
    let (pool, _pg) = setup().await;
    let mine = feldauftrag(&pool, &order(Some(prozess()))).await;
    pg::create_order_pg(&pool, "OTHER", &order(Some(prozess())))
        .await
        .unwrap()
        .unwrap();

    let rows = liste(&pool, TENANT, &pg::Auswahl::default()).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, mine.to_string());
    assert!(
        pg::fetch_order_pg(&pool, mine, "OTHER")
            .await
            .unwrap()
            .is_none(),
        "another tenant cannot read this order by id"
    );
    assert!(
        liste(&pool, "", &pg::Auswahl::default())
            .await
            .unwrap()
            .is_empty(),
        "an empty tenant is not a wildcard"
    );
}

/// The database refuses an order carrying both a fixed and an earliest date.
///
/// The API refuses it too (`CreateOrderRequest::validate`); this pins that the
/// constraint holds for anything that reaches the table by another route.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_two_orders_dates_are_mutually_exclusive_in_the_schema() {
    let (pool, _pg) = setup().await;
    let err = sqlx::query(
        "INSERT INTO sperr_orders (tenant, malo_id, lf_mp_id, sparte, order_type, \
         ausfuehrung_am, fruehestens_am) VALUES ($1, '51238696012', 'LF', 'STROM', 'sperrung', \
         DATE '2026-09-01', DATE '2026-09-03')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await;
    assert!(err.is_err(), "DTM+203 and DTM+469 are alternatives");
}

/// The due list is what the field team works from, ordered soonest first.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_due_list_is_the_field_dispatch_list() {
    let (pool, _pg) = setup().await;
    let mut past = order(Some(prozess()));
    past.ausfuehrung_am = Some(date!(2020 - 01 - 01));
    let due_id = feldauftrag(&pool, &past).await;

    let mut future = order(Some(prozess()));
    future.ausfuehrung_am = None;
    future.fruehestens_am = Some(date!(2099 - 01 - 01));
    pg::create_order_pg(&pool, TENANT, &future).await.unwrap();

    let due = liste(
        &pool,
        TENANT,
        &pg::Auswahl {
            status: Some(OrderStatus::Pending),
            due: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(due.len(), 1, "only the order whose date has arrived is due");
    assert_eq!(due[0].id, due_id.to_string());

    let all = liste(&pool, TENANT, &pg::Auswahl::default()).await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, due_id.to_string(), "soonest first");

    let s = pg::stats_pg(&pool, TENANT).await.unwrap();
    assert_eq!(s.pending, 2);
    assert_eq!(s.overdue_pending, 1);
}

/// An Entsperrauftrag carries its `IMD+7081` Arbeitszeit through the store.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_entsperrauftrag_keeps_its_arbeitszeit() {
    let (pool, _pg) = setup().await;
    let mut req = order(Some(prozess()));
    req.order_type = OrderType::Entsperrung;
    req.ausfuehrung_am = None;
    req.arbeitszeit = Some(Arbeitszeit::AuchAusserhalb);
    let id = feldauftrag(&pool, &req).await;

    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.order_type, OrderType::Entsperrung);
    assert_eq!(row.arbeitszeit, Some(Arbeitszeit::AuchAusserhalb));
    assert_eq!(
        row.pruefidentifikator,
        Some(17117),
        "an Entsperrauftrag arrives on 17117"
    );
}

/// GPKE Teil 2 Kap. 3.5.1.2 Nr. 5: „Der NB führt bis zu zwei Sperrversuche
/// innerhalb eines Sperrauftrags durch."
///
/// The first unsuccessful visit is recorded and the order stays in the queue —
/// no IFTSTA, because the Lieferant is still owed a second attempt. The second
/// closes it and reports `Z13 gescheitert`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_first_sperrversuch_does_not_close_the_order() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;

    let versuch = |reason| pg::Outcome::Failed {
        reason,
        pruefschritt_code: Some("A04"),
        endgueltig: false,
        msb_refused: false,
        responsible: None,
        bisherige_versuche: None,
    };

    let first = pg::report_outcome(&pool, id, TENANT, &versuch("niemand angetroffen"))
        .await
        .unwrap();
    assert_eq!(
        first,
        pg::Reported::VersuchNotiert { sperrversuche: 1 },
        "the first attempt is recorded, not reported"
    );
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, processd::sperr::model::OrderStatus::Pending);
    assert_eq!(row.sperrversuche, 1);
    assert!(
        row.iftsta_faellig_am.is_none(),
        "no IFTSTA Frist runs while the order is still open"
    );

    let second = pg::report_outcome(&pool, id, TENANT, &versuch("erneut niemand"))
        .await
        .unwrap();
    assert_eq!(
        second,
        pg::Reported::Recorded {
            iftsta_queued: true
        },
        "the second attempt exhausts the allowance and closes the order"
    );
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, processd::sperr::model::OrderStatus::Failed);
    assert_eq!(row.sperrversuche, 2);
    assert!(
        row.iftsta_faellig_am.is_some(),
        "the IFTSTA Frist starts when the Sperrauftrag is abgeschlossen"
    );
}

/// A report whose reply is lost is sent again. Counted twice, one visit would
/// use up both Sperrversuche and tell the Lieferant the Sperrung failed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_visit_reported_twice_counts_once() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;
    let besuch = |endgueltig, bisherige| pg::Outcome::Failed {
        reason: "niemand angetroffen",
        pruefschritt_code: Some("A04"),
        endgueltig,
        msb_refused: false,
        responsible: None,
        bisherige_versuche: Some(bisherige),
    };
    assert_eq!(
        pg::report_outcome(&pool, id, TENANT, &besuch(false, 0))
            .await
            .unwrap(),
        pg::Reported::VersuchNotiert { sperrversuche: 1 }
    );
    for endgueltig in [false, true] {
        assert_eq!(
            pg::report_outcome(&pool, id, TENANT, &besuch(endgueltig, 0))
                .await
                .unwrap(),
            pg::Reported::SchonGemeldet { sperrversuche: 1 }
        );
    }
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, processd::sperr::model::OrderStatus::Pending);
    assert_eq!(row.sperrversuche, 1);
    assert_eq!(
        pg::report_outcome(&pool, id, TENANT, &besuch(false, 1))
            .await
            .unwrap(),
        pg::Reported::Recorded {
            iftsta_queued: true
        }
    );
}

/// GPKE Teil 2 ch. 3.5.2.2, p. 111 permits further restoration visits as necessary.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn restoration_retries_until_reconnected_or_a_final_obstacle_is_reported() {
    let (pool, _pg) = setup().await;
    let mut req = order(Some(prozess()));
    req.order_type = OrderType::Entsperrung;
    req.ausfuehrung_am = None;
    req.arbeitszeit = Some(Arbeitszeit::Innerhalb);
    let id = feldauftrag(&pool, &req).await;
    let mut failure = pg::Outcome::Failed {
        reason: "site inaccessible",
        pruefschritt_code: None,
        endgueltig: false,
        msb_refused: false,
        responsible: None,
        bisherige_versuche: None,
    };
    for count in 1..=3 {
        assert_eq!(
            pg::report_outcome(&pool, id, TENANT, &failure)
                .await
                .unwrap(),
            pg::Reported::VersuchNotiert {
                sperrversuche: count
            }
        );
    }
    if let pg::Outcome::Failed { endgueltig, .. } = &mut failure {
        *endgueltig = true;
    }
    assert_eq!(
        pg::report_outcome(&pool, id, TENANT, &failure)
            .await
            .unwrap(),
        pg::Reported::InvalidStatusCode
    );
    if let pg::Outcome::Failed {
        pruefschritt_code, ..
    } = &mut failure
    {
        *pruefschritt_code = Some("A02");
    }
    assert_eq!(
        pg::report_outcome(&pool, id, TENANT, &failure)
            .await
            .unwrap(),
        pg::Reported::Recorded {
            iftsta_queued: true
        }
    );
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.sperrversuche, 4);
}

/// A legal or factual impossibility (Kap. 3.5.1.2 Nr. 5: „gerichtliche Verfügung",
/// „lebenserhaltende medizinische Geräte") closes the order on the first
/// report — there is nothing a second visit could change.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_endgueltige_verhinderung_closes_the_order_at_once() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;

    let reported = pg::report_outcome(
        &pool,
        id,
        TENANT,
        &pg::Outcome::Failed {
            reason: "gerichtliche Verfügung untersagt die Sperrung",
            pruefschritt_code: Some("A05"),
            endgueltig: true,
            msb_refused: false,
            responsible: None,
            bisherige_versuche: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        reported,
        pg::Reported::Recorded {
            iftsta_queued: true
        }
    );
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, processd::sperr::model::OrderStatus::Failed);
}

/// The 6-Werktage execution window is computed on insert and drives the
/// overdue sweep — an order whose window has passed is announced once.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_execution_window_is_stored_and_swept() {
    let (pool, _pg) = setup().await;
    let mut req = order(Some(prozess()));
    req.fruehestens_am = Some(mako_fristen::heute() - time::Duration::days(30));
    req.ausfuehrung_am = None;
    let id = feldauftrag(&pool, &req).await;

    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.ausfuehrung_faellig_am,
        pg::ausfuehrung_faellig_am(None, req.fruehestens_am),
        "the window is stored, not recomputed by every reader"
    );

    let mut first = pool.begin().await.unwrap();
    let mut second = pool.begin().await.unwrap();
    assert_eq!(
        pg::claim_overdue_executions(&mut first, TENANT)
            .await
            .unwrap()[0]
            .0,
        id
    );
    assert!(
        pg::claim_overdue_executions(&mut second, TENANT)
            .await
            .unwrap()
            .is_empty()
    );
    first.rollback().await.unwrap();
    assert_eq!(
        pg::claim_overdue_executions(&mut second, TENANT)
            .await
            .unwrap()[0]
            .0,
        id
    );
    second.commit().await.unwrap();

    req.process_id = None;
    let other = feldauftrag(&pool, &req).await;
    let mut cancel = pool.begin().await.unwrap();
    assert!(matches!(
        pg::cancel_order_pg(&mut cancel, other, TENANT)
            .await
            .unwrap(),
        pg::Cancelled::Done(_)
    ));
    let mut sweep = pool.begin().await.unwrap();
    assert!(
        pg::claim_overdue_executions(&mut sweep, TENANT)
            .await
            .unwrap()
            .is_empty()
    );
    cancel.commit().await.unwrap();
    assert!(
        pg::claim_overdue_executions(&mut sweep, TENANT)
            .await
            .unwrap()
            .is_empty()
    );
}

/// An IFTSTA past its Frist is escalated while its command is still being
/// retried: the Lieferant is owed the Auftragsstatus by the 1. WT nach Abschluss
/// (GPKE Teil 2 Kap. 3.5.1.2 Nr. 5), whatever the delivery is doing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_overdue_iftsta_is_escalated_while_still_retrying() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;
    pg::report_outcome(&pool, id, TENANT, &executed())
        .await
        .unwrap();
    sqlx::query("UPDATE sperr_orders SET iftsta_faellig_am = heute() - 1 WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let stuck = pending_iftsta_escalations(&pool).await.unwrap();
    assert_eq!(stuck.len(), 1);
    assert_eq!(
        stuck[0].attempts, 0,
        "the attempts actually made, not a cap"
    );
    assert!(processd::sperr::worker::sweep(&pool, TENANT).await.unwrap());
    assert!(pending_iftsta_escalations(&pool).await.unwrap().is_empty());
}

/// An operator-created order owes no IFTSTA: no Lieferant is waiting, so it is
/// closed in the transaction that records its outcome and nothing is queued.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_operator_order_is_closed_without_an_iftsta() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(None)).await;
    assert_eq!(
        pg::report_outcome(&pool, id, TENANT, &executed())
            .await
            .unwrap(),
        pg::Reported::Recorded {
            iftsta_queued: false
        }
    );
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.iftsta_ref.as_deref(), Some("local"));
    assert!(row.iftsta_dispatched_at.is_some());
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = 'command'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(queued, 0);
}

/// The order the dispatcher reads states the earliest Sperrtermin under
/// `[policy] msb_vorlauf_lesart`, counted from the day the order arrived: a
/// date five Werktage out is inside the MSB's window under the default
/// `additiv` and admissible under `wortlaut`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_order_view_states_the_msb_window_under_the_reading() {
    use mako_service::policy::Policy;
    use processd::config::{MsbVorlaufLesart, ProcessdPolicy};
    let (pool, _pg) = setup().await;
    let heute = mako_fristen::heute();
    let fuenf_wt = mako_fristen::add_werktage(heute, 5, mako_fristen::HolidayCalendar::BdewMaKo);
    let mut req = order(Some(prozess()));
    req.ausfuehrung_am = Some(fuenf_wt);
    let id = pg::create_order_pg(&pool, TENANT, &req)
        .await
        .unwrap()
        .expect("inserted");
    let row = || async {
        pg::fetch_order_pg(&pool, id, TENANT)
            .await
            .unwrap()
            .expect("found")
    };

    let additiv =
        pg::SperrOrderView::new(row().await, &ProcessdPolicy::default().msb_vorlauf_lesart);
    let fenster = additiv.msb_fenster.expect("a Sperrauftrag names a date");
    assert!(!fenster.eingehalten, "{fenster:?}");
    assert_eq!(
        fenster.fruehester_sperrtermin,
        mako_fristen::add_werktage(heute, 6, mako_fristen::HolidayCalendar::BdewMaKo)
    );
    let json = serde_json::to_value(pg::SperrOrderView::new(
        row().await,
        &ProcessdPolicy::default().msb_vorlauf_lesart,
    ))
    .unwrap();
    assert_eq!(json["msb_fenster"]["lesart"]["value"], "additiv");
    assert_eq!(
        json["malo_id"], "51238696012",
        "the row stays flat beside the window"
    );

    let wortlaut =
        pg::SperrOrderView::new(row().await, &Policy::explicit(MsbVorlaufLesart::Wortlaut));
    assert!(wortlaut.msb_fenster.expect("dated").eingehalten);
}

/// A fake makod answering `status`, recording each command it receives.
async fn fake_makod(
    status: u16,
) -> (
    String,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let rec = std::sync::Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/api/v1/commands",
        axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            let rec = std::sync::Arc::clone(&rec);
            async move {
                rec.lock().unwrap().push(body);
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    axum::Json(serde_json::json!({
                        "process_id": "00000000-0000-0000-0000-0000000021a9",
                        "idempotency_key": "k",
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

/// With makod down the IFTSTA survives; when it returns the Auftragsstatus goes
/// out once and the order is stamped dispatched. A command that keeps failing
/// past the shared budget is dead-lettered and escalated from there.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_iftsta_reaches_makod_once_after_an_outage_or_escalates() {
    let (pool, _pg) = setup().await;
    let fast = mako_service::outbox::OutboxConfig {
        backoff: vec![std::time::Duration::ZERO],
        lease: std::time::Duration::ZERO,
        ..Default::default()
    };
    let key = secrecy::SecretString::from("test");
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;
    pg::report_outcome(&pool, id, TENANT, &executed())
        .await
        .unwrap();

    // makod down.
    let (down, _) = fake_makod(503).await;
    processd::makod_worker(pool.clone(), down, key.clone())
        .with_config(fast.clone())
        .flush_once()
        .await
        .unwrap();
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert!(row.iftsta_dispatched_at.is_none());
    assert_eq!(
        row.iftsta_attempts, 1,
        "the attempt is read off the command"
    );
    assert!(row.iftsta_last_error.is_some());

    // makod back.
    let (up, seen) = fake_makod(202).await;
    let worker = processd::makod_worker(pool.clone(), up, key.clone()).with_config(fast.clone());
    worker.flush_once().await.unwrap();
    worker.flush_once().await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1, "one field report to makod");
    assert_eq!(
        seen.lock().unwrap()[0]["command"],
        mako_markt::commands::GPKE_SPERRUNG_AUSFUEHRUNG_MELDEN
    );
    let row = pg::fetch_order_pg(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert!(row.iftsta_dispatched_at.is_some());
    assert_eq!(
        row.iftsta_ref.as_deref(),
        Some("00000000-0000-0000-0000-0000000021a9")
    );

    // A second order whose command never gets through.
    let other = feldauftrag(&pool, &order(Some(prozess()))).await;
    pg::report_outcome(&pool, other, TENANT, &executed())
        .await
        .unwrap();
    let (down, _) = fake_makod(503).await;
    let worker = processd::makod_worker(pool.clone(), down, key).with_config(fast);
    for _ in 0..=mako_service::outbox::OutboxConfig::default().max_attempts {
        worker.flush_once().await.unwrap();
    }
    assert!(processd::sperr::worker::sweep(&pool, TENANT).await.unwrap());
    assert_eq!(ausstehend(&pool).await, 1, "escalated from the dead letter");
}

/// Each state change of an order commits with the CloudEvent that announces
/// it: the arrival, a failed Sperrversuch and the terminal outcome. Enqueued on
/// a transaction of its own after the state committed, a failure between the
/// two leaves the order moved and nothing announcing it — and nothing moves it
/// again, so the event is never sent.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn every_state_change_commits_with_its_announcement() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;
    assert_eq!(
        announced(&pool, mako_events::sperr::AUFTRAG_EINGEGANGEN, id).await,
        1,
        "the order commits with its arrival"
    );
    let versuch = pg::Outcome::Failed {
        reason: "niemand angetroffen",
        pruefschritt_code: Some("A04"),
        endgueltig: false,
        msb_refused: false,
        responsible: None,
        bisherige_versuche: None,
    };
    pg::report_outcome(&pool, id, TENANT, &versuch)
        .await
        .unwrap();
    assert_eq!(
        announced(&pool, mako_events::sperr::VERSUCH_GESCHEITERT, id).await,
        1,
        "a Sperrversuch commits with its announcement"
    );
    pg::report_outcome(&pool, id, TENANT, &executed())
        .await
        .unwrap();
    assert_eq!(
        announced(&pool, mako_events::sperr::AUSGEFUEHRT, id).await,
        1,
        "the outcome commits with its announcement"
    );
}

/// The Lieferant's order is no field work until it is confirmed: not on the
/// dispatch list, not announced as due, and no outcome is taken for it. A
/// technician sent on an unanswered order disconnects a household on one the NB
/// may still refuse.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_unanswered_order_is_no_field_work() {
    let (pool, _pg) = setup().await;
    let mut req = order(Some(prozess()));
    req.ausfuehrung_am = Some(date!(2020 - 01 - 01));
    let process = req.process_id.as_deref().unwrap().parse().unwrap();
    let id = pg::create_order_pg(&pool, TENANT, &req)
        .await
        .unwrap()
        .unwrap();
    let due = || async {
        liste(
            &pool,
            TENANT,
            &pg::Auswahl {
                due: true,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .len()
    };
    assert_eq!(due().await, 0);
    processd::sperr::worker::sweep(&pool, TENANT).await.unwrap();
    assert_eq!(
        announced(&pool, mako_events::sperr::AUFTRAG_FAELLIG, id).await,
        0
    );
    let versuch = pg::Outcome::Failed {
        reason: "niemand angetroffen",
        pruefschritt_code: Some("A04"),
        endgueltig: false,
        msb_refused: false,
        responsible: None,
        bisherige_versuche: None,
    };
    for outcome in [&executed(), &versuch] {
        assert_eq!(
            pg::report_outcome(&pool, id, TENANT, outcome)
                .await
                .unwrap(),
            pg::Reported::Unbeantwortet
        );
    }
    let s = pg::stats_pg(&pool, TENANT).await.unwrap();
    assert_eq!((s.antwort_offen, s.antwort_ueberfaellig), (1, 0));
    let row = stand(&pool, id).await;
    assert_eq!(
        row.antwort_faellig_at
            .map(time::OffsetDateTime::unix_timestamp),
        mako_fristen::antwort::antwort_deadline(17_115, row.created_at)
            .map(time::OffsetDateTime::unix_timestamp),
        "1. WT nach dem ÜT"
    );
    // The lead is years short, and the proposal names the tree's code for it.
    let view = pg::SperrOrderView::new(row, &mako_service::policy::Policy::default());
    assert_eq!(view.antwort_vorschlag.expect("too late").antwortcode, "A06");

    let answer = |angenommen, code| {
        pg::record_antwort(
            &pool,
            TENANT,
            process,
            angenommen,
            Some(code),
            time::OffsetDateTime::now_utc(),
        )
    };
    assert_eq!(answer(true, "A08").await.unwrap(), pg::Vermerkt::Neu);
    assert_eq!(
        answer(false, "A06").await.unwrap(),
        pg::Vermerkt::Bekannt,
        "the first answer stands"
    );
    assert_eq!(due().await, 1);
    assert_eq!(
        announced(&pool, mako_events::sperr::AUFTRAG_BEANTWORTET, id).await,
        1
    );
    let row = stand(&pool, id).await;
    assert_eq!(row.antwortcode.as_deref(), Some("A08"));
    let view = pg::SperrOrderView::new(row, &mako_service::policy::Policy::default());
    assert_eq!(view.antwort_vorschlag, None, "answered");
    assert_eq!(
        pg::record_antwort(
            &pool,
            TENANT,
            Uuid::new_v4(),
            true,
            None,
            time::OffsetDateTime::now_utc()
        )
        .await
        .unwrap(),
        pg::Vermerkt::KeinAuftrag
    );
}

/// A refused order ends unexecuted, and its Stornierung is still answered.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_refused_order_is_closed_and_its_stornierung_still_answered() {
    let (pool, _pg) = setup().await;
    let req = order(Some(prozess()));
    let process: Uuid = req.process_id.as_deref().unwrap().parse().unwrap();
    let id = pg::create_order_pg(&pool, TENANT, &req)
        .await
        .unwrap()
        .unwrap();
    let at = time::OffsetDateTime::now_utc();
    pg::record_antwort(&pool, TENANT, process, false, Some("A03"), at)
        .await
        .unwrap();
    assert_eq!(stand(&pool, id).await.status, OrderStatus::Rejected);
    pg::record_stornierung(&pool, TENANT, process, at)
        .await
        .unwrap();
    assert_eq!(
        pg::record_stornierungsantwort(&pool, TENANT, process, false, Some("A06"), at)
            .await
            .unwrap(),
        pg::Vermerkt::Neu
    );
    let row = stand(&pool, id).await;
    assert_eq!(row.status, OrderStatus::Rejected);
    assert_eq!(row.storno_code.as_deref(), Some("A06"));
    assert_eq!(announced(&pool, mako_events::sperr::STORNIERT, id).await, 0);
}

/// A Stornierung holds the order back from the field until it is answered; a
/// refused one gives it back, and a confirmed one ends it. The notices reach
/// the queue in any order and more than once.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_stornierung_holds_the_order_back_until_it_is_answered() {
    let (pool, _pg) = setup().await;
    let mut req = order(Some(prozess()));
    req.ausfuehrung_am = Some(date!(2020 - 01 - 01));
    let process: Uuid = req.process_id.as_deref().unwrap().parse().unwrap();
    let id = feldauftrag(&pool, &req).await;
    let due = || async {
        liste(
            &pool,
            TENANT,
            &pg::Auswahl {
                due: true,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .len()
    };
    let first = time::macros::datetime!(2026-12-01 09:00 UTC);
    let answer = |withdrawn, code, at| {
        pg::record_stornierungsantwort(&pool, TENANT, process, withdrawn, Some(code), at)
    };
    let hour = time::Duration::HOUR;

    assert_eq!(
        answer(false, "A04", first + hour).await.unwrap(),
        pg::Vermerkt::KeinAuftrag,
        "an answer ahead of its Stornierung is delivered again later"
    );
    let received = |at| pg::record_stornierung(&pool, TENANT, process, at);
    assert_eq!(received(first).await.unwrap(), pg::Vermerkt::Neu);
    assert_eq!(received(first).await.unwrap(), pg::Vermerkt::Bekannt);
    assert_eq!(due().await, 0, "held back");
    assert_eq!(
        stand(&pool, id)
            .await
            .storno_faellig_at
            .map(time::OffsetDateTime::unix_timestamp),
        mako_fristen::antwort::antwort_deadline(39_000, first)
            .map(time::OffsetDateTime::unix_timestamp)
    );
    assert_eq!(
        pg::stats_pg(&pool, TENANT).await.unwrap().stornierung_offen,
        1
    );

    assert_eq!(
        answer(false, "A04", first + hour).await.unwrap(),
        pg::Vermerkt::Neu
    );
    assert_eq!(
        received(first).await.unwrap(),
        pg::Vermerkt::Bekannt,
        "the answered Stornierung delivered again does not reopen"
    );
    assert_eq!(due().await, 1, "refused: field work again");

    assert_eq!(received(first + 2 * hour).await.unwrap(), pg::Vermerkt::Neu);
    assert_eq!(due().await, 0);
    assert_eq!(
        answer(true, "A03", first + 3 * hour).await.unwrap(),
        pg::Vermerkt::Neu
    );
    let row = stand(&pool, id).await;
    assert_eq!(row.status, OrderStatus::Cancelled);
    assert_eq!(row.storno_code.as_deref(), Some("A03"));
    assert_eq!(announced(&pool, mako_events::sperr::STORNIERT, id).await, 1);
    assert_eq!(
        announced(&pool, mako_events::sperr::STORNIERUNG_EINGEGANGEN, id).await,
        2
    );
}

/// A Gas order reports through the Gas command under the Gas trees, and an
/// MSB's refusal ends a Sperrung with `Z32` and without a visit.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_gas_order_reports_the_msbs_refusal_through_the_gas_command() {
    let (pool, _pg) = setup().await;
    let mut req = order(Some(prozess()));
    req.sparte = Sparte::Gas;
    let id = feldauftrag(&pool, &req).await;
    let refused = |code| pg::Outcome::Failed {
        reason: "MSB: Zähler nicht zugänglich",
        pruefschritt_code: Some(code),
        endgueltig: false,
        msb_refused: true,
        responsible: None,
        bisherige_versuche: None,
    };
    assert_eq!(
        pg::report_outcome(&pool, id, TENANT, &refused("A04"))
            .await
            .unwrap(),
        pg::Reported::InvalidStatusCode,
        "A04 is a failed visit, not an MSB's refusal"
    );
    assert_eq!(
        pg::report_outcome(&pool, id, TENANT, &refused("A01"))
            .await
            .unwrap(),
        pg::Reported::Recorded {
            iftsta_queued: true
        }
    );
    let row = stand(&pool, id).await;
    assert_eq!(row.status, OrderStatus::Failed);
    assert_eq!(row.sperrversuche, 0, "nobody went");
    let (command, status): (String, String) = sqlx::query_as(
        "SELECT envelope->'body'->>'command', envelope->'body'->'payload'->'ergebnis'->>'status'
           FROM event_outbox WHERE event_id = $1",
    )
    .bind(pg::iftsta_key(id))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        command,
        mako_markt::commands::GELI_SPERRUNG_AUSFUEHRUNG_MELDEN
    );
    assert_eq!(status, "refused");
    let iftsta: String = sqlx::query_scalar(
        "SELECT envelope->'data'->>'iftsta_code' FROM event_outbox WHERE ce_type = $1",
    )
    .bind(mako_events::sperr::FEHLGESCHLAGEN)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(iftsta, "Z32");
}

/// An outcome reported at makod directly closes the order here, so no
/// technician is sent for work that is done. The notice of a report given here
/// stamps its delivery and announces nothing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_outcome_reported_at_makod_closes_the_order() {
    let (pool, _pg) = setup().await;
    let at = time::macros::datetime!(2026-12-01 09:00 UTC);
    let ours = order(Some(prozess()));
    let id = feldauftrag(&pool, &ours).await;
    let eigene = pg::Outcome::Executed {
        at,
        note: Some("Plombe 4711"),
        pruefschritt_code: Some("A07"),
    };
    pg::report_outcome(&pool, id, TENANT, &eigene)
        .await
        .unwrap();
    let melden = |req: &CreateOrderRequest, completed_at| {
        let pool = pool.clone();
        let process = req.process_id.as_deref().unwrap().parse().unwrap();
        async move {
            pg::record_meldung(&pool, TENANT, process, completed_at)
                .await
                .unwrap()
        }
    };
    for _ in 0..2 {
        assert_eq!(melden(&ours, Some(at)).await, pg::Vermerkt::Bekannt);
    }
    let row = stand(&pool, id).await;
    assert!(row.iftsta_dispatched_at.is_some(), "makod has the report");
    assert_eq!(row.execution_note.as_deref(), Some("Plombe 4711"));
    assert_eq!(row.pruefschritt_code.as_deref(), Some("A07"));
    assert_eq!(
        announced(&pool, mako_events::sperr::AUSGEFUEHRT, id).await,
        1
    );

    for (completed_at, status) in [
        (Some(at), OrderStatus::Executed),
        (None, OrderStatus::Failed),
    ] {
        let theirs = order(Some(prozess()));
        let id = feldauftrag(&pool, &theirs).await;
        assert_eq!(melden(&theirs, completed_at).await, pg::Vermerkt::Neu);
        let row = stand(&pool, id).await;
        assert_eq!((row.status, row.executed_at), (status, completed_at));
        assert!(row.iftsta_dispatched_at.is_some(), "nothing is owed here");
    }
}

/// A report makod refused for good is corrected at makod directly. The order
/// takes over what the Lieferant was told and waits for nothing: kept on the
/// refused report, it counts as overdue for ever.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_correction_at_makod_settles_a_report_it_refused() {
    let (pool, _pg) = setup().await;
    let at = time::macros::datetime!(2026-12-01 09:00 UTC);
    for (completed_at, status, ce_type) in [
        (
            Some(at),
            OrderStatus::Executed,
            mako_events::sperr::AUSGEFUEHRT,
        ),
        (
            None,
            OrderStatus::Failed,
            mako_events::sperr::FEHLGESCHLAGEN,
        ),
    ] {
        let req = order(Some(prozess()));
        let process: Uuid = req.process_id.as_deref().unwrap().parse().unwrap();
        let id = feldauftrag(&pool, &req).await;
        pg::report_outcome(&pool, id, TENANT, &executed())
            .await
            .unwrap();
        let vorher = announced(&pool, ce_type, id).await;
        assert_eq!(
            pg::record_meldung(&pool, TENANT, process, completed_at)
                .await
                .unwrap(),
            pg::Vermerkt::Neu
        );
        let row = stand(&pool, id).await;
        assert_eq!((row.status, row.executed_at), (status, completed_at));
        assert!(row.iftsta_dispatched_at.is_some());
        assert_eq!(row.schritt, None, "nothing waits any more");
        assert_eq!(announced(&pool, ce_type, id).await, vorher + 1);
        assert_eq!(
            pg::record_meldung(&pool, TENANT, process, None)
                .await
                .unwrap(),
            pg::Vermerkt::Bekannt,
            "settled once"
        );
        assert_eq!(stand(&pool, id).await.status, status);
    }
}

/// makod refuses an act dated before the order it carries out, so the report
/// is refused here while it can still be corrected.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_execution_before_the_order_is_refused_and_records_nothing() {
    let (pool, _pg) = setup().await;
    let beauftragt_at = time::macros::datetime!(2026-08-10 08:00 UTC);
    let mut req = order(Some(prozess()));
    req.beauftragt_at = Some(beauftragt_at);
    let id = feldauftrag(&pool, &req).await;
    let am = |at| pg::Outcome::Executed {
        at,
        note: None,
        pruefschritt_code: Some("A07"),
    };
    assert_eq!(
        pg::report_outcome(
            &pool,
            id,
            TENANT,
            &am(beauftragt_at - time::Duration::MINUTE)
        )
        .await
        .unwrap(),
        pg::Reported::VorDemAuftrag { beauftragt_at }
    );
    let row = stand(&pool, id).await;
    assert_eq!(row.status, OrderStatus::Pending);
    assert_eq!(row.beauftragt_at, Some(beauftragt_at));
    assert_eq!(
        announced(&pool, mako_events::sperr::AUSGEFUEHRT, id).await,
        0
    );
    assert!(matches!(
        pg::report_outcome(&pool, id, TENANT, &am(beauftragt_at))
            .await
            .unwrap(),
        pg::Reported::Recorded { .. }
    ));
}

/// A withdrawal confirmed to the Lieferant while the outcome had not reached
/// makod ends the order: makod takes no outcome for it any more. An execution
/// is kept beside the withdrawal and announced for a person.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_withdrawal_overtakes_an_outcome_makod_has_not_taken() {
    let (pool, _pg) = setup().await;
    let eingang = time::macros::datetime!(2026-12-01 09:00 UTC);
    let gescheitert = || pg::Outcome::Failed {
        reason: "Zutritt verweigert",
        pruefschritt_code: Some("A04"),
        endgueltig: true,
        msb_refused: false,
        responsible: None,
        bisherige_versuche: None,
    };
    // Whether the outcome reached makod, and whether it is an execution.
    for (zugestellt, ausgefuehrt) in [(false, true), (false, false), (true, false)] {
        let req = order(Some(prozess()));
        let process: Uuid = req.process_id.as_deref().unwrap().parse().unwrap();
        let id = feldauftrag(&pool, &req).await;
        pg::record_stornierung(&pool, TENANT, process, eingang)
            .await
            .unwrap();
        let outcome = if ausgefuehrt {
            executed()
        } else {
            gescheitert()
        };
        pg::report_outcome(&pool, id, TENANT, &outcome)
            .await
            .unwrap();
        if zugestellt {
            pg::record_meldung(&pool, TENANT, process, None)
                .await
                .unwrap();
        }
        assert_eq!(
            pg::record_stornierungsantwort(
                &pool,
                TENANT,
                process,
                true,
                Some("A03"),
                eingang + time::Duration::HOUR
            )
            .await
            .unwrap(),
            pg::Vermerkt::Neu
        );
        let row = stand(&pool, id).await;
        let nach_storno = i64::from(ausgefuehrt);
        assert_eq!(row.executed_at.is_some(), ausgefuehrt);
        assert_eq!(
            announced(&pool, mako_events::sperr::AUSFUEHRUNG_NACH_STORNO, id).await,
            nach_storno
        );
        if zugestellt {
            assert_eq!(row.status, OrderStatus::Failed, "the Lieferant has it");
        } else {
            assert_eq!(row.status, OrderStatus::Cancelled);
            assert_eq!(row.schritt, None, "no report is owed");
            assert_eq!(announced(&pool, mako_events::sperr::STORNIERT, id).await, 1);
        }
    }
}

/// The Lieferant's order is not an operator's to withdraw: withdrawn here
/// alone, it leaves the Lieferant's process waiting.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_lieferants_order_is_not_cancelled_by_an_operator() {
    let (pool, _pg) = setup().await;
    let id = feldauftrag(&pool, &order(Some(prozess()))).await;
    let mut conn = pool.acquire().await.unwrap();
    assert!(matches!(
        pg::cancel_order_pg(&mut conn, id, TENANT).await.unwrap(),
        pg::Cancelled::MarktAuftrag
    ));
    assert_eq!(stand(&pool, id).await.status, OrderStatus::Pending);
}

/// The queue is worked from the top: what is due first, whatever step it waits
/// for, and an order that is over last. Sorted by the execution date instead, an
/// answer due tomorrow stands below a visit due next week.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_queue_puts_the_earliest_next_step_first() {
    use processd::sperr::model::Schritt;
    let (pool, _pg) = setup().await;

    let mut fern = order(Some(prozess()));
    fern.ausfuehrung_am = Some(date!(2099 - 01 - 05));
    let feld = feldauftrag(&pool, &fern).await;
    let unbeantwortet = pg::create_order_pg(&pool, TENANT, &fern_neu())
        .await
        .unwrap()
        .unwrap();
    let mut gestoppt = fern_neu();
    gestoppt.malo_id = "41203768152".to_owned();
    let storno = feldauftrag(&pool, &gestoppt).await;
    pg::record_stornierung(
        &pool,
        TENANT,
        gestoppt.process_id.as_deref().unwrap().parse().unwrap(),
        // Before the unanswered order arrived, so its answer is due earlier.
        time::OffsetDateTime::now_utc() - time::Duration::days(14),
    )
    .await
    .unwrap();
    // An Entsperrauftrag names no day, so it follows what does.
    let mut ohne_tag = order(Some(prozess()));
    ohne_tag.order_type = OrderType::Entsperrung;
    ohne_tag.ausfuehrung_am = None;
    ohne_tag.arbeitszeit = Some(Arbeitszeit::Innerhalb);
    let entsperrung = feldauftrag(&pool, &ohne_tag).await;
    let eigener = pg::create_order_pg(&pool, TENANT, &order(None))
        .await
        .unwrap()
        .unwrap();
    pg::report_outcome(
        &pool,
        eigener,
        TENANT,
        &pg::Outcome::Executed {
            at: time::OffsetDateTime::now_utc(),
            note: None,
            pruefschritt_code: None,
        },
    )
    .await
    .unwrap();

    let alle = liste(&pool, TENANT, &pg::Auswahl::default()).await.unwrap();
    let reihe: Vec<_> = alle.iter().map(|o| (o.id.clone(), o.schritt)).collect();
    assert_eq!(
        reihe,
        [
            (storno.to_string(), Some(Schritt::Stornierung)),
            (unbeantwortet.to_string(), Some(Schritt::Antwort)),
            (feld.to_string(), Some(Schritt::Ausfuehrung)),
            (entsperrung.to_string(), Some(Schritt::Ausfuehrung)),
            (eigener.to_string(), None),
        ]
    );
    // A Frist stated as a day runs to its end in Berlin.
    let visit = &alle[2];
    assert_eq!(
        visit.schritt_faellig_at.map(mako_fristen::berlin_date),
        visit.ausfuehrung_faellig_am
    );
    assert_eq!(
        visit
            .schritt_faellig_at
            .map(|t| mako_fristen::berlin_date(t + time::Duration::seconds(1))),
        visit.ausfuehrung_faellig_am.and_then(time::Date::next_day)
    );
    assert_eq!(alle[1].schritt_faellig_at, alle[1].antwort_faellig_at);

    // One step at a time, and a page says when it is not everything.
    let nur = |schritt| pg::Auswahl {
        schritt: Some(schritt),
        ..Default::default()
    };
    let antwort = liste(&pool, TENANT, &nur(Schritt::Antwort)).await.unwrap();
    assert_eq!(antwort.len(), 1);
    let seite = pg::list_orders_pg(&pool, TENANT, &nur(Schritt::Ausfuehrung), 1)
        .await
        .unwrap();
    assert!(seite.saturated && seite.orders.len() == 1);
    let seite = pg::list_orders_pg(&pool, TENANT, &nur(Schritt::Ausfuehrung), 2)
        .await
        .unwrap();
    assert!(!seite.saturated && seite.orders.len() == 2);
}

/// An order of its own process whose visit is far off.
fn fern_neu() -> pg::CreateOrderRequest {
    let mut o = order(Some(prozess()));
    o.ausfuehrung_am = Some(date!(2099 - 01 - 05));
    o
}
