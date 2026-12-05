//! Real-PostgreSQL tests for `invoic_receipts` — the § 147 AO audit trail and
//! the ERP notification it concludes with.
//!
//! Uses testcontainers (self-managing Docker); skipped gracefully when no
//! Docker daemon is reachable.
//!
//! # Why this exists
//!
//! Every statement here is a runtime-checked SQL string against a schema the
//! compiler never sees. Constraint spellings, `INTERVAL` arithmetic and the
//! locking semantics of a pooled query are all things that compile and only a
//! live database can rule on.

use time::OffsetDateTime;
use time::macros::datetime;
use uuid::Uuid;

use invoicd::pg::ReceiptRow;
use invoicd::pg::receipts::{dispatch_target, upsert_receipt};

/// Container guard the test holds until it ends — dropping it removes the
/// container (no leak, no external reaper).
type PgContainer = testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>;

const TENANT: &str = "9900111000002";

async fn pg_pool() -> Option<(sqlx::PgPool, PgContainer)> {
    use testcontainers::ImageExt;
    use testcontainers::runners::AsyncRunner;
    use testcontainers_modules::postgres::Postgres;

    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .ok()?;
    let port = container.get_host_port_ipv4(5432).await.ok()?;
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .ok()?;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("apply invoicd schema");
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    mako_service::subscriptions::ensure_schema(&pool)
        .await
        .expect("webhook schema");
    Some((pool, container))
}

fn receipt(process_id: Uuid) -> ReceiptRow {
    ReceiptRow {
        process_id,
        answer: None,
        invoice_ref: "INV-2026-000123".to_owned(),
        rechnungsnummer: Some("R-2026-000123".to_owned()),
        pid: 31002,
        sender_mp_id: "9900357000004".to_owned(),
        receiver_gln: TENANT.to_owned(),
        malo_id: Some("51238696012".to_owned()),
        rechnung: serde_json::json!({ "_typ": "RECHNUNG" }),
        bo4e_version: "v202607.0.0".to_owned(),
        outcome: "Ok".to_owned(),
        findings: serde_json::json!([]),
        pay_by: Some(datetime!(2026-03-01 00:00 UTC)),
        received_at: datetime!(2026-01-31 23:30 UTC),
        checked_at: OffsetDateTime::now_utc(),
        dispatched_at: None,
        tenant: TENANT.to_owned(),
        bestellung_ref: None,
        rechnungstyp: None,
        offen: serde_json::json!([]),
    }
}

macro_rules! pool_or_skip {
    () => {
        match pg_pool().await {
            Some(v) => v,
            None => {
                eprintln!("skipping: no Docker daemon");
                return;
            }
        }
    };
}

/// Two tenants may hold the same `process_id`, and neither write reaches the
/// other's row.
///
/// `process_id` is read from the inbound CloudEvent's `subject`. Keyed
/// globally, one sender's redelivery rewrites the outcome, the findings and the
/// Zahlungsziel of another tenant's Buchungsbeleg — a § 147 AO record altered
/// by a party that never saw it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_process_id_is_unique_per_tenant_and_not_across_them() {
    let (pool, _guard) = pool_or_skip!();
    const OTHER: &str = "9900357000004";

    let id = Uuid::new_v4();
    upsert_receipt(&pool, &receipt(id))
        .await
        .expect("the first tenant stores its receipt");

    let mut foreign = receipt(id);
    foreign.tenant = OTHER.to_owned();
    foreign.outcome = "Dispute".to_owned();
    upsert_receipt(&pool, &foreign)
        .await
        .expect("the same process id under another tenant is its own row");

    let outcomes: Vec<(String, String)> =
        sqlx::query_as("SELECT tenant, outcome FROM invoic_receipts WHERE process_id = $1")
            .bind(id)
            .fetch_all(&pool)
            .await
            .expect("read both rows back");
    assert_eq!(outcomes.len(), 2, "one row per tenant");
    assert_eq!(
        outcomes
            .iter()
            .find(|(t, _)| t == TENANT)
            .map(|(_, o)| o.as_str()),
        Some("Ok"),
        "the second tenant's write reached the first tenant's receipt"
    );

    // Within one tenant the pair is still unique: a redelivery updates.
    let mut again = receipt(id);
    again.outcome = "Warn".to_owned();
    upsert_receipt(&pool, &again)
        .await
        .expect("a redelivery is an update");
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM invoic_receipts WHERE process_id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("count");
    assert_eq!(rows, 2, "a redelivery must not add a row");
}

/// A redelivery refreshes the check result and never loses the MaLo.
///
/// `malo_id` is genuinely absent from some payloads — it is read from the
/// Rechnung when present and from the event otherwise — so the upsert
/// `COALESCE`s it rather than taking `EXCLUDED`. Overwriting it with `NULL`
/// would drop the row out of `GET /api/v1/zahlungsstatus/{malo_id}`, which is
/// the only view that answers "has this delivery point's invoice been paid".
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_redelivery_refreshes_the_check_and_keeps_the_malo() {
    let (pool, _guard) = pool_or_skip!();

    let id = Uuid::new_v4();
    upsert_receipt(&pool, &receipt(id))
        .await
        .expect("first delivery");

    let mut different = receipt(id);
    different.sender_mp_id.clone_from(&different.receiver_gln);
    assert!(upsert_receipt(&pool, &different).await.is_err());
    different = receipt(id);
    different.rechnung["unexpected_document"] = serde_json::json!(true);
    assert!(upsert_receipt(&pool, &different).await.is_err());

    let mut second = receipt(id);
    second.malo_id = None;
    second.outcome = "Warn".to_owned();
    second.findings = serde_json::json!([{ "kind": "TariffDeviation" }]);
    upsert_receipt(&pool, &second).await.expect("redelivery");

    let (invoice_ref, malo_id, outcome, findings): (
        Option<String>,
        Option<String>,
        String,
        serde_json::Value,
    ) = sqlx::query_as(
        "SELECT invoice_ref, malo_id, outcome, findings FROM invoic_receipts WHERE process_id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("read back");

    assert_eq!(invoice_ref.as_deref(), Some("INV-2026-000123"));
    assert_eq!(malo_id.as_deref(), Some("51238696012"), "the MaLo survives");
    assert_eq!(outcome, "Warn", "the fresh check result does replace");
    assert_eq!(
        findings.as_array().map(Vec::len),
        Some(1),
        "and so do the findings"
    );
}

/// A re-dispatch reads the routing key and the answering PID from the receipt.
/// Sending `process_id` in the message reference's place reached no workflow.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_redispatch_finds_the_message_reference_and_pid() {
    let (pool, _guard) = pool_or_skip!();

    let process_id = Uuid::new_v4();
    upsert_receipt(&pool, &receipt(process_id))
        .await
        .expect("persist");
    let id: Uuid = sqlx::query_scalar("SELECT id FROM invoic_receipts WHERE process_id = $1")
        .bind(process_id)
        .fetch_one(&pool)
        .await
        .expect("read id");

    let target = dispatch_target(&pool, id, TENANT)
        .await
        .expect("query")
        .expect("found");
    assert_eq!(target.process_id, process_id);
    assert_eq!(target.invoice_ref.as_deref(), Some("INV-2026-000123"));
    assert_eq!(target.pid, 31002);
    assert!(!target.already_dispatched);
    assert!(
        target.antwort.is_none(),
        "nothing recorded before the check answered"
    );

    // The answer is recorded before it is sent, and a re-dispatch reads back
    // exactly it — the Antwortcode and the German Ablehnungsgrund included.
    let antwort = serde_json::json!({
        "invoice_ref": "INV-2026-000123",
        "antwort_code": "A70",
        "antwort_codeliste": "E_0406",
        "ablehnungsgrund": "Position 1 (Arbeitspreis): Einzelpreis 0,31200 EUR/kWh.",
    });
    let mut recorded = receipt(process_id);
    recorded.answer = Some(antwort.clone());
    recorded.findings = serde_json::json!(["original evidence"]);
    upsert_receipt(&pool, &recorded).await.unwrap();
    let mut competing = receipt(process_id);
    competing.answer = Some(serde_json::json!({"different": true}));
    competing.findings = serde_json::json!(["competing evidence"]);
    assert!(upsert_receipt(&pool, &competing).await.is_err());
    competing.answer.clone_from(&recorded.answer);
    assert!(upsert_receipt(&pool, &competing).await.is_err());
    invoicd::pg::receipts::mark_dispatched(&pool, TENANT, process_id, 1, OffsetDateTime::now_utc())
        .await
        .unwrap();
    competing.outcome = "Dispute".to_owned();
    assert!(upsert_receipt(&pool, &competing).await.is_err());
    let sent = dispatch_target(&pool, id, TENANT).await.unwrap().unwrap();
    assert!(sent.already_dispatched);
    assert_eq!(sent.outcome, "Ok");
    assert_eq!(sent.antwort, Some(antwort));
    let findings: serde_json::Value =
        sqlx::query_scalar("SELECT findings FROM invoic_receipts WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(findings, recorded.findings);

    let contested_id = Uuid::new_v4();
    let mut left = receipt(contested_id);
    let mut right = receipt(contested_id);
    left.answer = Some(serde_json::json!({"decision": "left"}));
    right.answer = Some(serde_json::json!({"decision": "right"}));
    left.findings = serde_json::json!(["left"]);
    right.findings = serde_json::json!(["right"]);
    let (a, b) = tokio::join!(upsert_receipt(&pool, &left), upsert_receipt(&pool, &right));
    assert_ne!(a.is_ok(), b.is_ok());
    let winner = if a.is_ok() { left } else { right };
    let pair: (serde_json::Value, serde_json::Value) = sqlx::query_as(
        "SELECT findings, antwort FROM invoic_receipts WHERE tenant=$1 AND process_id=$2",
    )
    .bind(TENANT)
    .bind(contested_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pair.0, winner.findings);
    assert_eq!(Some(pair.1), winner.answer);
    upsert_receipt(&pool, &winner)
        .await
        .expect("identical retry");

    // Another tenant's id is not visible, whatever the row id.
    assert!(
        dispatch_target(&pool, id, "9900999000009")
            .await
            .expect("query")
            .is_none()
    );
}

/// A Storno can refer only to an answer sent between the same market parties.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_storno_uses_its_parties_dispatched_original_answer() {
    let (pool, _guard) = pool_or_skip!();
    let mut row = receipt(Uuid::new_v4());
    let sender = row.sender_mp_id.clone();
    let receiver = row.receiver_gln.clone();
    let number = row.rechnungsnummer.clone().unwrap();
    upsert_receipt(&pool, &row).await.unwrap();
    let lookup = || invoicd::pg::receipt_outcome(&pool, TENANT, &sender, &receiver, &number);
    assert!(
        lookup().await.unwrap().is_none(),
        "a receipt with no dispatched answer"
    );
    row.process_id = Uuid::new_v4();
    row.dispatched_at = Some(datetime!(2026-04-01 12:00 UTC));
    row.sender_mp_id = "9900077000006".into();
    upsert_receipt(&pool, &row).await.unwrap();
    row.process_id = Uuid::new_v4();
    row.sender_mp_id.clone_from(&sender);
    row.receiver_gln = "9900077000006".into();
    upsert_receipt(&pool, &row).await.unwrap();
    assert!(
        lookup().await.unwrap().is_none(),
        "a different sender or receiver"
    );
    row.process_id = Uuid::new_v4();
    row.receiver_gln.clone_from(&receiver);
    row.outcome = "Dispute".into();
    upsert_receipt(&pool, &row).await.unwrap();
    assert_eq!(lookup().await.unwrap().as_deref(), Some("Dispute"));
}

/// A dispute resolution has its time and its decider or neither — a
/// `Resolved` outcome without them loses when, and by whom, it was closed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_resolution_cannot_be_recorded_without_its_timestamp() {
    let (pool, _guard) = pool_or_skip!();

    let id = Uuid::new_v4();
    let mut row = receipt(id);
    row.outcome = "Resolved".to_owned();
    assert!(
        upsert_receipt(&pool, &row).await.is_err(),
        "'Resolved' without dispute_resolved_at must be refused"
    );

    // The write path that sets both together is accepted.
    row.outcome = "Dispute".to_owned();
    upsert_receipt(&pool, &row).await.expect("persist dispute");
    let receipt_id: Uuid =
        sqlx::query_scalar("SELECT id FROM invoic_receipts WHERE process_id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("read id");
    assert!(
        invoicd::pg::receipts::resolve_dispute(
            &pool,
            receipt_id,
            TENANT,
            "anna.sachbearbeiterin",
            Some("NB korrigiert")
        )
        .await
        .expect("resolve"),
        "the resolution path sets outcome, timestamp and decider together"
    );
    let by: Option<String> =
        sqlx::query_scalar("SELECT dispute_resolved_by FROM invoic_receipts WHERE id = $1")
            .bind(receipt_id)
            .fetch_one(&pool)
            .await
            .expect("read decider");
    assert_eq!(by.as_deref(), Some("anna.sachbearbeiterin"));

    // A resolution with no decider is refused by the table itself.
    let unattributed =
        sqlx::query("UPDATE invoic_receipts SET dispute_resolved_by = NULL WHERE id = $1")
            .bind(receipt_id)
            .execute(&pool)
            .await;
    assert!(
        unattributed.is_err(),
        "a 'Resolved' row without its decider must be refused"
    );
}

/// The receipt event commits with the receipt's conclusion and survives an ERP
/// outage: the ERP — the webhook endpoint `default` — is owed it while it
/// refuses, and receives it once when it returns.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_receipt_event_survives_an_erp_outage_and_is_delivered_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let (pool, _guard) = pool_or_skip!();
    let id = Uuid::new_v4();
    upsert_receipt(&pool, &receipt(id)).await.expect("persist");
    let ce = mako_service::CloudEvent::new(
        mako_service::source("invoicd", TENANT),
        mako_events::invoic::RECEIPT_SETTLED,
        id.to_string(),
        serde_json::json!({ "process_id": id.to_string(), "dispatched": true }),
    );
    invoicd::pg::receipts::conclude(&pool, TENANT, id, 1, Some(OffsetDateTime::now_utc()), &ce)
        .await
        .expect("conclude");

    let replay = ce.clone().with_id(Uuid::new_v4().to_string());
    invoicd::pg::receipts::conclude(
        &pool,
        TENANT,
        id,
        1,
        Some(OffsetDateTime::now_utc()),
        &replay,
    )
    .await
    .expect("repeated conclusion");
    invoicd::pg::receipts::conclude(&pool, TENANT, id, 1, None, &replay)
        .await
        .expect("a late failed attempt cannot announce an outstanding answer");

    // The ERP answers 503 until it is back up.
    let up = Arc::new(AtomicBool::new(false));
    let accepted = Arc::new(AtomicUsize::new(0));
    let (up_in, accepted_in) = (Arc::clone(&up), Arc::clone(&accepted));
    let app = axum::Router::new().route(
        "/erp",
        axum::routing::post(move || {
            let (up, accepted) = (Arc::clone(&up_in), Arc::clone(&accepted_in));
            async move {
                if up.load(Ordering::SeqCst) {
                    accepted.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::OK
                } else {
                    axum::http::StatusCode::SERVICE_UNAVAILABLE
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/erp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let subs = invoicd::server::subscriptions(
        pool.clone(),
        TENANT,
        mako_service::subscriptions::SubscriptionsConfig::default(),
        Some(url),
        None,
    )
    .with_policy(mako_service::outbox::OutboxConfig {
        lease: std::time::Duration::ZERO,
        backoff: vec![std::time::Duration::ZERO],
        ..Default::default()
    });
    subs.sync_config().await.expect("the default endpoint");
    assert_eq!(subs.fan_out_once().await.expect("fan out"), 1);

    subs.deliver_once().await.expect("attempt while down");
    let owed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_deliveries
          WHERE ce_type = $1 AND delivered_at IS NULL AND dead_lettered_at IS NULL",
    )
    .bind(mako_events::invoic::RECEIPT_SETTLED)
    .fetch_one(&pool)
    .await
    .expect("the delivery is on record");
    assert_eq!(owed, 1, "the event survives the outage");

    up.store(true, Ordering::SeqCst);
    subs.deliver_once().await.expect("attempt once up");
    subs.deliver_once().await.expect("nothing left");
    assert_eq!(accepted.load(Ordering::SeqCst), 1, "delivered exactly once");
}

/// A receipt past its Zahlungsziel is announced once: its event and its stamp
/// commit together, and a second pass finds nothing left to announce.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_overdue_receipt_is_announced_once_with_its_event() {
    let (pool, _guard) = pool_or_skip!();
    let id = Uuid::new_v4();
    upsert_receipt(&pool, &receipt(id)).await.expect("persist");
    let settled = mako_service::CloudEvent::new(
        mako_service::source("invoicd", TENANT),
        mako_events::invoic::RECEIPT_SETTLED,
        id.to_string(),
        serde_json::json!({ "process_id": id.to_string(), "dispatched": true }),
    );
    invoicd::pg::receipts::conclude(
        &pool,
        TENANT,
        id,
        1,
        Some(OffsetDateTime::now_utc()),
        &settled,
    )
    .await
    .expect("conclude");

    let first = invoicd::payment_overdue::check_and_enqueue(&pool, TENANT)
        .await
        .expect("first pass");
    let second = invoicd::payment_overdue::check_and_enqueue(&pool, TENANT)
        .await
        .expect("second pass");
    assert_eq!((first, second), (1, 0));
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE ce_type = $1")
        .bind(mako_events::invoic::PAYMENT_OVERDUE)
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(events, 1, "one event per announcement");
}

// ── What a person states for the Prüfschritte no INVOIC answers ──────────────

use invoicd::pg::feststellungen::{
    Feststellungen, Leistungsnachweis, feststellen, feststellungen_of, gehalten_fuer_bestellung,
    leistung_erbracht, record_leistungsnachweis,
};
use time::macros::date;

fn nachweis(von: time::Date, bis: time::Date, erbracht: bool) -> Leistungsnachweis {
    Leistungsnachweis {
        rechnungssteller_mp_id: "9900357000004".to_owned(),
        bestellung_ref: "ORDERS-17007-1".to_owned(),
        artikel_id: "9990001100002".to_owned(),
        von,
        bis,
        erbracht,
        nachweis: "Werte für März per MSCONS 13027 erhalten".to_owned(),
    }
}

/// Prüfschritt 310 reads the Leistungsnachweise covering the position's
/// period: a covering one answers, an uncovered period stays unknown, and two
/// covering ones that disagree answer neither way.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_leistungsnachweis_answers_the_positions_it_covers() {
    let (pool, _pg) = pool_or_skip!();
    record_leistungsnachweis(
        &pool,
        TENANT,
        &nachweis(date!(2026 - 03 - 01), date!(2026 - 03 - 31), true),
        "op",
    )
    .await
    .unwrap();
    let frage = |von, bis| {
        leistung_erbracht(
            &pool,
            TENANT,
            "9900357000004",
            "ORDERS-17007-1",
            "9990001100002",
            von,
            bis,
        )
    };
    assert_eq!(
        frage(date!(2026 - 03 - 01), date!(2026 - 03 - 31))
            .await
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        frage(date!(2026 - 03 - 10), date!(2026 - 03 - 10))
            .await
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        frage(date!(2026 - 03 - 15), date!(2026 - 04 - 15))
            .await
            .unwrap(),
        None
    );
    record_leistungsnachweis(
        &pool,
        TENANT,
        &nachweis(date!(2026 - 03 - 10), date!(2026 - 03 - 20), false),
        "op",
    )
    .await
    .unwrap();
    assert_eq!(
        frage(date!(2026 - 03 - 12), date!(2026 - 03 - 12))
            .await
            .unwrap(),
        None,
        "a contradiction answers neither way"
    );
    assert!(
        record_leistungsnachweis(
            &pool,
            TENANT,
            &Leistungsnachweis {
                nachweis: " ".to_owned(),
                ..nachweis(date!(2026 - 05 - 01), date!(2026 - 05 - 31), true)
            },
            "op"
        )
        .await
        .is_err(),
        "a statement rests on something"
    );
}

/// Statements land on a held receipt only, merge over earlier ones, and the
/// receipt is found again for the order a Leistungsnachweis names.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn statements_land_on_a_held_receipt_only() {
    let (pool, _pg) = pool_or_skip!();
    let process_id = Uuid::new_v4();
    let mut row = receipt(process_id);
    row.pid = 31009;
    row.outcome = "Offen".to_owned();
    row.bestellung_ref = Some("ORDERS-17007-1".to_owned());
    upsert_receipt(&pool, &row).await.unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM invoic_receipts WHERE process_id = $1")
        .bind(process_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    let mut erste = Feststellungen::default();
    erste.leistung_erbracht.insert(1, false);
    erste.preis_wie_angebot.insert(1, true);
    assert!(
        feststellen(
            &pool,
            TENANT,
            id,
            &erste,
            "geprüft",
            "op",
            OffsetDateTime::now_utc()
        )
        .await
        .unwrap()
    );
    let mut zweite = Feststellungen::default();
    zweite.leistung_erbracht.insert(1, true);
    assert!(
        feststellen(
            &pool,
            TENANT,
            id,
            &zweite,
            "Nachweis nachgereicht",
            "op",
            OffsetDateTime::now_utc()
        )
        .await
        .unwrap()
    );
    let f = feststellungen_of(&pool, TENANT, process_id).await.unwrap();
    assert_eq!(
        f.leistung_erbracht.get(&1),
        Some(&true),
        "the later statement wins"
    );
    assert_eq!(
        f.preis_wie_angebot.get(&1),
        Some(&true),
        "the earlier one stays"
    );

    let gehalten = gehalten_fuer_bestellung(&pool, TENANT, "9900357000004", "ORDERS-17007-1")
        .await
        .unwrap();
    assert_eq!(gehalten.len(), 1);
    assert_eq!(gehalten[0].data["bestellung_ref"], "ORDERS-17007-1");

    row.outcome = "Ok".to_owned();
    upsert_receipt(&pool, &row).await.unwrap();
    assert!(
        !feststellen(
            &pool,
            TENANT,
            id,
            &zweite,
            "zu spät",
            "op",
            OffsetDateTime::now_utc()
        )
        .await
        .unwrap(),
        "a decided receipt takes no statement"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_invoice_scrape_reads_its_tenant_and_fails_if_the_store_is_unavailable() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt as _;

    let (pool, _guard) = pool_or_skip!();
    let mut cfg = super::startup::config().await;
    cfg.identity.tenant = TENANT.to_owned();
    let app = mako_service::build_for_test_on::<invoicd::server::Invoicd>(cfg, pool.clone())
        .await
        .expect("build invoice service");
    let own = receipt(Uuid::new_v4());
    let mut other = receipt(Uuid::new_v4());
    other.tenant = "another-operator".to_owned();
    for row in [own, other] {
        upsert_receipt(&pool, &row).await.expect("persist receipt");
    }
    let scrape = || {
        Request::get("/invoicd/metrics")
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(scrape()).await.unwrap();
    assert_eq!(response.status(), 200);
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(
        text.lines()
            .any(|line| line == r#"mako_invoice_receipts{service="invoicd"} 1"#),
        "{text}"
    );

    pool.close().await;
    let response = app.oneshot(scrape()).await.unwrap();
    assert_eq!(response.status(), 500);
}
