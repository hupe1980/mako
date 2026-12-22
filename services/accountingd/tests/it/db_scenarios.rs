//! Ledger and satellite scenarios run against one disposable PostgreSQL database per test.

use accountingd::ledger::{PgLedger, PostEntry};
use accountingd::pg;
use mako_test_support::postgres::postgres;
use sqlx::{ConnectOptions as _, PgPool};
use time::macros::date;
use uuid::Uuid;

pub(crate) const TENANT: &str = "accountingd-db-test";

pub(crate) async fn database_time(pool: &PgPool) -> time::OffsetDateTime {
    sqlx::query_scalar("SELECT now()")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Connects the satellite pool (migrated) and the doubleentry ledger.
pub(crate) async fn setup() -> (PgPool, PgLedger, PgContainer) {
    let (pool, container) = postgres(5).await;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("migrate accounting database");
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("initialize event outbox");
    let url = pool.connect_options().to_url_lossy().to_string();
    let ledger = PgLedger::connect(&url, TENANT, mako_fristen::heute())
        .await
        .expect("open accounting ledger");
    (pool, ledger, container)
}

pub(crate) fn uniq(prefix: &str) -> String {
    format!("{prefix}-{}", &Uuid::new_v4().simple().to_string()[..12])
}

/// A realistically shaped MaLo-ID: **11 digits, no separators** (BDEW).
///
/// `uniq("MALO")` produces a hyphenated string, which is fine as an opaque key
/// but wrong for anything that parses the identifier — the free-text payment
/// resolver compares whole normalised tokens, and a real MaLo-ID has nothing to
/// normalise away.
pub(crate) fn uniq_malo() -> String {
    let hex = Uuid::new_v4().simple().to_string();
    let digits: String = hex.chars().filter(char::is_ascii_digit).take(10).collect();
    format!("5{digits:0<10}")
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn reopening_a_previous_ledger_schema_preserves_its_header_and_journal() {
    let (pool, _database) = postgres(5).await;
    let url = pool.connect_options().to_url_lossy().to_string();
    let today = date!(2026 - 11 - 30);
    let ledger = PgLedger::connect(&url, TENANT, today).await.unwrap();
    drop(ledger);
    let schema = || sqlx::query_scalar::<_, String>("SELECT schema_id FROM ledger.meta");
    assert_eq!(schema().fetch_one(&pool).await.unwrap(), "doubleentry/4");
    let journal =
        || sqlx::query_scalar::<_, Vec<u8>>("SELECT bytes FROM ledger.leaves ORDER BY position");
    let before = journal().fetch_all(&pool).await.unwrap();
    assert!(!before.is_empty());
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE ledger.meta DISABLE TRIGGER USER")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE ledger.meta SET schema_id = 'doubleentry/3'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE ledger.meta ENABLE TRIGGER USER")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let error = PgLedger::connect(&url, TENANT, today)
        .await
        .err()
        .expect("previous schema refused");
    let source = std::error::Error::source(&error).expect("ledger store error");
    assert!(source.to_string().contains("doubleentry/3"), "{source}");
    assert_eq!(schema().fetch_one(&pool).await.unwrap(), "doubleentry/3");
    assert_eq!(journal().fetch_all(&pool).await.unwrap(), before);
}

/// Duplicate CloudEvent delivery must book the receivable exactly once — the
/// doubleentry idempotency key makes the redelivery a no-op returning the original.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn duplicate_ce_books_once() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    let ce = uniq("ce");
    let d = date!(2026 - 07 - 01);

    let id1 = pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "RECHNUNG",
        13000,
        &ce,
        Some(&ce),
        None,
        d,
        d,
        Some("Jahresrechnung"),
        None,
    )
    .await
    .unwrap();
    let id2 = pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "RECHNUNG",
        13000,
        &ce,
        Some(&ce),
        None,
        d,
        d,
        Some("Jahresrechnung"),
        None,
    )
    .await
    .unwrap();

    assert_eq!(id1, id2, "redelivery returns the original entry id (no-op)");
    assert_eq!(
        ledger.balance_ct("LF1", &malo).await.unwrap(),
        13000,
        "balance reflects one booking only"
    );
    // The satellite cache agrees.
    let acc = pg::fetch_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(acc.balance_ct, 13000, "balance cache reflects one booking");
}

/// The advance lifecycle over one year through the real ledger: twelve demands
/// raised, twelve payments received, one annual invoice that bills the gross
/// and discharges the advances it deducted.
///
/// The numbers are the point. An advance booked as a *credit* would leave this
/// year at −1 200,00 EUR and have the Jahresabschluss pay that out by pain.001
/// to a customer who owes 100,00 EUR.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_advance_plan_paid_in_full_leaves_only_the_nachzahlung() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    sqlx::query("UPDATE accounts SET abschlag_ct = 10000 WHERE malo_id = $1 AND tenant = $2")
        .bind(&malo)
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    let account = pg::fetch_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap();

    // Twelve Abschlagsforderungen of 100.00 EUR — debits, because an advance is
    // demanded before it is paid.
    for m in 1u8..=12 {
        let periode = date!(2026 - 01 - 01)
            .replace_month(m.try_into().unwrap())
            .unwrap();
        pg::raise_abschlagsforderung(&ledger, &pool, TENANT, &account, periode, periode, periode)
            .await
            .unwrap();
    }
    assert_eq!(
        ledger.balance_ct("LF1", &malo).await.unwrap(),
        120_000,
        "twelve advances demanded and none yet paid is a receivable, not a credit"
    );

    // The register carries the rate each was raised at, and none is deductible
    // yet because none has been received.
    let register = pg::list_abschlag_forderungen(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        date!(2026 - 01 - 01),
        date!(2026 - 12 - 31),
    )
    .await
    .unwrap();
    assert_eq!(register.len(), 12);
    assert!(
        register.iter().all(|a| !a.vereinnahmt()),
        "nothing has been paid yet"
    );
    assert_eq!(register[0].ust_satz, rust_decimal::dec!(0.19));

    // Twelve payments arrive and clear the demands FIFO.
    for m in 1..=12 {
        let d = date!(2026 - 01 - 20)
            .replace_month((m as u8).try_into().unwrap())
            .unwrap();
        pg::post_entry(
            &ledger,
            &pool,
            TENANT,
            &malo,
            "LF1",
            "ZAHLUNG",
            -10_000,
            &format!("pay:{malo}:{m}"),
            None,
            None,
            d,
            d,
            Some("SEPA-Einzug"),
            None,
        )
        .await
        .unwrap();
    }
    assert_eq!(
        ledger.balance_ct("LF1", &malo).await.unwrap(),
        0,
        "the plan is paid up"
    );
    let register = pg::list_abschlag_forderungen(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        date!(2026 - 01 - 01),
        date!(2026 - 12 - 31),
    )
    .await
    .unwrap();
    assert!(
        register.iter().all(pg::AbschlagForderung::deductible),
        "every advance is now received and unabsorbed — deductible under § 14 Abs. 5 Satz 2 UStG"
    );

    // The annual invoice: 1 300,00 EUR gross, deducting the 1 200,00 EUR of
    // advances it settles.
    let ce = uniq("ce");
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "RECHNUNG",
        130_000,
        &ce,
        Some(&ce),
        None,
        date!(2027 - 01 - 15),
        date!(2027 - 01 - 15),
        Some("Jahresrechnung"),
        None,
    )
    .await
    .unwrap();
    pg::verrechne_abschlaege(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        120_000,
        "RE-2027-000001",
        &format!("{ce}:abschlag-verrechnung"),
        date!(2027 - 01 - 15),
    )
    .await
    .unwrap();

    assert_eq!(
        ledger.balance_ct("LF1", &malo).await.unwrap(),
        10_000,
        "1300 gross − 1200 advances discharged = 100.00 Nachzahlung"
    );

    // Every advance is stamped with the invoice that absorbed it, so a second
    // settlement cannot deduct it again.
    let register = pg::list_abschlag_forderungen(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        date!(2026 - 01 - 01),
        date!(2026 - 12 - 31),
    )
    .await
    .unwrap();
    assert!(
        register
            .iter()
            .all(|a| a.verrechnet_mit.as_deref() == Some("RE-2027-000001")),
        "all twelve absorbed by the settling invoice"
    );
    assert!(
        register.iter().all(|a| !a.deductible()),
        "and none of them deductible a second time"
    );

    // The cache matches the authoritative ledger — no drift.
    let rec = pg::reconcile_balance(&ledger, &pool, &malo, "LF1", TENANT, false)
        .await
        .unwrap();
    assert_eq!(rec.recomputed_balance_ct, 10_000);
    assert_eq!(rec.cached_balance_ct, rec.recomputed_balance_ct, "no drift");
    assert!(rec.is_consistent);
}

/// A demanded, unpaid advance is an **open receivable**, so it reaches the
/// § 41f Abs. 3 Verzug and the Mahnwesen. Booked as a credit it would drive
/// `balance_ct` further negative every month, and the dunning worker — which
/// selects on `balance_ct > 0` — would never see the customer at all.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_unpaid_advance_is_in_verzug() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    sqlx::query("UPDATE accounts SET abschlag_ct = 12000 WHERE malo_id = $1 AND tenant = $2")
        .bind(&malo)
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    let account = pg::fetch_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap();

    for m in 1u8..=3 {
        let periode = date!(2026 - 01 - 01)
            .replace_month(m.try_into().unwrap())
            .unwrap();
        pg::raise_abschlagsforderung(&ledger, &pool, TENANT, &account, periode, periode, periode)
            .await
            .unwrap();
    }

    let verzug = pg::compute_verzug_ct(&ledger, &pool, TENANT, &malo, "LF1")
        .await
        .unwrap();
    assert_eq!(
        verzug, 36_000,
        "three unpaid advances of 120.00 are 360.00 of supply debt in Verzug"
    );
    let acct = pg::fetch_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(acct.balance_ct, 36_000, "and the dunning worker can see it");

    // …and the § 41f Abs. 3 gates arm on it: 360.00 clears the Satz-2 floor of
    // 100.00 and is ≥ 2× the 120.00 monthly Abschlag (Satz 1). Three missed
    // advances is the ordinary shape of this case.
    let case_id = pg::create_dunning_case(
        &pool,
        acct.account_id,
        TENANT,
        3,
        verzug,
        date!(2026 - 04 - 01),
    )
    .await
    .unwrap();
    let candidates = pg::list_androhung_candidates(&pool, TENANT, 10_000)
        .await
        .unwrap();
    assert!(
        candidates.iter().any(|c| c.0 == case_id),
        "unpaid advances are supply debt, so the §41f Abs. 3 gates see them"
    );
}

/// A conflicting reuse of an idempotency key (same key, different amount) is
/// refused — never a silent overwrite, never a second entry.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn conflicting_idempotency_key_is_refused() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    let key = uniq("k");
    let d = date!(2026 - 05 - 01);

    pg::post_entry(
        &ledger, &pool, TENANT, &malo, "LF1", "RECHNUNG", 5000, &key, None, None, d, d, None, None,
    )
    .await
    .unwrap();
    let conflict = pg::post_entry(
        &ledger, &pool, TENANT, &malo, "LF1", "RECHNUNG", 9999, &key, None, None, d, d, None, None,
    )
    .await;
    assert!(
        conflict.is_err(),
        "same key, different content must be refused"
    );
    assert_eq!(ledger.balance_ct("LF1", &malo).await.unwrap(), 5000);
}

/// Auto-clearing: paying an invoice in full removes it from the open-item list
/// (a recorded Zahlungszuordnung), and the Summen- und Saldenliste balances.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn payment_clears_invoice_and_trial_balance_balances() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();

    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "RECHNUNG",
        5000,
        &uniq("ce"),
        None,
        None,
        date!(2026 - 06 - 01),
        date!(2026 - 06 - 01),
        Some("Rechnung"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        ledger.open_receivables("LF1", &malo).await.unwrap().len(),
        1,
        "the unpaid invoice is open"
    );

    // Full payment — post_entry auto-clears it against the invoice.
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "ZAHLUNG",
        -5000,
        &uniq("ce"),
        None,
        None,
        date!(2026 - 06 - 10),
        date!(2026 - 06 - 10),
        Some("Zahlung"),
        None,
    )
    .await
    .unwrap();
    assert!(
        ledger
            .open_receivables("LF1", &malo)
            .await
            .unwrap()
            .is_empty(),
        "a fully paid invoice is no longer an open item"
    );

    // The Summen- und Saldenliste balances (every entry is balanced by construction).
    let tb = ledger.trial_balance().await.unwrap();
    let dr: i64 = tb.iter().map(|l| l.debits_ct).sum();
    let cr: i64 = tb.iter().map(|l| l.credits_ct).sum();
    assert_eq!(dr, cr, "Summen- und Saldenliste: Soll = Haben");
}

/// A clearing that never ran must not be able to dun a customer who has paid.
///
/// `post_entry` applies the FIFO clearing on a best-effort basis: a transient
/// failure there is logged rather than failing the money post, which is the
/// right trade — but it leaves a paid invoice at its gross residual, and the
/// Verzug is computed from residuals. The daily dunning run therefore has to
/// re-clear before it re-derives, or it escalates a paid-up household through
/// the Mahnstufen and into the §§ 41f/41g disconnection sequence on a debt that
/// does not exist.
///
/// The reset below stands in for that missed clearing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_daily_run_reclears_a_payment_the_posting_missed() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let account_id = pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();

    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "RECHNUNG",
        5000,
        &uniq("ce"),
        None,
        None,
        date!(2026 - 06 - 01),
        date!(2026 - 06 - 01),
        Some("Rechnung"),
        None,
    )
    .await
    .unwrap();

    // The payment goes straight to the ledger, which books the money without
    // clearing anything — exactly the state `post_entry` leaves behind when its
    // best-effort clearing fails.
    ledger
        .post(&PostEntry::new(
            &malo,
            "LF1",
            "ZAHLUNG",
            -5000,
            uniq("ce"),
            date!(2026 - 06 - 10),
        ))
        .await
        .unwrap();
    pg::refresh_verzug(&ledger, &pool, TENANT, &malo, "LF1")
        .await
        .unwrap();
    assert!(
        !ledger
            .open_receivables("LF1", &malo)
            .await
            .unwrap()
            .is_empty(),
        "the uncleared payment leaves the invoice at its gross residual"
    );

    // An open dunning case is what puts the account in the daily sweep.
    pg::create_dunning_case(&pool, account_id, TENANT, 1, 5000, date!(2026 - 06 - 20))
        .await
        .unwrap();

    pg::refresh_verzug_for_open_cases(&ledger, &pool, TENANT)
        .await
        .unwrap();

    assert!(
        ledger
            .open_receivables("LF1", &malo)
            .await
            .unwrap()
            .is_empty(),
        "the daily run must re-clear the payment, not re-derive the same arrears"
    );
    let verzug: i64 =
        sqlx::query_scalar("SELECT verzug_ct FROM accounts WHERE malo_id = $1 AND tenant = $2")
            .bind(&malo)
            .bind(TENANT)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(verzug, 0, "a paid-up account is not in Verzug");
}

/// Book one entry through the draft path.
async fn book(
    ledger: &PgLedger,
    pool: &PgPool,
    malo: &str,
    kind: &str,
    amount: i64,
    on: time::Date,
) -> anyhow::Result<Uuid> {
    pg::post_entry(
        ledger,
        pool,
        TENANT,
        malo,
        "LF1",
        kind,
        amount,
        &uniq("ce"),
        None,
        None,
        on,
        on,
        None,
        None,
    )
    .await
}

/// Festschreibung (GoBD / § 146 AO): a month can be sealed, the books audit
/// clean, and a booking dated inside a sealed month is then refused and parks.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn sealing_a_period_freezes_it() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    book(
        &ledger,
        &pool,
        &malo,
        "RECHNUNG",
        4200,
        date!(2020 - 01 - 10),
    )
    .await
    .unwrap();

    let sealed = ledger.seal_through("2020-01").await.unwrap();
    assert_eq!(sealed.last().map(|s| s.period.as_str()), Some("2020-01"));
    assert!(ledger.audit().await.is_ok(), "the books audit clean");
    assert_eq!(
        ledger.sealed_through().await.unwrap(),
        Some(date!(2020 - 01 - 31)),
        "the books are closed through the sealed month's last day"
    );

    // Every month up to the seal is closed — 0.8 seals in order, so no gap
    // below the watermark stays bookable.
    for backdated in [date!(2020 - 01 - 15), date!(2019 - 12 - 15)] {
        let refused = book(&ledger, &pool, &malo, "KORREKTUR", 100, backdated).await;
        assert!(refused.is_err(), "{backdated} lies in a sealed month");
    }
    let parked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM booking_drafts WHERE tenant = $1 AND status = 'geparkt' AND code = 301",
    )
    .bind(TENANT)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(parked, 2, "each refused booking parks with 301");

    book(
        &ledger,
        &pool,
        &malo,
        "KORREKTUR",
        100,
        date!(2020 - 02 - 03),
    )
    .await
    .expect("a correction books into an open month after the seal");
}

/// Tamper-evidence: a booked entry is provably included under the head it
/// names, and the proof refuses a head of another size.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn ledger_entry_is_provable() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    let id = book(
        &ledger,
        &pool,
        &malo,
        "RECHNUNG",
        7777,
        date!(2026 - 02 - 01),
    )
    .await
    .unwrap();

    let (leaf, proof, head) = ledger
        .prove_entry(accountingd::ledger::entry_id(id))
        .await
        .unwrap();
    proof
        .verify(&leaf, &head)
        .expect("the entry is committed to by the head");
    let wrong_size = doubleentry::TreeHead {
        size: head.size + 1,
        root: head.root,
    };
    assert!(
        proof.verify(&leaf, &wrong_size).is_err(),
        "a proof must not verify against a head that states a different size"
    );
}

/// § 147 AO / GoBD: a sealed month's **closing balance per customer** is
/// provable against the head alone, and nothing booked later moves it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_sealed_period_proves_the_customer_balance() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    let d = date!(2019 - 06 - 10);
    book(&ledger, &pool, &malo, "RECHNUNG", 9_900, d)
        .await
        .unwrap();
    book(&ledger, &pool, &malo, "ZAHLUNG", -4_000, d)
        .await
        .unwrap();
    // July, booked before June is sealed — the books close in arrears.
    book(
        &ledger,
        &pool,
        &malo,
        "RECHNUNG",
        99_000,
        date!(2019 - 07 - 02),
    )
    .await
    .unwrap();
    ledger.seal_through("2019-06").await.unwrap();

    assert_eq!(
        proven_june(&ledger, &malo).await,
        5_900,
        "9 900 invoiced − 4 000 paid; July's invoice is no part of June"
    );

    // A later booking and a new customer move nothing the seal proves.
    book(
        &ledger,
        &pool,
        &malo,
        "RECHNUNG",
        7_777,
        date!(2026 - 03 - 01),
    )
    .await
    .unwrap();
    let newcomer = uniq_malo();
    pg::upsert_account(&pool, &newcomer, "LF1", TENANT)
        .await
        .unwrap();
    book(
        &ledger,
        &pool,
        &newcomer,
        "RECHNUNG",
        1_234,
        date!(2026 - 03 - 02),
    )
    .await
    .unwrap();
    assert_eq!(proven_june(&ledger, &malo).await, 5_900);

    // The newcomer had no account when June was sealed: the seal cannot speak
    // about them, and no zero-balance proof is manufactured.
    let absent = ledger
        .prove_period_balance("2019-06", "LF1", &newcomer)
        .await
        .expect_err("a customer opened after the seal has no sealed balance");
    assert!(
        matches!(absent, accountingd::ledger::LedgerError::NotFound(_)),
        "{absent}"
    );
}

/// June 2019's proven closing balance of `malo`, verified against the head.
async fn proven_june(ledger: &PgLedger, malo: &str) -> i64 {
    let (proof, head) = ledger
        .prove_period_balance("2019-06", "LF1", malo)
        .await
        .expect("a sealed month proves its balances");
    let proven = proof
        .verify(&head)
        .expect("the proof verifies against the head");
    assert_eq!(
        proven.account.to_string(),
        format!("Kontokorrent:LF1:{malo}")
    );
    i64::try_from(proven.balance.net().to_minor()).unwrap()
}

/// The seal is the store's, not an in-process mirror: it holds across a restart.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_sealed_watermark_survives_a_restart() {
    let (pool, _pg) = postgres(5).await;
    let url = pool.connect_options().to_url_lossy().to_string();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    mako_service::outbox::ensure_schema(&pool).await.unwrap();
    let malo = uniq_malo();
    {
        let ledger = PgLedger::connect(&url, TENANT, date!(2026 - 03 - 01))
            .await
            .unwrap();
        pg::upsert_account(&pool, &malo, "LF1", TENANT)
            .await
            .unwrap();
        book(
            &ledger,
            &pool,
            &malo,
            "RECHNUNG",
            5_000,
            date!(2022 - 05 - 10),
        )
        .await
        .unwrap();
        ledger.seal_through("2022-05").await.unwrap();
    }
    let restarted = PgLedger::connect(&url, TENANT, date!(2026 - 03 - 01))
        .await
        .unwrap();
    assert_eq!(
        restarted.sealed_through().await.unwrap(),
        Some(date!(2022 - 05 - 31))
    );
    assert!(
        book(
            &restarted,
            &pool,
            &malo,
            "KORREKTUR",
            100,
            date!(2022 - 04 - 02)
        )
        .await
        .is_err(),
        "a sealed month stays closed across a restart"
    );
    assert!(restarted.audit().await.is_ok());
}

/// The append-only half of the evidence: an auditor who archived a head
/// earlier can prove the log has only grown since.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_journal_proves_it_is_append_only() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    let d = date!(2026 - 04 - 01);
    for amount in [5_000_i64, 6_000] {
        book(&ledger, &pool, &malo, "RECHNUNG", amount, d)
            .await
            .unwrap();
    }
    let archived = ledger.books().head().await.unwrap();
    for amount in [1_000_i64, 2_000, 3_000] {
        book(&ledger, &pool, &malo, "RECHNUNG", amount, d)
            .await
            .unwrap();
    }
    let (proof, then, now) = ledger.prove_append_only(archived.size).await.unwrap();
    assert_eq!(then, archived, "the head for that size is the one archived");
    assert!(now.size > archived.size, "the log grew");
    proof
        .verify(&then, &now)
        .expect("the archived log is a prefix of the current one");
    let forged = doubleentry::TreeHead {
        size: now.size,
        root: archived.root,
    };
    assert!(
        proof.verify(&then, &forged).is_err(),
        "a consistency proof must not verify against a substituted root"
    );
}

// ── §§41f/41g EnWG disconnection sequence ─────────────────────────────────────

/// Seed an unresolved **Mahnstufe-3** case for a fresh account and return its id.
///
/// Books `amount_ct` as a real `RECHNUNG` debit, because the §41f Abs. 3 gates
/// read the live open receivable — seeding only the case row leaves the account
/// owing nothing and every phase correctly refuses to advance it.
///
/// Also arms the Abs. 3 S. 1 consumption gate by setting the monthly Abschlag to
/// ⅓ of the arrears (so `2× Abschlag = ⅔ arrears ≤ arrears` clears it). Tests
/// that exercise the gate itself override `abschlag_ct` / `jahresabschluss_runs`
/// via [`set_abschlag`] / [`set_annual_bill`].
pub(crate) async fn seed_stufe3(
    pool: &PgPool,
    ledger: &PgLedger,
    malo: &str,
    amount_ct: i64,
) -> Uuid {
    seed_supplier_case(pool, ledger, malo, "LF1", amount_ct).await
}

async fn seed_supplier_case(
    pool: &PgPool,
    ledger: &PgLedger,
    malo: &str,
    supplier: &str,
    amount_ct: i64,
) -> Uuid {
    let account_id = pg::upsert_account(pool, malo, supplier, TENANT)
        .await
        .unwrap();
    pg::post_entry(
        ledger,
        pool,
        TENANT,
        malo,
        supplier,
        "RECHNUNG",
        amount_ct,
        &uniq("arrears"),
        None,
        None,
        date!(2026 - 01 - 01),
        date!(2026 - 01 - 01),
        Some("Jahresrechnung"),
        None,
    )
    .await
    .unwrap();
    set_abschlag(pool, malo, amount_ct / 3).await;
    // The phase queries read `accounts.verzug_ct`. `post_entry` refreshes it,
    // but `set_abschlag` writes the account afterwards, so prime it explicitly.
    pg::refresh_verzug(ledger, pool, TENANT, malo, supplier)
        .await
        .unwrap();
    pg::create_dunning_case(
        pool,
        account_id,
        TENANT,
        3,
        amount_ct,
        date!(2026 - 01 - 01),
    )
    .await
    .unwrap()
}

/// Set the agreed monthly Abschlag (`accounts.abschlag_ct`) for the account.
async fn set_abschlag(pool: &PgPool, malo: &str, abschlag_ct: i64) {
    sqlx::query("UPDATE accounts SET abschlag_ct = $1 WHERE malo_id = $2 AND tenant = $3")
        .bind(abschlag_ct)
        .bind(malo)
        .bind(TENANT)
        .execute(pool)
        .await
        .unwrap();
}

/// Record an expected annual bill (`jahresabschluss_runs.annual_bill_ct`) for a
/// given billing year, so the §41f Abs. 3 S. 1 fallback (⅙ Jahresrechnung, when
/// no Abschlag is agreed) fires. The candidate query picks the most recent year.
async fn set_annual_bill(pool: &PgPool, malo: &str, billing_year: i16, annual_bill_ct: i64) {
    sqlx::query(
        "INSERT INTO jahresabschluss_runs \
         (tenant, malo_id, billing_year, annual_bill_ct, sum_abschlage_ct, zahlbetrag_ct) \
         VALUES ($1, $2, $3, $4, 0, 0)",
    )
    .bind(TENANT)
    .bind(malo)
    .bind(billing_year)
    .bind(annual_bill_ct)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) fn contains(cands: &[(Uuid, String, String, i64)], case: Uuid) -> bool {
    cands.iter().any(|(id, ..)| *id == case)
}

/// § 41g Abs. 1 S. 2 EnWG: the offer goes out „spätestens mit der Ankündigung".
/// Announcing records it, and the register holds no announcement without one,
/// so no Sperrauftrag can follow a missing offer.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn no_disconnection_is_announced_without_the_abwendungsangebot() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;
    pg::mark_sperrandrohung(&pool, case, TENANT).await.unwrap();
    let ohne = sqlx::query("UPDATE dunning_cases SET sperrankuendigung_at = now() WHERE id = $1")
        .bind(case)
        .execute(&pool)
        .await;
    assert!(ohne.is_err(), "an announcement without the offer");
    pg::mark_sperrankuendigung(&pool, case, TENANT, date!(2026 - 12 - 31))
        .await
        .unwrap()
        .expect("announced");
    let angeboten: bool = sqlx::query_scalar(
        "SELECT abwendung_angeboten_at IS NOT NULL FROM dunning_cases WHERE id = $1",
    )
    .bind(case)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(angeboten);
}

/// The full sequence steps forward one phase at a time, each phase query excludes
/// the case once it has advanced (idempotent), and the Fristen gate correctly.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn sperr_sequence_progresses_through_all_phases() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;
    let threshold = 10_000;

    // ── Phase 1: Sperrandrohung (§41f Abs. 1) ──
    let c = pg::list_androhung_candidates(&pool, TENANT, threshold)
        .await
        .unwrap();
    assert!(
        contains(&c, case),
        "Stufe-3 arrears ≥ threshold is an Androhung candidate"
    );
    let warning = pg::mark_sperrandrohung(&pool, case, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert!(!contains(
        &pg::list_ankuendigung_candidates(&pool, TENANT, 0, threshold)
            .await
            .unwrap(),
        case
    ));
    let received = database_time(&pool).await;
    assert!(
        !pg::record_notice_delivery(
            &pool,
            "another tenant",
            case,
            warning,
            received,
            "post",
            "warning proof"
        )
        .await
        .unwrap()
    );
    assert!(
        !pg::record_notice_delivery(
            &pool,
            TENANT,
            Uuid::new_v4(),
            warning,
            received,
            "post",
            "warning proof"
        )
        .await
        .unwrap()
    );
    for _ in 0..2 {
        assert!(
            pg::record_notice_delivery(
                &pool,
                TENANT,
                case,
                warning,
                received,
                "post",
                "warning proof"
            )
            .await
            .unwrap()
        );
    }
    assert!(
        !pg::record_notice_delivery(
            &pool,
            TENANT,
            case,
            warning,
            received,
            "post",
            "another proof"
        )
        .await
        .unwrap()
    );
    let c = pg::list_androhung_candidates(&pool, TENANT, threshold)
        .await
        .unwrap();
    assert!(
        !contains(&c, case),
        "an already-threatened case is no longer an Androhung candidate (idempotent)"
    );

    // ── Phase 2: Sperrankündigung (§41f Abs. 5), gated by the 4-Wochen Frist ──
    let not_yet = pg::list_ankuendigung_candidates(&pool, TENANT, 28, 10_000)
        .await
        .unwrap();
    assert!(
        !contains(&not_yet, case),
        "Ankündigung waits out the 4-Wochen Androhungsfrist"
    );
    let due = pg::list_ankuendigung_candidates(&pool, TENANT, 0, 10_000)
        .await
        .unwrap();
    assert!(
        contains(&due, case),
        "once the Androhungsfrist has elapsed the case is an Ankündigung candidate"
    );
    let announcement = pg::mark_sperrankuendigung(&pool, case, TENANT, date!(2099 - 01 - 08))
        .await
        .unwrap()
        .unwrap();
    assert!(!contains(
        &pg::list_sperrauftrag_candidates(&pool, TENANT, threshold)
            .await
            .unwrap(),
        case
    ));
    let received = database_time(&pool).await;
    assert!(
        !pg::record_notice_delivery(
            &pool,
            TENANT,
            case,
            announcement,
            received,
            "electronic",
            "postal proof"
        )
        .await
        .unwrap()
    );
    assert!(
        !pg::record_notice_delivery(
            &pool,
            TENANT,
            case,
            announcement,
            received,
            "post",
            "warning proof"
        )
        .await
        .unwrap()
    );
    assert!(
        pg::record_notice_delivery(
            &pool,
            TENANT,
            case,
            announcement,
            received,
            "post",
            "postal proof"
        )
        .await
        .unwrap()
    );
    let after = pg::list_ankuendigung_candidates(&pool, TENANT, 0, 10_000)
        .await
        .unwrap();
    assert!(
        !contains(&after, case),
        "an already-announced case is no longer an Ankündigung candidate (idempotent)"
    );

    // Phase 3 requires the actual postal receipt before commissioning.
    let sa = pg::list_sperrauftrag_candidates(&pool, TENANT, 10_000)
        .await
        .unwrap();
    assert!(
        contains(&sa, case),
        "the dated postal announcement is delivered"
    );
    pg::mark_sperrauftrag_dispatched(&pool, case, TENANT, "sperrauftrag:test")
        .await
        .unwrap();
    let sa = pg::list_sperrauftrag_candidates(&pool, TENANT, 10_000)
        .await
        .unwrap();
    assert!(
        !contains(&sa, case),
        "a dispatched Sperrauftrag is not re-posted (idempotent)"
    );
}

/// **A customer who pays must not be dunned further, and must never be
/// disconnected.**
///
/// Without the settlement sweep the escalation chain runs on `due_date` alone,
/// walking a paid-up customer to Mahnstufe 3 — collecting a Mahngebühr at each
/// step, which pushes the settled balance back above zero and makes the next
/// step look justified — and into the disconnection sequence.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn paying_the_bill_stands_the_disconnection_sequence_down() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;

    // Before payment the case is a candidate for the Androhung.
    assert!(
        contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "150 EUR of unpaid supply debt opens the sequence"
    );

    // The customer pays in full.
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "ZAHLUNG",
        -15_000,
        &uniq("payment"),
        None,
        None,
        date!(2026 - 02 - 01),
        date!(2026 - 02 - 01),
        Some("Überweisung"),
        None,
    )
    .await
    .unwrap();

    assert_eq!(
        pg::compute_verzug_ct(&ledger, &pool, TENANT, &malo, "LF1")
            .await
            .unwrap(),
        0,
        "nothing is owed after the payment is matched"
    );
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "a settled account is not an Androhung candidate"
    );

    // The sweep closes the case, so it stops feeding the escalation chain too.
    let closed = pg::settle_paid_dunning_cases(&pool, TENANT).await.unwrap();
    assert!(closed >= 1, "the settled case is resolved");
    let resolved: Option<time::OffsetDateTime> =
        sqlx::query_scalar("SELECT resolved_at FROM dunning_cases WHERE id = $1")
            .bind(case)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(resolved.is_some(), "resolved_at is set");
}

/// Mahngebühren and Verzugszinsen are **Verzugsschaden**, not the supply debt,
/// so they may not push a customer over the § 41f Abs. 3 threshold — otherwise
/// the dunning process manufactures its own justification: a customer 5 EUR
/// short of the floor crosses it on the Stufe-2 fee, charged *because* they were
/// being dunned.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn dunning_fees_do_not_count_toward_the_disconnection_threshold() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    // 95 EUR of supply debt — below the 100 EUR floor of §41f Abs. 3 S. 2.
    let case = seed_stufe3(&pool, &ledger, &malo, 9_500).await;
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "95 EUR is below the 100 EUR floor"
    );

    // Two Mahngebühren of 10 EUR take the *balance* to 115 EUR.
    for n in 1..=2 {
        pg::post_entry(
            &ledger,
            &pool,
            TENANT,
            &malo,
            "LF1",
            "MAHNGEBUEHR",
            1_000,
            &format!("fee-{malo}-{n}"),
            None,
            None,
            date!(2026 - 02 - 01),
            date!(2026 - 02 - 01),
            Some("Mahngebühr"),
            None,
        )
        .await
        .unwrap();
    }
    let acct = pg::fetch_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        acct.balance_ct, 11_500,
        "the balance cache does include the fees — it is the amount demanded"
    );
    assert_eq!(
        pg::compute_verzug_ct(&ledger, &pool, TENANT, &malo, "LF1")
            .await
            .unwrap(),
        9_500,
        "…but the §41f Abs. 3 Zahlungsverzug is the supply debt alone"
    );
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "dunning fees must not carry a customer over the disconnection threshold"
    );
}

/// § 41g Abs. 1 S. 11 — a broken Abwendungsvereinbarung lets the sequence resume,
/// but only after a **fresh** § 41f Abs. 5 announcement.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_broken_abwendungsvereinbarung_reopens_the_sequence() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;
    let warning = pg::mark_sperrandrohung(&pool, case, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert!(
        pg::record_notice_delivery(
            &pool,
            TENANT,
            case,
            warning,
            database_time(&pool).await,
            "post",
            "warning proof"
        )
        .await
        .unwrap()
    );
    pg::mark_sperrankuendigung(&pool, case, TENANT, date!(2026 - 01 - 08))
        .await
        .unwrap();
    let lock = pg::place_dunning_lock(
        &pool,
        case,
        TENANT,
        pg::LockGrund::Abwendungsvereinbarung,
        None,
        None,
        None,
        None,
        Some("op-1"),
    )
    .await
    .unwrap()
    .expect("lock placed");

    // Halted: the announced date has passed, but the agreement bars disconnection.
    assert!(
        !contains(
            &pg::list_sperrauftrag_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "§41g Abs. 1 S. 10 — an accepted agreement bars the disconnection"
    );

    // The customer stops keeping it.
    let account_id = pg::lift_dunning_lock(&pool, lock, TENANT, "vereinbarung_gebrochen")
        .await
        .unwrap()
        .expect("the lock is lifted");
    pg::clear_ankuendigung(&pool, account_id, TENANT)
        .await
        .unwrap();

    // The sequence resumes — but NOT straight to a Sperrauftrag. §41f Abs. 5 has
    // to be observed again, so the case is back at the Ankündigung.
    assert!(
        !contains(
            &pg::list_sperrauftrag_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "the stale announcement must not be reused — Abs. 5 requires a new one"
    );
    assert!(
        contains(
            &pg::list_ankuendigung_candidates(&pool, TENANT, 0, 10_000)
                .await
                .unwrap(),
            case
        ),
        "the case is an Ankündigung candidate again"
    );
}

/// A **Mahnsperre expires**, and the sequence resumes on its own.
///
/// § 41f Abs. 2 makes the Gefahr *auf Verlangen glaubhaft zu machen*: reviewable,
/// and capable of lapsing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_lock_with_an_end_date_stops_halting_when_it_lapses() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;

    // A Schutzbedürftigkeit substantiated by a certificate valid to yesterday.
    let lock = pg::place_dunning_lock(
        &pool,
        case,
        TENANT,
        pg::LockGrund::Schutzbeduerftigkeit,
        None,
        Some("ärztliches Attest"),
        // A certificate that covered 2019 and has since lapsed.
        Some(date!(2019 - 01 - 01)),
        Some(date!(2020 - 01 - 01)),
        Some("op-1"),
    )
    .await
    .unwrap()
    .expect("lock placed");
    assert!(
        contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "a lapsed lock no longer halts the sequence"
    );

    // An open-ended one does, and keeps doing so.
    pg::place_dunning_lock(
        &pool,
        case,
        TENANT,
        pg::LockGrund::Schutzbeduerftigkeit,
        None,
        Some("Folgeattest, unbefristet"),
        None,
        None,
        Some("op-1"),
    )
    .await
    .unwrap()
    .expect("second lock placed");
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "an active lock halts the sequence"
    );

    // …and it is listed for review rather than left to be forgotten.
    let review = pg::list_locks_due_review(&pool, TENANT, 0).await.unwrap();
    assert_eq!(review.len(), 1, "only the open-ended lock is up for review");
    assert_eq!(review[0].valid_to, None);
    // The lapsed one is not a review item — it ended by itself.
    assert!(review.iter().all(|l| l.lock_id != lock));
}

/// A lock records **why**, and lifting it records why it stopped applying.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_lock_carries_its_ground_and_its_lifting_reason() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;
    let lock = pg::place_dunning_lock(
        &pool,
        case,
        TENANT,
        pg::LockGrund::Zahlungsaussicht,
        None,
        Some("Kunde hat Ratenzahlung zugesagt"),
        None,
        None,
        Some("clerk-7"),
    )
    .await
    .unwrap()
    .unwrap();

    let locks = pg::list_dunning_locks(&pool, case, TENANT).await.unwrap();
    assert_eq!(locks.len(), 1);
    assert_eq!(locks[0].grund, "zahlungsaussicht");
    assert_eq!(
        locks[0].rechtsgrundlage, "§41f Abs. 1 S. 2 EnWG",
        "the citation defaults from the ground"
    );
    assert_eq!(locks[0].created_by.as_deref(), Some("clerk-7"));
    assert!(locks[0].aufgehoben_at.is_none());

    pg::lift_dunning_lock(&pool, lock, TENANT, "zusage nicht eingehalten")
        .await
        .unwrap()
        .expect("lifted");
    let locks = pg::list_dunning_locks(&pool, case, TENANT).await.unwrap();
    assert!(locks[0].aufgehoben_at.is_some());
    assert_eq!(
        locks[0].aufhebung_grund.as_deref(),
        Some("zusage nicht eingehalten"),
        "the history says why it stopped applying, not just that it did"
    );
    // Lifting is once.
    assert!(
        pg::lift_dunning_lock(&pool, lock, TENANT, "nochmal")
            .await
            .unwrap()
            .is_none()
    );
}

/// § 41f Abs. 3 S. 3–5 — a **disputed claim** leaves the Verzug, and the
/// sequence stops by itself when what is left falls below the threshold.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_disputed_claim_leaves_the_disconnection_threshold() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;
    let account_id = pg::fetch_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap()
        .account_id;
    assert!(
        contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "150 EUR of undisputed supply debt opens the sequence"
    );

    // The customer disputes 100 EUR of it, form- und fristgerecht.
    let einwand = pg::record_einwand(
        &pool,
        TENANT,
        account_id,
        pg::EinwandArt::ForderungBestritten,
        10_000,
        None,
        Some("Widerspruch vom 03.03.2026"),
        Some("clerk-7"),
    )
    .await
    .unwrap();
    let verzug = pg::refresh_verzug(&ledger, &pool, TENANT, &malo, "LF1")
        .await
        .unwrap();
    assert_eq!(verzug, 5_000, "the disputed amount leaves the Verzug");
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "50 EUR undisputed is below the §41f Abs. 3 S. 2 floor — no disconnection"
    );

    // The objection is rejected. The amount is owed after all.
    pg::close_einwand(&pool, einwand, TENANT, "zurueckgewiesen")
        .await
        .unwrap()
        .expect("closed");
    let verzug = pg::refresh_verzug(&ledger, &pool, TENANT, &malo, "LF1")
        .await
        .unwrap();
    assert_eq!(verzug, 15_000);
    assert!(
        contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "a rejected objection puts the amount back in the Verzug"
    );
}

/// An objection larger than the debt leaves nothing owed, not a credit.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_objection_cannot_drive_the_verzug_negative() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    seed_stufe3(&pool, &ledger, &malo, 15_000).await;
    let account_id = pg::fetch_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap()
        .account_id;
    pg::record_einwand(
        &pool,
        TENANT,
        account_id,
        pg::EinwandArt::Schlichtung,
        99_000,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        pg::refresh_verzug(&ledger, &pool, TENANT, &malo, "LF1")
            .await
            .unwrap(),
        0,
        "nothing is owed; the customer is not thereby in credit"
    );
}

/// Verzugszinsen book to Zinserträge, not to the Mahngebühren account:
/// § 275 HGB reports *Zinsen und ähnliche Erträge* on their own line.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn verzugszinsen_book_to_their_own_gl_account() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    let account_id = pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "RECHNUNG",
        50_000,
        &uniq("inv"),
        None,
        None,
        date!(2026 - 01 - 01),
        date!(2026 - 01 - 01),
        Some("Jahresrechnung"),
        None,
    )
    .await
    .unwrap();
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "MAHNGEBUEHR",
        500,
        &uniq("fee"),
        None,
        None,
        date!(2026 - 02 - 01),
        date!(2026 - 02 - 01),
        Some("Mahngebühr"),
        None,
    )
    .await
    .unwrap();
    pg::create_interest_charge(
        &ledger,
        &pool,
        account_id,
        TENANT,
        &malo,
        "LF1",
        None,
        50_000,
        date!(2026 - 02 - 01),
        date!(2026 - 05 - 01),
    )
    .await
    .unwrap();

    let tb = ledger.trial_balance().await.unwrap();
    let zins = tb
        .iter()
        .find(|l| l.account.contains("Zinsertraege"))
        .expect("Zinsertraege is its own trial-balance line");
    let mahn = tb
        .iter()
        .find(|l| l.account.contains("Mahnerloese"))
        .expect("Mahnerloese line");
    assert!(zins.credits_ct > 0, "the interest landed in Zinsertraege");
    assert_eq!(
        mahn.credits_ct, 500,
        "…and the Mahngebühr account holds only the fee"
    );
}

/// The EPC **36-month dormancy** clock, and that it runs on presentation.
///
/// A mandate not presented for 36 consecutive months must be cancelled by the
/// creditor. The debtor banks do not enforce it, so an untracked creditor learns
/// of it from a rejected batch.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_mandate_unused_for_36_months_stops_being_collectable() {
    let (pool, _ledger, _pg) = setup().await;
    let malo = uniq_malo();
    let mandatsref = uniq("MND");
    pg::create_mandate(
        &pool,
        TENANT,
        None,
        pg::CreateMandateRequest {
            malo_id: malo.clone(),
            lf_mp_id: "LF1".to_owned(),
            iban: "DE89370400440532013000".to_owned(),
            bic: None,
            kontoinhaber: Some("Muster".to_owned()),
            mandatsref: mandatsref.clone(),
            sequence_type: "RCUR".to_owned(),
            scheme: "CORE".to_owned(),
            signed_at: "2020-01-01".to_owned(),
            debtor_address: accountingd::sepa::AddressParts::default(),
        },
    )
    .await
    .unwrap();

    // Never presented: not dormant — that is a FRST mandate waiting to be used.
    assert_eq!(
        pg::list_active_mandates(&pool, TENANT, 100)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        pg::list_dormant_mandates(&pool, TENANT, 0)
            .await
            .unwrap()
            .is_empty(),
        "a mandate that has never been used is not dormant"
    );

    // Presented 37 months ago.
    sqlx::query(
        "UPDATE sepa_mandates SET last_presented_at = now() - INTERVAL '37 months' \
         WHERE tenant = $1 AND mandatsref = $2",
    )
    .bind(TENANT)
    .bind(&mandatsref)
    .execute(&pool)
    .await
    .unwrap();

    assert!(
        pg::list_active_mandates(&pool, TENANT, 100)
            .await
            .unwrap()
            .is_empty(),
        "a dormant mandate must not be collected on"
    );
    assert_eq!(
        pg::list_dormant_mandates(&pool, TENANT, 0)
            .await
            .unwrap()
            .len(),
        1,
        "…and it is surfaced so it can be cancelled"
    );

    // A presentation resets the clock — including one that later bounces, which
    // is why the stamp is on presentation and not on settlement.
    sqlx::query(
        "UPDATE sepa_mandates SET last_presented_at = now() \
         WHERE tenant = $1 AND mandatsref = $2",
    )
    .bind(TENANT)
    .bind(&mandatsref)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        pg::list_active_mandates(&pool, TENANT, 100)
            .await
            .unwrap()
            .len(),
        1
    );
}

/// § 41f Abs. 7 — a disconnected customer who settles is reconnected
/// *unverzüglich*, and without having to ask.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn settling_after_an_order_requires_its_execution_outcome() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;
    pg::mark_sperrauftrag_dispatched(&pool, case, TENANT, "process-1")
        .await
        .unwrap();

    // Still in arrears: nothing to reconnect.
    assert!(
        !contains(
            &pg::list_entsperrauftrag_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "a customer still in Verzug is not an Entsperrauftrag candidate"
    );

    // They pay.
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "ZAHLUNG",
        -15_000,
        &uniq("payment"),
        None,
        None,
        date!(2026 - 03 - 01),
        date!(2026 - 03 - 01),
        Some("Überweisung"),
        None,
    )
    .await
    .unwrap();
    pg::settle_paid_dunning_cases(&pool, TENANT).await.unwrap();

    assert!(
        contains(
            &pg::list_entsperrauftrag_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "§41f Abs. 7 — the grounds are gone, so the reconnection is owed unverzüglich"
    );
    pg::mark_entsperrauftrag_dispatched(&pool, case, TENANT, "process-2")
        .await
        .unwrap();
    assert!(
        !contains(
            &pg::list_entsperrauftrag_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "a dispatched Entsperrauftrag is not re-ordered (idempotent)"
    );
}

/// Settlement cancels this case's 17115. Only a confirmed interruption warrants 17117.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn market_orders_require_postal_and_execution_evidence() {
    use axum::{
        Json,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    let (pool, ledger, _database) = setup().await;
    let malo = "51238696012";
    let supplier = "9900357000028";
    let case = seed_supplier_case(&pool, &ledger, malo, supplier, 15_000).await;
    let process = Uuid::new_v4();
    let restoration = Uuid::new_v4();
    let requests = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let outcome = Arc::new(Mutex::new(None::<&'static str>));
    let inbox = requests.clone();
    let reply = outcome.clone();
    let router = axum::Router::new().route(
        "/api/v1/commands",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let inbox = inbox.clone();
            let reply = reply.clone();
            async move {
                let key = headers["Idempotency-Key"].to_str().unwrap().to_owned();
                inbox.lock().unwrap().push((key.clone(), body.clone()));
                let name = body["command"].as_str().unwrap();
                let status = if name == mako_markt::commands::GPKE_SPERRUNG_STORNIEREN {
                    *reply.lock().unwrap()
                } else {
                    None
                };
                if let Some(code) = status {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({"code":code,"message":"NB outcome"})),
                    );
                }
                let id = if name == mako_markt::commands::GPKE_ENTSPERRUNG_BEAUFTRAGEN {
                    restoration
                } else {
                    process
                };
                (
                    StatusCode::ACCEPTED,
                    Json(json!({"process_id":id,"command":name,"idempotency_key":key})),
                )
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let client = Arc::new(mako_markt::makod_client::MakodClient::new(
        url,
        "test".into(),
    ));
    let mut cfg:accountingd::config::AccountingdConfig=serde_json::from_value(json!({
        "database":{"url":"postgres://localhost/accountingd"}, "tenant":TENANT, "lf_mp_id":"9900357000028", "creditor_name":"Test",
        "eeg":{"nb_mp_id":"9900357000004","debtor_name":"Test"}, "erp_webhook_url":"http://unused.test",
        "sperrkosten_ct":0,"entsperrkosten_ct":0,"disconnection_customer_contact":"service@example.org",
        "disconnection_contact":{"name":"Service","email":"service@example.org"}
    })).unwrap();
    let run = async |cfg: &accountingd::config::AccountingdConfig| {
        accountingd::sperr::run_sperr_sequence(&pool, &client, cfg).await
    };
    assert_eq!(run(&cfg).await.unwrap().androhungen, 1);
    let warning:Uuid=sqlx::query_scalar("WITH queued AS (UPDATE dunning_cases SET sperrandrohung_at=now()-INTERVAL '30 days' WHERE tenant=$1 AND id=$2 RETURNING sperrandrohung_at) UPDATE dunning_notices SET queued_at=(SELECT sperrandrohung_at FROM queued) WHERE tenant=$1 AND case_id=$2 AND kind='warning' RETURNING notice_id")
        .bind(TENANT).bind(case).fetch_one(&pool).await.unwrap();
    let received = time::OffsetDateTime::now_utc() - time::Duration::days(29);
    assert!(
        pg::record_notice_delivery(
            &pool,
            TENANT,
            case,
            warning,
            received,
            "post",
            "warning evidence"
        )
        .await
        .unwrap()
    );
    assert_eq!(run(&cfg).await.unwrap().ankuendigungen, 1);
    let (notice,planned):(Uuid,time::Date)=sqlx::query_as("SELECT n.notice_id,dc.geplantes_sperrdatum FROM dunning_notices n JOIN dunning_cases dc ON dc.id=n.case_id AND dc.tenant=n.tenant WHERE n.tenant=$1 AND n.case_id=$2 AND n.kind='announcement'")
        .bind(TENANT).bind(case).fetch_one(&pool).await.unwrap();
    use accountingd::handlers::{SuspensionApproval, record_approval};
    cfg.suspension_reviewers = vec!["reviewer".into()];
    let review = SuspensionApproval {
        malo_id: malo.into(),
        lf_mp_id: supplier.into(),
        amount_due_ct: 15_000,
        geplantes_sperrdatum: planned.to_string(),
    };
    assert!(
        record_approval(&pool, &cfg, "reviewer", case, notice, &review)
            .await
            .is_err()
    );
    assert_eq!(run(&cfg).await.unwrap().sperrauftraege, 0);
    assert!(requests.lock().unwrap().is_empty());
    assert!(
        pg::record_notice_delivery(
            &pool,
            TENANT,
            case,
            notice,
            database_time(&pool).await,
            "post",
            "postal receipt"
        )
        .await
        .unwrap()
    );
    assert_eq!(run(&cfg).await.unwrap().sperrauftraege, 0);
    assert!(requests.lock().unwrap().is_empty());
    let pending = pg::list_open_dunning(&pool, TENANT, 10, &cfg.suspension_reviewers)
        .await
        .unwrap();
    assert_eq!(
        pending[0].pending_evidence.as_deref(),
        Some("suspension_approval")
    );
    for (actor, id, facts) in [
        ("other", notice, review.clone()),
        ("reviewer", Uuid::new_v4(), review.clone()),
        (
            "reviewer",
            notice,
            SuspensionApproval {
                amount_due_ct: 15_001,
                ..review.clone()
            },
        ),
        (
            "reviewer",
            notice,
            SuspensionApproval {
                malo_id: "other".into(),
                ..review.clone()
            },
        ),
        (
            "reviewer",
            notice,
            SuspensionApproval {
                lf_mp_id: "other".into(),
                ..review.clone()
            },
        ),
        (
            "reviewer",
            notice,
            SuspensionApproval {
                geplantes_sperrdatum: "2000-01-01".into(),
                ..review.clone()
            },
        ),
    ] {
        assert!(
            record_approval(&pool, &cfg, actor, case, id, &facts)
                .await
                .is_err()
        );
    }
    for _ in 0..2 {
        record_approval(&pool, &cfg, "reviewer", case, notice, &review)
            .await
            .unwrap();
    }
    let approvals: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM suspension_approvals WHERE tenant=$1 AND case_id=$2",
    )
    .bind(TENANT)
    .bind(case)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(approvals, 1);
    cfg.suspension_reviewers.clear();
    assert_eq!(run(&cfg).await.unwrap().sperrauftraege, 0);
    assert!(requests.lock().unwrap().is_empty());
    cfg.suspension_reviewers.push("reviewer".into());
    assert_eq!(run(&cfg).await.unwrap().sperrauftraege, 1);
    assert_eq!(run(&cfg).await.unwrap().sperrauftraege, 0);
    cfg.suspension_reviewers.clear();
    let order = requests.lock().unwrap()[0].1.clone();
    assert_eq!(order["payload"]["order_id"], case.to_string());
    assert_eq!(order["payload"]["lf_mp_id"], supplier);
    assert_eq!(order["payload"]["malo_id"], malo);
    assert_eq!(
        order["payload"]["contact"]["channels"][0]["qualifier"],
        "EM"
    );
    assert_eq!(
        order["payload"]["earliest_start"],
        mako_fristen::berlin_midnight(planned)
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    );
    // A partial payment below the threshold invalidates even an unresolved case.
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        malo,
        supplier,
        "ZAHLUNG",
        -6_000,
        &uniq("settle"),
        None,
        None,
        mako_fristen::heute(),
        mako_fristen::heute(),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(run(&cfg).await.unwrap().entsperrauftraege, 0);
    let (first_key, cancel) = requests.lock().unwrap()[1].clone();
    assert_eq!(
        cancel["command"],
        mako_markt::commands::GPKE_SPERRUNG_STORNIEREN
    );
    assert_eq!(cancel["payload"]["process_id"], process.to_string());
    assert_eq!(cancel["payload"]["order_id"], case.to_string());
    *outcome.lock().unwrap() = Some("suspension_outcome_pending");
    assert_eq!(run(&cfg).await.unwrap().entsperrauftraege, 0);
    assert_ne!(requests.lock().unwrap()[2].0, first_key);
    *outcome.lock().unwrap() = Some("suspension_executed");
    assert_eq!(
        run(&cfg).await.unwrap().entsperrauftraege,
        0,
        "working-hours instruction required"
    );
    cfg.restoration_hours = Some(accountingd::config::RestorationHours::WorkingHours);
    assert_eq!(
        accountingd::sperr::run_sperr_sequence(&pool, &client, &cfg)
            .await
            .unwrap()
            .entsperrauftraege,
        1
    );
    assert_eq!(
        accountingd::sperr::run_sperr_sequence(&pool, &client, &cfg)
            .await
            .unwrap()
            .entsperrauftraege,
        0
    );
    let last = requests.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(
        last["command"],
        mako_markt::commands::GPKE_ENTSPERRUNG_BEAUFTRAGEN
    );
    assert_eq!(last["payload"]["restoration_hours"], "working_hours");
    let stored:(String,String)=sqlx::query_as("SELECT sperrauftrag_ce_id,entsperrauftrag_ce_id FROM dunning_cases WHERE id=$1 AND tenant=$2").bind(case).bind(TENANT).fetch_one(&pool).await.unwrap();
    assert_eq!(stored, (process.to_string(), restoration.to_string()));
    assert_ne!(last["payload"]["order_id"], order["payload"]["order_id"]);
    // The local process receipt can be lost after the remote order commits.
    let account = pg::fetch_account(&pool, malo, supplier, TENANT)
        .await
        .unwrap()
        .unwrap();
    let uncertain = pg::create_dunning_case(
        &pool,
        account.account_id,
        TENANT,
        3,
        15_000,
        mako_fristen::heute(),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE dunning_cases SET suspension_request=$3, resolved_at=now() WHERE tenant=$1 AND id=$2")
        .bind(TENANT).bind(uncertain).bind(json!({"order_id":uncertain})).execute(&pool).await.unwrap();
    *outcome.lock().unwrap() = Some("suspension_not_executed");
    assert_eq!(
        accountingd::sperr::run_sperr_sequence(&pool, &client, &cfg)
            .await
            .unwrap()
            .entsperrauftraege,
        0
    );
    let cancel = requests.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(
        cancel["command"],
        mako_markt::commands::GPKE_SPERRUNG_STORNIEREN
    );
    assert_eq!(cancel["payload"]["order_id"], uncertain.to_string());
    assert!(cancel["payload"].get("process_id").is_none());
    let count = requests.lock().unwrap().len();
    accountingd::sperr::run_sperr_sequence(&pool, &client, &cfg)
        .await
        .unwrap();
    assert_eq!(requests.lock().unwrap().len(), count);
    server.abort();
}

/// A queued announcement needs its postal delivery receipt.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn sperrauftrag_waits_for_postal_delivery() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;
    pg::mark_sperrandrohung(&pool, case, TENANT).await.unwrap();
    // Announce a date far in the future.
    pg::mark_sperrankuendigung(&pool, case, TENANT, date!(2099 - 01 - 01))
        .await
        .unwrap();
    let sa = pg::list_sperrauftrag_candidates(&pool, TENANT, 10_000)
        .await
        .unwrap();
    assert!(
        !contains(&sa, case),
        "a case without proof of postal delivery cannot progress"
    );
}

/// An accepted Abwendungsvereinbarung (§41g Abs. 1 S. 10) bars disconnection —
/// the case drops out of every phase query.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn abwendungsvereinbarung_halts_the_sequence() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;
    // A second open Stufe-3 case on the SAME account (auto-dunning creates a fresh
    // case per Mahnstufe, so this is realistic). The agreement covers the supply
    // point, so accepting it must halt both.
    let account_id = pg::fetch_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap()
        .account_id;
    let case2 =
        pg::create_dunning_case(&pool, account_id, TENANT, 3, 15_000, date!(2026 - 02 - 01))
            .await
            .unwrap();

    pg::place_dunning_lock(
        &pool,
        case,
        TENANT,
        pg::LockGrund::Abwendungsvereinbarung,
        None,
        None,
        None,
        None,
        Some("op-1"),
    )
    .await
    .unwrap()
    .expect("lock placed");
    for c in [case, case2] {
        assert!(
            !contains(
                &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                    .await
                    .unwrap(),
                c
            ),
            "an Abwendungsvereinbarung removes the account's cases from Phase 1"
        );
    }
    assert!(
        !contains(
            &pg::list_ankuendigung_candidates(&pool, TENANT, 0, 10_000)
                .await
                .unwrap(),
            case
        ),
        "…and from Phase 2"
    );
}

/// An Unverhältnismäßigkeit/Schutzbedürftigkeit flag (§41f Abs. 1 S. 2 / Abs. 2)
/// halts the sequence.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn unverhaeltnismaessigkeit_halts_the_sequence() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;
    pg::place_dunning_lock(
        &pool,
        case,
        TENANT,
        pg::LockGrund::Schutzbeduerftigkeit,
        None,
        Some("ärztliches Attest vom 12.02.2026"),
        None,
        None,
        Some("op-1"),
    )
    .await
    .unwrap()
    .expect("lock placed");
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "an Unverhältnismäßigkeit flag removes the case from the sequence"
    );
}

/// Below the §41f Abs. 3 S. 2 threshold (arrears < 100 €) the case is not a
/// disconnection candidate.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn below_threshold_is_not_a_candidate() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 5_000).await; // 50 € < 100 € threshold
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "arrears below the threshold never open the disconnection sequence"
    );
}

/// §41f Abs. 3 S. 1 — arrears above the 100 € floor but **below 2× the monthly
/// Abschlag** do not qualify (the consumption-relative gate is not met).
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn below_consumption_gate_is_not_a_candidate() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await; // 150 € > 100 € floor
    // Override the Abschlag to 200 €/month → 2× = 400 € > 150 € arrears.
    set_abschlag(&pool, &malo, 20_000).await;
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "arrears below 2× the monthly Abschlag do not meet §41f Abs. 3 S. 1"
    );
    // Lower the Abschlag to 50 €/month → 2× = 100 € ≤ 150 € arrears → qualifies.
    set_abschlag(&pool, &malo, 5_000).await;
    assert!(
        contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "arrears ≥ 2× the monthly Abschlag meet the consumption gate"
    );
}

/// §41f Abs. 3 S. 1 fallback — *wenn keine Abschläge vereinbart sind* the gate is
/// ⅙ of the expected annual bill (`jahresabschluss_runs.annual_bill_ct`).
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn annual_bill_fallback_when_no_abschlag() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await; // 150 € > 100 € floor
    set_abschlag(&pool, &malo, 0).await; // no Abschlag agreed → fall back to annual bill
    // Annual bill 1200 € → ⅙ = 200 € > 150 € arrears → excluded.
    set_annual_bill(&pool, &malo, 2023, 120_000).await;
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "arrears below ⅙ of the expected annual bill do not qualify"
    );
    set_annual_bill(&pool, &malo, 2024, 90_001).await;
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "a sixth of the annual bill is compared exactly, including fractional cents"
    );
    // A more recent (2025), lower annual bill 600 € → ⅙ = 100 € ≤ 150 € → qualifies.
    // This also proves the query picks the latest billing_year, not the largest bill.
    set_annual_bill(&pool, &malo, 2025, 60_000).await;
    assert!(
        contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "arrears ≥ ⅙ of the most recent expected annual bill qualify"
    );
}

/// With neither an Abschlag nor a prior Jahresrechnung on record the §41f Abs. 3
/// S. 1 gate cannot be established — the case is conservatively excluded even
/// with high arrears (mako never disconnects without a provable consumption basis).
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn no_consumption_basis_is_conservatively_excluded() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 500_000).await; // 5000 € arrears
    set_abschlag(&pool, &malo, 0).await; // no Abschlag, no Jahresabschluss
    assert!(
        !contains(
            &pg::list_androhung_candidates(&pool, TENANT, 10_000)
                .await
                .unwrap(),
            case
        ),
        "no consumption basis → not a candidate, regardless of the arrears size"
    );
}

/// The Postgres container guard a test holds until it ends — dropping it removes
/// the container (testcontainers cleans up on `Drop`; no leak, no external reaper).
pub(crate) type PgContainer =
    testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>;

// ── Event announcements ───────────────────────────────────────────────────────

/// Opening a Mahnstufe case must announce `de.mako.accounting.mahnung.issued`.
///
/// The event was declared in the catalog, documented as emitted, and subscribed
/// to by `agentd`'s payment-reconciliation agent — but nothing produced it.
/// `MAHNUNG_ISSUED` appeared in `pg.rs` only as the *correlation string* on the
/// Mahngebühr ledger entry, which is not an emission, so the agent never ran.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn opening_a_dunning_case_announces_the_mahnstufe() {
    let (pool, _ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let account_id = pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();

    let case_id = pg::create_dunning_case_announced(
        &pool,
        TENANT,
        account_id,
        &malo,
        "LF1",
        2,
        4_500,
        date!(2026 - 07 - 15),
        None,
    )
    .await
    .expect("case created");

    let row: Option<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT ce_type, envelope FROM event_outbox \
         WHERE ce_type = $1 AND envelope->'data'->>'malo_id' = $2",
    )
    .bind(mako_events::accounting::MAHNUNG_ISSUED)
    .bind(&malo)
    .fetch_optional(&pool)
    .await
    .expect("outbox query");

    let (ce_type, envelope) = row.expect(
        "opening a dunning case must enqueue de.mako.accounting.mahnung.issued — \
         agentd triggers on it",
    );
    assert_eq!(ce_type, "de.mako.accounting.mahnung.issued");
    let data = &envelope["data"];
    assert_eq!(data["mahnstufe"], 2);
    assert_eq!(data["amount_due_ct"], 4_500);
    assert_eq!(
        data["amount_eur"], "45.00",
        "agents read amount_eur — it must be the ct value, not a re-scaled one"
    );
    assert_eq!(data["case_id"], case_id.to_string());
}

/// The case row and its announcement must be written in one transaction.
///
/// The outbox is persist-before-dispatch: a case opened without its event would
/// escalate a customer toward disconnection while nothing downstream heard.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_dunning_case_and_its_announcement_are_atomic() {
    let (pool, _ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let account_id = pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();

    pg::create_dunning_case_announced(
        &pool,
        TENANT,
        account_id,
        &malo,
        "LF1",
        1,
        1_000,
        date!(2026 - 07 - 15),
        None,
    )
    .await
    .expect("case created");

    let cases: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dunning_cases WHERE account_id = $1 AND tenant = $2",
    )
    .bind(account_id)
    .bind(TENANT)
    .fetch_one(&pool)
    .await
    .unwrap();
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox \
         WHERE ce_type = $1 AND envelope->'data'->>'malo_id' = $2",
    )
    .bind(mako_events::accounting::MAHNUNG_ISSUED)
    .bind(&malo)
    .fetch_one(&pool)
    .await
    .unwrap();

    assert_eq!(cases, 1);
    assert_eq!(
        events, cases,
        "one announcement per case, never a case alone"
    );
}

/// A second interest charge for the same period must not duplicate the row.
///
/// The VERZUGSZINSEN ledger entry is idempotent on `interest:{malo}:{from}:{to}`,
/// so a retry leaves the ledger correct whatever happens beside it. Idempotency
/// therefore has to be the table's too — otherwise `interest_charges` grows a
/// second row and `GET /interest-charges` shows the customer the same
/// Verzugszinsen twice. The unique key, the row and the announcement commit
/// together.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn interest_for_the_same_period_is_charged_once() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let account_id = pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();

    let first = pg::create_interest_charge(
        &ledger,
        &pool,
        account_id,
        TENANT,
        &malo,
        "LF1",
        Some("RE-2026-001"),
        50_000,
        date!(2026 - 02 - 01),
        date!(2026 - 03 - 01),
    )
    .await
    .expect("first charge books");

    let second = pg::create_interest_charge(
        &ledger,
        &pool,
        account_id,
        TENANT,
        &malo,
        "LF1",
        Some("RE-2026-001"),
        50_000,
        date!(2026 - 02 - 01),
        date!(2026 - 03 - 01),
    )
    .await
    .expect("replay must not error");

    assert_eq!(
        first.id, second.id,
        "a replay must return the existing charge, not create a second"
    );

    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM interest_charges WHERE tenant = $1 AND account_id = $2",
    )
    .bind(TENANT)
    .bind(account_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows, 1,
        "the customer must not be charged twice for one period"
    );

    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox \
         WHERE ce_type = $1 AND envelope->'data'->>'malo_id' = $2",
    )
    .bind(mako_events::accounting::INTEREST_CHARGED)
    .bind(&malo)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(events, 1, "and announced exactly once");
}

/// A re-announced Abschlag drops at the outbox.
///
/// `post_entry` is idempotent, so a second run in the same month is a ledger
/// no-op — but it returns `Ok`, so announcing on that alone re-sends the event
/// every time the 23-hour scheduler drifts across midnight. The CloudEvent id
/// is derived from the same `(MaLo, month)` key the ledger uses, and
/// `outbox::enqueue` deduplicates by source and event ID.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_replayed_abschlag_is_announced_once() {
    let (pool, _ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let ref_id = format!("ABSCHLAG-{malo}-2026-07");

    for _ in 0..3 {
        let ce = mako_service::CloudEvent::new(
            mako_service::source("accountingd", TENANT),
            mako_events::accounting::ABSCHLAG_POSTED,
            &malo,
            serde_json::json!({ "malo_id": malo, "amount_ct": 12_000 }),
        )
        .with_id(ref_id.clone());
        let mut tx = pool.begin().await.unwrap();
        mako_service::outbox::enqueue(&mut tx, &ce).await.unwrap();
        tx.commit().await.unwrap();
    }

    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox \
         WHERE ce_type = $1 AND envelope->'data'->>'malo_id' = $2",
    )
    .bind(mako_events::accounting::ABSCHLAG_POSTED)
    .bind(&malo)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        events, 1,
        "three scheduler passes in one month must announce the advance payment once"
    );
}

// ── IBAN payment matching ─────────────────────────────────────────────────────

/// Registering a SEPA mandate must write `accounts.iban_hash`, because that is
/// the only key CAMT.054 import resolves an account by. Read but not written,
/// every incoming payment falls to unmatched and dunning fires against
/// customers who have paid.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_mandate_makes_the_account_findable_by_iban() {
    let (pool, _ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let key = accountingd::ledger::iban_hash_key("test-secret");
    let iban = "DE89 3704 0044 0532 0130 00";

    pg::create_mandate(
        &pool,
        TENANT,
        Some(&key),
        pg::CreateMandateRequest {
            malo_id: malo.clone(),
            lf_mp_id: "LF1".to_owned(),
            iban: iban.to_owned(),
            bic: None,
            kontoinhaber: Some("Erika Mustermann".to_owned()),
            mandatsref: uniq("MND"),
            sequence_type: "FRST".to_owned(),
            scheme: "CORE".to_owned(),
            signed_at: "2026-01-15".to_owned(),
            debtor_address: accountingd::sepa::AddressParts {
                town: Some("Berlin".to_owned()),
                country: Some("DE".to_owned()),
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();

    // The CAMT.054 lookup, verbatim — a bank statement quotes the IBAN without
    // spaces, so the stored hash must be over the normalised form.
    let hit: Option<(String, String)> = sqlx::query_as(
        "SELECT malo_id, mp_id FROM accounts WHERE iban_hash = $1 AND tenant = $2 LIMIT 1",
    )
    .bind(accountingd::ledger::iban_hash(
        Some(&key),
        "de89370400440532013000",
    ))
    .bind(TENANT)
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(
        hit,
        Some((malo.clone(), "LF1".to_owned())),
        "the mandate's IBAN must resolve the account"
    );

    // A different key must not match — the hash is keyed, not a plain digest.
    let other = accountingd::ledger::iban_hash_key("other-secret");
    let miss: Option<String> = sqlx::query_scalar(
        "SELECT malo_id FROM accounts WHERE iban_hash = $1 AND tenant = $2 LIMIT 1",
    )
    .bind(accountingd::ledger::iban_hash(
        Some(&other),
        "DE89370400440532013000",
    ))
    .bind(TENANT)
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(miss, None);
}

/// Updating an account's IBAN re-keys the lookup hash along with it — otherwise
/// a customer who changes bank stops matching after the first statement.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn changing_the_iban_rekeys_the_lookup_hash() {
    let (pool, _ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let key = accountingd::ledger::iban_hash_key("test-secret");
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();

    pg::update_account_tenanted(
        &pool,
        &malo,
        "LF1",
        TENANT,
        Some(&key),
        pg::UpdateAccountRequest {
            iban: Some("DE02120300000000202051".to_owned()),
            mandatsref: None,
            abschlag_ct: None,
            billing_day: None,
            address: Default::default(),
        },
    )
    .await
    .unwrap();

    let stored: Option<String> =
        sqlx::query_scalar("SELECT iban_hash FROM accounts WHERE malo_id = $1 AND tenant = $2")
            .bind(&malo)
            .bind(TENANT)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored,
        Some(accountingd::ledger::iban_hash(
            Some(&key),
            "DE02120300000000202051"
        ))
    );

    // An unrelated field update leaves the hash intact (COALESCE, not overwrite).
    pg::update_account_tenanted(
        &pool,
        &malo,
        "LF1",
        TENANT,
        None,
        pg::UpdateAccountRequest {
            iban: None,
            mandatsref: None,
            abschlag_ct: Some(9_900),
            billing_day: None,
            address: Default::default(),
        },
    )
    .await
    .unwrap();
    let after: Option<String> =
        sqlx::query_scalar("SELECT iban_hash FROM accounts WHERE malo_id = $1 AND tenant = $2")
            .bind(&malo)
            .bind(TENANT)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(after, stored, "an Abschlag update must not clear the hash");
}

// ── Jahresabschluss settlement ────────────────────────────────────────────────

/// The settlement is the year's whole Kontokorrent movement, so it cannot miss
/// a Buchungsart. Direct payments, chargebacks and the Abschlag pair all reach
/// it — and the figure it produces is by construction the balance it settles.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_settlement_equals_the_balance_it_settles() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    let d = date!(2026 - 06 - 15);

    let post = async |kind: &str, amount: i64, key: String| {
        pg::post_entry(
            &ledger,
            &pool,
            TENANT,
            &malo,
            "LF1",
            kind,
            amount,
            &key,
            None,
            None,
            d,
            d,
            Some(kind),
            None,
        )
        .await
        .unwrap();
    };

    // 1200.00 billed gross; 1100.00 demanded as advances and discharged by that
    // invoice; 1100.00 collected, of which 100.00 bounced; 200.00 paid directly.
    post("RECHNUNG", 120_000, uniq("inv")).await;
    post("ABSCHLAG", 110_000, uniq("abs")).await;
    post("ABSCHLAG_VERRECHNUNG", -110_000, uniq("ver")).await;
    post("ZAHLUNG", -110_000, uniq("col")).await;
    post("BANKRUECKLAST", 10_000, uniq("ret")).await;
    post("ZAHLUNG", -20_000, uniq("pay")).await;

    let sums = ledger.year_kind_sums("LF1", &malo, 2026).await.unwrap();
    let s = accountingd::handlers::JahresabschlussSums::from_kind_sums(&sums);

    assert_eq!(s.rechnung_sum, 120_000);
    assert_eq!(s.abschlag_sum, 0, "demanded and then discharged");
    assert_eq!(
        s.zahlung_sum, -120_000,
        "1100 collected + 200 direct − 100 charged back"
    );
    assert_eq!(s.settlement_ct, 0, "ausgeglichen");
    assert_eq!(
        s.settlement_ct,
        ledger.balance_ct("LF1", &malo).await.unwrap(),
        "the settlement must equal the Kontokorrent balance it settles"
    );
    assert_eq!(
        s.rechnung_sum + s.abschlag_sum + s.zahlung_sum + s.verzugsschaden_sum + s.sonstige_sum,
        s.settlement_ct,
        "the buckets partition the total"
    );
}

// ── SEPA collection lifecycle: pain.008 → pain.002 / camt → pain.007 ─────────

/// Build a one-mandate collection run and persist it with its entries.
///
/// Returns `(run_id, entry, malo)`. The mandate carries a structured address so
/// the emitted pain.008 also exercises the `PstlAdr` path end to end.
async fn seed_collection(
    pool: &PgPool,
    collection_date: time::Date,
    amount_ct: i64,
) -> (Uuid, pg::CollectionEntryRow, String) {
    let malo = uniq("MALO");
    let mandatsref = uniq("MND");
    pg::create_mandate(
        pool,
        TENANT,
        None,
        pg::CreateMandateRequest {
            malo_id: malo.clone(),
            lf_mp_id: "LF1".to_owned(),
            iban: "DE89370400440532013000".to_owned(),
            bic: Some("COBADEFFXXX".to_owned()),
            kontoinhaber: Some("Erika Mustermann".to_owned()),
            mandatsref: mandatsref.clone(),
            sequence_type: "RCUR".to_owned(),
            scheme: "CORE".to_owned(),
            signed_at: "2024-01-15".to_owned(),
            debtor_address: accountingd::sepa::AddressParts {
                town: Some("Hamburg".to_owned()),
                country: Some("DE".to_owned()),
                street: Some("Deichstrasse".to_owned()),
                building_number: Some("7".to_owned()),
                post_code: Some("20459".to_owned()),
                country_subdivision: None,
            },
        },
    )
    .await
    .unwrap();

    let mandates = pg::list_active_mandates(pool, TENANT, 100).await.unwrap();
    let mandate = mandates
        .into_iter()
        .find(|m| m.mandatsref == mandatsref)
        .expect("the mandate we just created");
    let creditor_address = accountingd::sepa::AddressParts {
        town: Some("Berlin".to_owned()),
        country: Some("DE".to_owned()),
        ..Default::default()
    };
    let run = accountingd::sepa::build_pain_008(
        &accountingd::sepa::CreditorIdentity {
            iban: "DE89370400440532013000",
            name: "Test Energie GmbH",
            creditor_id: "DE98ZZZ09999999999",
            address: Some(&creditor_address),
        },
        collection_date,
        &[(&mandate, amount_ct)],
        Default::default(),
    )
    .expect("pain.008 builds");
    assert!(
        run.xml.contains("<TwnNm>Hamburg</TwnNm>"),
        "the mandate's structured address reaches the wire"
    );

    let run_id = pg::persist_sepa_collection(pool, TENANT, collection_date, &run)
        .await
        .unwrap();
    let entry = pg::find_collection_entry_by_e2e(pool, TENANT, &mandatsref)
        .await
        .unwrap()
        .expect("the collected entry is persisted");
    (run_id, entry, malo)
}

/// A recall is a request, and only its answer closes the collection.
///
/// The camt.055 leaves the entries `SUBMITTED`: until the bank answers, the
/// money may still move, and a receivable marked settled-or-cancelled on the
/// strength of an unanswered request is a receivable nobody chases. The
/// camt.029 is what decides — `CNCL` closes them `RECALLED`, `RJCR` leaves them
/// exactly as they were.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_recall_closes_a_collection_only_once_the_bank_accepts_it() {
    let (pool, _ledger, _pg) = setup().await;
    let d = date!(2026 - 09 - 25);
    let (run_id, entry, _malo) = seed_collection(&pool, d, 4_200).await;

    let targets = pg::recallable_entries(&pool, TENANT, run_id)
        .await
        .expect("recallable entries");
    let target = targets
        .iter()
        .find(|t| t.end_to_end_id == entry.end_to_end_id)
        .expect("the seeded collection");
    assert_eq!(target.status, "SUBMITTED");

    let recall = accountingd::sepa::build_camt_055(
        "Test Energie GmbH",
        "MARKDEF1100",
        &entry.msg_id,
        Default::default(),
        &accountingd::sepa::RecallScope::Entries(&[accountingd::sepa::RecallEntry {
            end_to_end_id: &target.end_to_end_id,
            payment_info_id: &target.payment_info_id,
            amount_ct: target.amount_ct,
        }]),
        accountingd::sepa::CancellationReason::Upay,
    )
    .expect("camt.055 builds");
    assert_eq!(recall.entry_count, 1);
    assert_eq!(recall.total_ct, Some(4_200));

    pg::record_sepa_recall(&pool, TENANT, run_id, &recall, "UPAY", Some("dpo"))
        .await
        .expect("record the recall");

    // Still in flight: the request alone changes nothing about the collection.
    let after_request = pg::recallable_entries(&pool, TENANT, run_id)
        .await
        .expect("entries");
    assert_eq!(
        after_request[0].status, "SUBMITTED",
        "an unanswered recall must not close the collection"
    );

    // A refusal leaves it that way too.
    let rejected = pg::resolve_sepa_recall(
        &pool,
        TENANT,
        &recall.assignment_id,
        "REJECTED",
        Some("RJCR"),
        "<Document/>",
    )
    .await
    .expect("resolve")
    .expect("the recall is found by its Assgnmt/Id");
    assert_eq!(rejected.status, "REJECTED");
    assert!(rejected.resolved_at.is_some());
    let after_refusal = pg::recallable_entries(&pool, TENANT, run_id)
        .await
        .expect("entries");
    assert_eq!(after_refusal[0].status, "SUBMITTED");

    // Acceptance is what closes it, and only what the recall named.
    let closed = pg::mark_entries_recalled(
        &pool,
        TENANT,
        run_id,
        Some(std::slice::from_ref(&entry.end_to_end_id)),
        "camt.029 CNCL",
    )
    .await
    .expect("close the recalled collections");
    assert_eq!(closed, 1);
    let after_accept = pg::recallable_entries(&pool, TENANT, run_id)
        .await
        .expect("entries");
    assert_eq!(after_accept[0].status, "RECALLED");

    // An answer to a case this tenant never opened is not applied to anything.
    let unknown = pg::resolve_sepa_recall(
        &pool,
        TENANT,
        "RC-does-not-exist",
        "ACCEPTED",
        None,
        "<Document/>",
    )
    .await
    .expect("resolve");
    assert!(unknown.is_none());
}

/// A pain.008 the bank already has must not be rebuilt underneath it.
///
/// The N-5 scheduler is a daily loop over every replica. `LOCK_SEPA_N5`
/// serialises it, but a lost lock or a same-day restart still reaches
/// `persist_sepa_collection`, so that function has to refuse rather than upsert.
/// The stored XML and entries are the only record of what was submitted:
/// overwrite them and the pain.002 that comes back names an `EndToEndId` no row
/// carries, so the rejection is unattributable and the receivable stays open
/// with nothing pointing at it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_dispatched_collection_run_is_frozen() {
    let (pool, _ledger, _pg) = setup().await;
    let d = date!(2026 - 08 - 25);
    let (run_id, entry, _malo) = seed_collection(&pool, d, 9_900).await;

    let creditor_address = accountingd::sepa::AddressParts {
        town: Some("Berlin".to_owned()),
        country: Some("DE".to_owned()),
        ..Default::default()
    };
    let mandates = pg::list_active_mandates(&pool, TENANT, 100).await.unwrap();
    let mandate = mandates
        .into_iter()
        .find(|m| m.mandatsref == entry.mandatsref)
        .expect("the seeded mandate");
    // A *different* amount, which is what a second builder produces after an
    // Abschlag changed — and what would silently replace the submitted row.
    let rebuild = |amount_ct: i64| {
        accountingd::sepa::build_pain_008(
            &accountingd::sepa::CreditorIdentity {
                iban: "DE89370400440532013000",
                name: "Test Energie GmbH",
                creditor_id: "DE98ZZZ09999999999",
                address: Some(&creditor_address),
            },
            d,
            &[(&mandate, amount_ct)],
            Default::default(),
        )
        .expect("pain.008 builds")
    };

    // While the run is still PENDING a rebuild is allowed — that is how a batch
    // corrected before submission replaces its own stale entries.
    assert_eq!(
        pg::persist_sepa_collection(&pool, TENANT, d, &rebuild(9_900))
            .await
            .unwrap(),
        run_id,
        "a PENDING run is regenerated in place"
    );

    // Claim it for dispatch, exactly as the scheduler does.
    let mut tx = pool.begin().await.unwrap();
    assert!(
        pg::mark_sepa_collection_dispatched(&mut *tx, run_id)
            .await
            .unwrap(),
        "the run is claimed"
    );
    tx.commit().await.unwrap();

    let err = pg::persist_sepa_collection(&pool, TENANT, d, &rebuild(4_200))
        .await
        .expect_err("a dispatched run must refuse a rebuild");
    assert!(
        err.downcast_ref::<pg::SepaRunAlreadyDispatched>().is_some(),
        "the refusal is typed, so a caller can tell it from a storage fault: {err}"
    );

    // And the submitted amount still stands.
    let after = pg::find_collection_entry_by_e2e(&pool, TENANT, &entry.mandatsref)
        .await
        .unwrap()
        .expect("the original entry survives");
    assert_eq!(
        after.amount_ct, 9_900,
        "the entry the bank was given must not be rewritten"
    );
}

/// The run row is the archive; the entry rows are what attributes a bank reply.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn collection_run_persists_its_entries() {
    let (pool, _ledger, _pg) = setup().await;
    let d = date!(2026 - 07 - 25);
    let (run_id, entry, malo) = seed_collection(&pool, d, 12_000).await;

    assert_eq!(entry.run_id, run_id);
    assert_eq!(entry.amount_ct, 12_000);
    assert_eq!(entry.status, "SUBMITTED");
    assert_eq!(entry.sequence_type, "RCUR");
    assert_eq!(entry.collection_date, d);
    assert_eq!(entry.msg_id, "DD-2026-07-25");
    assert_eq!(entry.payment_info_id, "DD-2026-07-25-CORE-RCUR");
    assert_eq!(entry.malo_id.as_deref(), Some(malo.as_str()));
    // The IBAN is reached through the mandate, not duplicated onto the entry,
    // so GDPR erasure keeps working from one place.
    assert_eq!(entry.debtor_iban.as_deref(), Some("DE89370400440532013000"));
    assert_eq!(entry.mandate_signed_at, Some(date!(2024 - 01 - 15)));

    let listed = pg::list_collection_entries(&pool, TENANT, Some("SUBMITTED"), Some(&malo), 10)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].entry_id, entry.entry_id);
}

/// Regenerating a run for the same collection date replaces its entries.
///
/// A stale entry from a superseded batch would claim a collection that is not in
/// the file the bank received — and would then be reversible.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn regenerating_a_run_replaces_its_entries() {
    let (pool, _ledger, _pg) = setup().await;
    let d = date!(2026 - 08 - 10);
    let (run_id, entry, _malo) = seed_collection(&pool, d, 5_000).await;

    // A second mandate collected on the same date supersedes the first run.
    let (run_id2, entry2, _malo2) = seed_collection(&pool, d, 7_000).await;
    assert_eq!(run_id, run_id2, "one run per (tenant, collection_date)");

    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sepa_collection_entries WHERE run_id = $1")
            .bind(run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 1, "the superseded batch's entries are gone");
    assert_eq!(entry2.amount_ct, 7_000);
    assert!(
        pg::fetch_collection_entry(&pool, entry.entry_id, TENANT)
            .await
            .unwrap()
            .is_none(),
        "the first run's entry no longer exists"
    );
}

/// A status only advances out of `SUBMITTED` once.
///
/// A settled collection that is later returned is a separate R-transaction; a
/// second pain.002 for an entry that already moved on must not rewrite history.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn collection_status_advances_once() {
    let (pool, _ledger, _pg) = setup().await;
    let (_run_id, entry, _malo) = seed_collection(&pool, date!(2026 - 09 - 05), 9_900).await;

    assert!(
        pg::set_collection_entry_status(&pool, entry.entry_id, "SETTLED", None)
            .await
            .unwrap()
    );
    assert!(
        !pg::set_collection_entry_status(&pool, entry.entry_id, "REJECTED", Some("AC01"))
            .await
            .unwrap(),
        "a settled collection is not re-opened by a second report"
    );
    let after = pg::fetch_collection_entry(&pool, entry.entry_id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.status, "SETTLED");
}

/// A settled collection can be reversed exactly once, and the reversal restates
/// the original transaction reference from stored data.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn reversal_is_recorded_once_per_collection() {
    let (pool, ledger, _pg) = setup().await;
    let d = date!(2026 - 10 - 02);
    let (_run_id, entry, malo) = seed_collection(&pool, d, 12_000).await;
    pg::set_collection_entry_status(&pool, entry.entry_id, "SETTLED", None)
        .await
        .unwrap();
    let entry = pg::fetch_collection_entry(&pool, entry.entry_id, TENANT)
        .await
        .unwrap()
        .unwrap();

    let creditor = accountingd::sepa::CreditorIdentity {
        iban: "DE89370400440532013000",
        name: "Test Energie GmbH",
        creditor_id: "DE98ZZZ09999999999",
        address: None,
    };
    let reversal = accountingd::sepa::build_pain_007(
        &creditor,
        &[accountingd::sepa::ReversalRequest {
            original_msg_id: &entry.msg_id,
            original_payment_info_id: &entry.payment_info_id,
            original_end_to_end_id: &entry.end_to_end_id,
            original_amount_ct: entry.amount_ct,
            reversed_amount_ct: None,
            reason: accountingd::sepa::ReversalReason::Am05,
            mandate_ref: &entry.mandatsref,
            mandate_signed_at: entry.mandate_signed_at.unwrap(),
            collection_date: entry.collection_date,
            sequence_type: &entry.sequence_type,
            scheme: &entry.scheme,
            debtor_name: entry.debtor_name.as_deref().unwrap(),
            debtor_iban: entry.debtor_iban.as_deref().unwrap(),
            debtor_bic: entry.debtor_bic.as_deref(),
        }],
        Default::default(),
    )
    .expect("pain.007 builds from stored data alone");
    assert!(reversal.xml.contains(&entry.msg_id));
    assert!(reversal.xml.contains(&entry.mandatsref));

    // The compensating entry re-opens the receivable: the money leaves the bank
    // account again, so what the collection discharged is owed once more.
    let ledger_id = pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "SEPA_STORNO",
        entry.amount_ct,
        &format!("sepa-reversal:{}", entry.entry_id),
        None,
        Some(&entry.end_to_end_id),
        d,
        d,
        Some("pain.007 Storno"),
        None,
    )
    .await
    .unwrap();

    let id = pg::record_sepa_reversal(
        &pool,
        TENANT,
        &entry,
        &reversal,
        entry.amount_ct,
        "AM05",
        Some(ledger_id),
        Some("operator@example.test"),
    )
    .await
    .unwrap();
    assert!(!id.is_nil());

    // The unique index on collection_entry_id is what stops a second request
    // refunding the same collection twice.
    assert!(
        pg::record_sepa_reversal(
            &pool,
            TENANT,
            &entry,
            &reversal,
            entry.amount_ct,
            "AM05",
            Some(ledger_id),
            None,
        )
        .await
        .is_err(),
        "a second reversal of the same collection must be refused"
    );

    assert_eq!(
        ledger.balance_ct("LF1", &malo).await.unwrap(),
        12_000,
        "the reversal re-opens the receivable"
    );
}

/// `bank_import_log` keeps the bank's own batch attribution.
///
/// `Btch/PmtInfId` is what matches a booked collection back to the group that
/// was submitted, without guessing from amounts and dates.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn bank_import_records_the_batch_attribution() {
    let (pool, _ledger, _pg) = setup().await;
    let txn = uniq("acctsvcr");
    pg::record_bank_import(
        &pool,
        TENANT,
        &pg::BankImport {
            bank_transaction_id: &txn,
            amount_ct: 12_000,
            iban: Some("DE89370400440532013000"),
            value_date: date!(2026 - 07 - 27),
            ledger_entry_id: Uuid::new_v4(),
            payment_info_id: Some("DD-2026-07-25-CORE-RCUR"),
            end_to_end_id: Some("MND-000123"),
        },
    )
    .await
    .unwrap();

    let (pmt_inf, e2e): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT payment_info_id, end_to_end_id FROM bank_import_log \
         WHERE tenant = $1 AND bank_transaction_id = $2",
    )
    .bind(TENANT)
    .bind(&txn)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pmt_inf.as_deref(), Some("DD-2026-07-25-CORE-RCUR"));
    assert_eq!(e2e.as_deref(), Some("MND-000123"));
}

/// An account's postal address round-trips through the update path.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn account_postal_address_round_trips() {
    let (pool, _ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    pg::update_account_tenanted(
        &pool,
        &malo,
        "LF1",
        TENANT,
        None,
        pg::UpdateAccountRequest {
            iban: None,
            mandatsref: None,
            abschlag_ct: None,
            billing_day: None,
            address: accountingd::sepa::AddressParts {
                town: Some("Leipzig".to_owned()),
                country: Some("DE".to_owned()),
                street: Some("Karl-Liebknecht-Strasse".to_owned()),
                building_number: Some("3".to_owned()),
                post_code: Some("04107".to_owned()),
                country_subdivision: Some("SN".to_owned()),
            },
        },
    )
    .await
    .unwrap();

    let acct = pg::fetch_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap();
    let address = acct.postal_address();
    assert_eq!(address.town.as_deref(), Some("Leipzig"));
    assert_eq!(address.country.as_deref(), Some("DE"));
    let postal = address
        .to_postal_address()
        .expect("a complete address builds")
        .expect("some address");
    assert_eq!(postal.town_name(), "Leipzig");
    assert_eq!(postal.country(), "DE");

    // An omitted part leaves the stored value alone — the same COALESCE shape
    // every other field on this request has.
    pg::update_account_tenanted(
        &pool,
        &malo,
        "LF1",
        TENANT,
        None,
        pg::UpdateAccountRequest {
            iban: None,
            mandatsref: None,
            abschlag_ct: Some(4_200),
            billing_day: None,
            address: Default::default(),
        },
    )
    .await
    .unwrap();
    let acct = pg::fetch_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(acct.abschlag_ct, 4_200);
    assert_eq!(
        acct.postal_address().town.as_deref(),
        Some("Leipzig"),
        "an unrelated update must not erase the address"
    );
}

// ── Resolving an incoming payment to an account ──────────────────────────────

/// The counterparty IBAN is the strongest evidence and is used first.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn payment_resolves_by_counterparty_iban() {
    let (pool, _ledger, _pg) = setup().await;
    let key = accountingd::ledger::iban_hash_key("test-secret");
    let iban = "DE89370400440532013000";
    let malo = uniq("MALO");
    pg::create_mandate(
        &pool,
        TENANT,
        Some(&key),
        pg::CreateMandateRequest {
            malo_id: malo.clone(),
            lf_mp_id: "LF1".to_owned(),
            iban: iban.to_owned(),
            bic: None,
            kontoinhaber: Some("Erika Mustermann".to_owned()),
            mandatsref: uniq("MND"),
            sequence_type: "FRST".to_owned(),
            scheme: "CORE".to_owned(),
            signed_at: "2026-01-15".to_owned(),
            debtor_address: Default::default(),
        },
    )
    .await
    .unwrap();

    let hit = pg::resolve_account_for_payment(
        &pool,
        TENANT,
        pg::PaymentClues {
            iban_hash: Some(&accountingd::ledger::iban_hash(Some(&key), iban)),
            end_to_end_id: None,
            remittance: None,
        },
    )
    .await
    .unwrap()
    .expect("the mandate's IBAN resolves the account");
    assert_eq!(hit.malo_id, malo);
    assert_eq!(hit.matched_by, "iban");
}

/// One IBAN funding two Marktlokationen is the ordinary case, not an anomaly —
/// a household pays for its Strom and its Gas from one account. The bank has
/// then said *who* paid and not *what for*, so the IBAN rung names no single
/// receivable and the ladder falls through to the Verwendungszweck.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_shared_iban_falls_through_instead_of_guessing() {
    let (pool, _ledger, _pg) = setup().await;
    let key = accountingd::ledger::iban_hash_key("test-secret");
    let iban = "DE89370400440532013000";
    let strom = uniq_malo();
    let gas = uniq_malo();
    for malo in [&strom, &gas] {
        pg::create_mandate(
            &pool,
            TENANT,
            Some(&key),
            pg::CreateMandateRequest {
                malo_id: malo.clone(),
                lf_mp_id: "LF1".to_owned(),
                iban: iban.to_owned(),
                bic: None,
                kontoinhaber: Some("Erika Mustermann".to_owned()),
                mandatsref: uniq("MND"),
                sequence_type: "FRST".to_owned(),
                scheme: "CORE".to_owned(),
                signed_at: "2026-01-15".to_owned(),
                debtor_address: Default::default(),
            },
        )
        .await
        .unwrap();
    }
    let hash = accountingd::ledger::iban_hash(Some(&key), iban);

    // The IBAN alone: two accounts, so no booking.
    assert!(
        pg::resolve_account_for_payment(
            &pool,
            TENANT,
            pg::PaymentClues {
                iban_hash: Some(&hash),
                end_to_end_id: None,
                remittance: None,
            },
        )
        .await
        .unwrap()
        .is_none(),
        "booking one of two accounts would leave the other receivable open"
    );

    // The same payment with the MaLo-ID in the Verwendungszweck resolves.
    let hit = pg::resolve_account_for_payment(
        &pool,
        TENANT,
        pg::PaymentClues {
            iban_hash: Some(&hash),
            end_to_end_id: None,
            remittance: Some(&format!("Abschlag {gas}")),
        },
    )
    .await
    .unwrap()
    .expect("the Verwendungszweck separates the two accounts");
    assert_eq!(hit.malo_id, gas);
    assert_eq!(hit.matched_by, "remittance_token");
}

/// A payment from an account nobody has on file still books, when the reference
/// names the customer.
///
/// This is the single biggest reconciliation gap in a retail ledger: a customer
/// paying from a spouse's, an employer's, or a second account produces a
/// transaction with an unknown IBAN. Matching on the IBAN alone loses it, and
/// the receivable stays open against someone who has already paid.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn payment_from_a_stranger_iban_resolves_by_reference() {
    let (pool, _ledger, _pg) = setup().await;
    let key = accountingd::ledger::iban_hash_key("test-secret");
    let malo = uniq_malo();
    let mandatsref = uniq("MND");
    pg::create_mandate(
        &pool,
        TENANT,
        Some(&key),
        pg::CreateMandateRequest {
            malo_id: malo.clone(),
            lf_mp_id: "LF1".to_owned(),
            iban: "DE89370400440532013000".to_owned(),
            bic: None,
            kontoinhaber: Some("Erika Mustermann".to_owned()),
            mandatsref: mandatsref.clone(),
            sequence_type: "RCUR".to_owned(),
            scheme: "CORE".to_owned(),
            signed_at: "2026-01-15".to_owned(),
            debtor_address: Default::default(),
        },
    )
    .await
    .unwrap();

    // The spouse's account — a valid IBAN that hashes to nothing on file.
    let stranger = accountingd::ledger::iban_hash(Some(&key), "DE02120300000000202051");
    let hit = pg::resolve_account_for_payment(
        &pool,
        TENANT,
        pg::PaymentClues {
            iban_hash: Some(&stranger),
            end_to_end_id: None,
            remittance: Some(&format!("Abschlag Strom {mandatsref} Danke")),
        },
    )
    .await
    .unwrap()
    .expect("the Mandatsreferenz in the reference identifies the account");
    assert_eq!(hit.malo_id, malo);
    assert_eq!(hit.matched_by, "remittance_token");

    // The MaLo-ID works the same way.
    let hit = pg::resolve_account_for_payment(
        &pool,
        TENANT,
        pg::PaymentClues {
            iban_hash: Some(&stranger),
            end_to_end_id: None,
            remittance: Some(&format!("Zahlung fuer {malo}")),
        },
    )
    .await
    .unwrap()
    .expect("the MaLo-ID in the reference identifies the account");
    assert_eq!(hit.malo_id, malo);
}

/// The free-text rung matches whole tokens only, never substrings.
///
/// A `LIKE '%…%'` scan would match a Mandatsreferenz that merely happens to be a
/// prefix of another and book a stranger's payment onto a customer's account.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn reference_matching_is_exact_token_not_substring() {
    let (pool, _ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let mandatsref = uniq("MND");
    pg::create_mandate(
        &pool,
        TENANT,
        None,
        pg::CreateMandateRequest {
            malo_id: malo.clone(),
            lf_mp_id: "LF1".to_owned(),
            iban: "DE89370400440532013000".to_owned(),
            bic: None,
            kontoinhaber: None,
            mandatsref: mandatsref.clone(),
            sequence_type: "RCUR".to_owned(),
            scheme: "CORE".to_owned(),
            signed_at: "2026-01-15".to_owned(),
            debtor_address: Default::default(),
        },
    )
    .await
    .unwrap();

    // A longer reference that *contains* the stored one as a prefix belongs to
    // somebody else. A substring match would book this onto the wrong account.
    let longer = format!("{mandatsref}9");
    assert!(
        pg::resolve_account_for_payment(
            &pool,
            TENANT,
            pg::PaymentClues {
                iban_hash: None,
                end_to_end_id: None,
                remittance: Some(&format!("Zahlung {longer}")),
            },
        )
        .await
        .unwrap()
        .is_none(),
        "a reference that merely contains the stored one must not match"
    );
}

/// A reference naming two customers is not guessed at.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn ambiguous_reference_resolves_to_nothing() {
    let (pool, _ledger, _pg) = setup().await;
    let a = uniq_malo();
    let b = uniq_malo();
    for malo in [&a, &b] {
        pg::upsert_account(&pool, malo, "LF1", TENANT)
            .await
            .unwrap();
    }
    assert!(
        pg::resolve_account_for_payment(
            &pool,
            TENANT,
            pg::PaymentClues {
                iban_hash: None,
                end_to_end_id: None,
                remittance: Some(&format!("Sammelzahlung {a} {b}")),
            },
        )
        .await
        .unwrap()
        .is_none(),
        "two accounts named means neither can be booked"
    );
}

/// A returned collection is attributed by the EndToEndId the bank echoes back,
/// even when the debtor's stored IBAN has since changed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn return_resolves_by_end_to_end_id() {
    let (pool, _ledger, _pg) = setup().await;
    let d = date!(2026 - 11 - 20);
    let (_run_id, entry, malo) = seed_collection(&pool, d, 8_800).await;

    let hit = pg::resolve_account_for_payment(
        &pool,
        TENANT,
        pg::PaymentClues {
            // The bank reported no counterparty IBAN at all.
            iban_hash: None,
            end_to_end_id: Some(&entry.end_to_end_id),
            remittance: None,
        },
    )
    .await
    .unwrap()
    .expect("the collection's EndToEndId identifies the account");
    assert_eq!(hit.malo_id, malo);
    assert_eq!(hit.matched_by, "end_to_end_id");
}

/// Tokenisation keeps whole identifiers and the separator-stripped whole text.
#[test]
fn remittance_tokens_cover_both_spellings() {
    let tokens = pg::remittance_tokens("RF18 5390 0754 7034");
    assert!(
        tokens.contains(&"RF18539007547034".to_owned()),
        "an RF reference keyed in groups must also be looked up whole: {tokens:?}"
    );
    // Fragments under four characters carry no identifying power.
    assert!(!tokens.iter().any(|t| t.len() < 4));

    // The two-word run is what matches a Mandatsreferenz stored as `MND-000123`.
    let tokens = pg::remittance_tokens("Abschlag 07/2026 MND-000123, danke!");
    assert!(tokens.contains(&"MND000123".to_owned()), "{tokens:?}");
    assert!(tokens.contains(&"000123".to_owned()));
    assert!(tokens.contains(&"ABSCHLAG".to_owned()));
    // Runs longer than four words are sentences, not identifiers.
    assert!(!tokens.contains(&"ABSCHLAG072026MND000123DANKE".to_owned()));
}

// ── Jahresabschluss automation (§ 40b Abs. 1 EnWG) ────────────────────────────

/// The annual worker settles exactly the accounts with no settlement for the
/// year, keyed on the absence of a `jahresabschluss_runs` row — the same table
/// the endpoint's idempotency guard writes, so a manual `POST` and the worker
/// cannot disagree about what is outstanding.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_annual_sweep_settles_each_account_once() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    let other = uniq("MALO");
    pg::upsert_account(&pool, &other, "LF1", TENANT)
        .await
        .unwrap();

    let due = |year: i16| {
        let pool = pool.clone();
        async move {
            pg::list_jahresabschluss_candidates(&pool, TENANT, year, 100)
                .await
                .unwrap()
                .into_iter()
                .map(|(m, _)| m)
                .collect::<Vec<_>>()
        }
    };
    let before = due(2026).await;
    assert!(before.contains(&malo) && before.contains(&other));

    // Settle one — a balanced year, so no money moves and no IBAN is needed.
    pg::record_jahresabschluss(&pool, TENANT, &malo, 2026, 0, 0, 0, None, None)
        .await
        .unwrap();

    let after = due(2026).await;
    assert!(
        !after.contains(&malo),
        "a settled account drops out of the candidate set"
    );
    assert!(after.contains(&other), "an unsettled one still is");
    assert!(
        due(2025).await.contains(&malo),
        "the guard is per year — 2025 is still outstanding"
    );

    // An anonymised account is excluded: GDPR Art. 17 destroyed the attribution
    // a settlement would be addressed to.
    sqlx::query("UPDATE accounts SET anonymized_at = now() WHERE malo_id = $1 AND tenant = $2")
        .bind(&other)
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    assert!(!due(2026).await.contains(&other));

    // And the ledger is untouched by any of this.
    assert_eq!(ledger.balance_ct("LF1", &malo).await.unwrap(), 0);
}

/// The settlement runs end to end against a real ledger: a balanced year books
/// no entry, records its run, and announces itself — whatever the outcome.
///
/// The announcement is the point. `de.mako.accounting.erstattung.faellig` fires only
/// on a refund *and* only with an ERP webhook, so anything downstream of the
/// annual cycle had to poll `jahresabschluss_runs` to notice a Nachzahlung or a
/// balanced year had happened at all.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_committed_settlement_announces_itself() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    pg::upsert_account(&pool, &malo, TENANT, TENANT)
        .await
        .unwrap();
    let d = date!(2026 - 03 - 01);
    // Billed and paid in full: ausgeglichen, so no money moves and no IBAN is
    // needed — and the refund event does not fire, which is the whole point.
    for (kind, amount, key) in [("RECHNUNG", 120_000, "inv"), ("ZAHLUNG", -120_000, "pay")] {
        pg::post_entry(
            &ledger,
            &pool,
            TENANT,
            &malo,
            TENANT,
            kind,
            amount,
            &uniq(key),
            None,
            None,
            d,
            d,
            Some(kind),
            None,
        )
        .await
        .unwrap();
    }

    // A minimal config: every other field is optional, and a balanced year
    // touches none of the SEPA or makod ones.
    let cfg: std::sync::Arc<accountingd::config::AccountingdConfig> = std::sync::Arc::new(
        serde_json::from_value(serde_json::json!({
            "database": { "url": "unused-by-this-path" },
            "tenant":   TENANT,
            "lf_mp_id": TENANT,
        }))
        .expect("a minimal accountingd config deserialises"),
    );
    let q = accountingd::handlers::JahresabschlussQuery {
        lf_mp_id: Some(TENANT.to_owned()),
        year: Some(2026),
        dry_run: Some(false),
    };
    let ledger_arc = std::sync::Arc::new(ledger);
    let body = accountingd::handlers::settle_jahresabschluss(&pool, &ledger_arc, &cfg, &malo, &q)
        .await
        .expect("a balanced year settles");
    assert_eq!(body["action"], "AUSGEGLICHEN");
    assert_eq!(body["settlement_ct"], 0);
    assert_eq!(body["committed"], true);

    let announced: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox WHERE ce_type = $1 AND event_id = $2",
    )
    .bind(mako_events::accounting::JAHRESABSCHLUSS_ABGESCHLOSSEN)
    .bind(format!("jahresabschluss:{malo}:2026"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(announced, 1, "every committed settlement announces itself");

    // Idempotent: the second call returns the prior result and enqueues nothing.
    let again = accountingd::handlers::settle_jahresabschluss(&pool, &ledger_arc, &cfg, &malo, &q)
        .await
        .expect("re-run");
    assert_eq!(again["already_settled"], true);
    let announced: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox WHERE ce_type = $1 AND event_id = $2",
    )
    .bind(mako_events::accounting::JAHRESABSCHLUSS_ABGESCHLOSSEN)
    .bind(format!("jahresabschluss:{malo}:2026"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(announced, 1, "and does not announce a second time");
}

/// A payment consumer can fetch the issued XML only with its own tenant's SEPA authority.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn refund_webhooks_reference_a_tenant_scoped_bank_document() {
    use accountingd::handlers::{SepaFormat, get_sepa_document};
    use axum::{Extension, extract::Path, response::IntoResponse};
    use mako_service::{
        cedar::CedarEnforcer,
        oidc::{Claims, JwtClaims},
    };
    use std::sync::Arc;
    let (pool, ledger, _db) = setup().await;
    let malo = "51238696012";
    let iban = "DE02120300000000202051";
    pg::upsert_account(&pool, malo, TENANT, TENANT)
        .await
        .unwrap();
    let key = accountingd::ledger::iban_hash_key("test-secret");
    pg::update_account_tenanted(
        &pool,
        malo,
        TENANT,
        TENANT,
        Some(&key),
        pg::UpdateAccountRequest {
            iban: Some(iban.into()),
            mandatsref: None,
            abschlag_ct: None,
            billing_day: None,
            address: Default::default(),
        },
    )
    .await
    .unwrap();
    let d = date!(2026 - 03 - 01);
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        malo,
        TENANT,
        "ZAHLUNG",
        -1200,
        "customer-payment",
        None,
        None,
        d,
        d,
        Some("ZAHLUNG"),
        None,
    )
    .await
    .unwrap();
    let config =
        |tenant: &str| {
            Arc::new(serde_json::from_value::<accountingd::config::AccountingdConfig>(
        serde_json::json!({"database":{"url":"unused"}, "tenant":tenant, "lf_mp_id": TENANT,
          "creditor_name":"Utility", "creditor_iban":"DE89370400440532013000",
          "erp_webhook_url":"https://erp.example/events"})).unwrap())
        };
    let q = accountingd::handlers::JahresabschlussQuery {
        lf_mp_id: Some(TENANT.into()),
        year: Some(2026),
        dry_run: Some(false),
    };
    let ledger = Arc::new(ledger);
    accountingd::handlers::settle_jahresabschluss(&pool, &ledger, &config(TENANT), malo, &q)
        .await
        .unwrap();
    let envelope: serde_json::Value = sqlx::query_scalar(
        "SELECT envelope FROM event_outbox WHERE ce_type = $1 AND event_id = $2",
    )
    .bind(mako_events::accounting::ERSTATTUNG_FAELLIG)
    .bind(format!("jahresabschluss:{malo}:2026:refund"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!envelope.to_string().contains(iban));
    assert!(envelope["data"].get("pain001_xml").is_none());
    let id = Uuid::parse_str(
        envelope["data"]["document_path"]
            .as_str()
            .unwrap()
            .strip_prefix("/api/v1/sepa/documents/pain001/")
            .unwrap(),
    )
    .unwrap();
    let policy = Arc::new(
        CedarEnforcer::from_policy_str(include_str!("../../policies/accountingd.cedar")).unwrap(),
    );
    let read = |tenant: &str, role: &str, format, document_id| {
        get_sepa_document(
            Claims(JwtClaims {
                sub: "operator".into(),
                mako_tenant: Some(tenant.into()),
                mako_roles: vec![role.into()],
                mako_sparte: Vec::new(),
            }),
            Extension(Arc::clone(&policy)),
            Extension(pool.clone()),
            Extension(config(tenant)),
            Path((format, document_id)),
        )
    };
    let response = read(TENANT, "LF", SepaFormat::Pain001, id)
        .await
        .unwrap()
        .into_response();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let xml = axum::body::to_bytes(response.into_body(), 100_000)
        .await
        .unwrap();
    assert!(std::str::from_utf8(&xml).unwrap().contains(iban));
    for (tenant, role, expected) in [(TENANT, "ESA", 403), ("another-tenant", "LF", 404)] {
        assert_eq!(
            read(tenant, role, SepaFormat::Pain001, id)
                .await
                .err()
                .unwrap()
                .into_response()
                .status()
                .as_u16(),
            expected
        );
    }
    assert!(read(TENANT, "LF", SepaFormat::Pain008, id).await.is_err());
    let (run_id, _, _) = seed_collection(&pool, d, 1000).await;
    let stored: String =
        sqlx::query_scalar("SELECT pain008_xml FROM sepa_collection_runs WHERE run_id=$1")
            .bind(run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let response = read(TENANT, "LF", SepaFormat::Pain008, run_id)
        .await
        .unwrap()
        .into_response();
    assert_eq!(
        &axum::body::to_bytes(response.into_body(), 100_000)
            .await
            .unwrap()[..],
        stored.as_bytes()
    );
}

/// A period statement opens at the balance the period started from.
///
/// § 666 BGB gives the customer an account of the supplier's dealings, and a
/// March Kontoauszug that starts at zero tells them their February balance was
/// nil. The three figures have to close: `eroeffnungssaldo + bewegung =
/// schlusssaldo`, and the closing figure is the period's, not today's.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_period_statement_opens_at_the_prior_balance() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();

    let post = async |amount: i64, on: time::Date| {
        pg::post_entry(
            &ledger,
            &pool,
            TENANT,
            &malo,
            "LF1",
            "RECHNUNG",
            amount,
            &uniq("e"),
            None,
            None,
            on,
            on,
            None,
            None,
        )
        .await
        .unwrap();
    };

    // 300.00 billed in January and February, 150.00 in March, 90.00 in April.
    post(10_000, date!(2026 - 01 - 20)).await;
    post(20_000, date!(2026 - 02 - 10)).await;
    post(15_000, date!(2026 - 03 - 05)).await;
    post(9_000, date!(2026 - 04 - 02)).await;

    let march = pg::list_ledger(
        &ledger,
        &pool,
        TENANT,
        "LF1",
        &malo,
        &doubleentry::BalanceQuery::between(date!(2026 - 03 - 01), date!(2026 - 03 - 31)),
        500,
    )
    .await
    .unwrap();

    assert_eq!(
        march.lines.len(),
        1,
        "only March's movement belongs on a March statement"
    );
    assert_eq!(
        march.opening_ct, 30_000,
        "the period opens at January + February"
    );
    let bewegung: i64 = march.lines.iter().map(|l| l.signed_ct).sum();
    assert_eq!(bewegung, 15_000);
    assert_eq!(
        march.opening_ct + bewegung,
        45_000,
        "the statement closes at the period's balance, not at April's"
    );
    // …and the running balance the store reports on the last line is that same
    // figure, so the page adds up against its own arithmetic.
    assert_eq!(march.lines[0].running_ct, 45_000);

    // Whole-account: nothing came before, so it opens at zero.
    let all = pg::list_ledger(
        &ledger,
        &pool,
        TENANT,
        "LF1",
        &malo,
        &doubleentry::BalanceQuery::all(),
        500,
    )
    .await
    .unwrap();
    assert_eq!(all.opening_ct, 0);
    assert_eq!(all.lines.len(), 4);

    // A `limit` that cuts the front folds what it dropped into the opening
    // rather than losing it: the truncated page still adds up.
    let tail = pg::list_ledger(
        &ledger,
        &pool,
        TENANT,
        "LF1",
        &malo,
        &doubleentry::BalanceQuery::all(),
        2,
    )
    .await
    .unwrap();
    assert_eq!(tail.lines.len(), 2);
    assert_eq!(tail.opening_ct, 30_000, "January + February were cut off");
    let tail_sum: i64 = tail.lines.iter().map(|l| l.signed_ct).sum();
    assert_eq!(tail.opening_ct + tail_sum, 54_000);
}

/// § 288 BGB interest is charged at the rate **in force**, so a Verzugszeitraum
/// crossing a § 247 BGB Stichtag is the sum of its segments.
///
/// The Basiszinssatz moves on 1 January and 1 July. Charging one rate over a
/// period that spans a move states a rate that was not in force for most of the
/// days it bills, which is the first thing a disputing customer recomputes.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn interest_is_charged_per_basiszinssatz_segment() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    let account_id = pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();

    // 1 000,00 EUR overdue across 2026-07-01, where the seeded series steps
    // 1,27 % → 1,52 %. An unrecorded Verbraucher status is + 5 pp (§ 288 Abs. 1).
    let row = pg::create_interest_charge(
        &ledger,
        &pool,
        account_id,
        TENANT,
        &malo,
        "LF1",
        None,
        100_000,
        date!(2026 - 06 - 01),
        date!(2026 - 09 - 01),
    )
    .await
    .unwrap();

    // 30 d at 6,27 % = 515 ct, 62 d at 6,52 % = 1 107 ct.
    assert_eq!(
        row.interest_ct, 1622,
        "the two segments are charged at their own rates and summed"
    );
    let segments = row.rate_segments.as_array().expect("segments are an array");
    assert_eq!(segments.len(), 2, "the period crosses one Stichtag");
    assert_eq!(segments[0]["rate_pct"], "6.27");
    assert_eq!(segments[1]["rate_pct"], "6.52");
    // `.normalize()`: the column is `NUMERIC(6,3)`, so a rate published as
    // 1,27 % reads back as „1.270". The claim here is about the value, not the
    // scale the column happens to carry.
    assert_eq!(
        row.ecb_base_rate_pct.normalize().to_string(),
        "1.27",
        "the audit anchor is the rate in force when the Verzug began"
    );
    // Recomputing principal × rate × days / 36500 from the stated rate has to
    // reach the booked figure, or the invoice contradicts itself.
    let (recomputed, _) = accountingd::sepa::calculate_interest_ct(
        100_000,
        row.rate_pct - rust_decimal::dec!(5),
        false,
        92,
    );
    assert!(
        (recomputed - row.interest_ct).abs() <= 1,
        "the stated effective rate reproduces the charge (got {recomputed}, booked {})",
        row.interest_ct
    );
}

/// Auto-dunning opens and closes a case on the same figure: the open supply
/// debt.
///
/// `verzug_ct` excludes Mahngebühren and Verzugszinsen because they are
/// Verzugsschaden, not supply debt. A gate that opens on `balance_ct` and closes
/// on `verzug_ct` disagrees for exactly the customer who has paid — the fee the
/// last Mahnung charged keeps the balance positive — so the case closes and
/// reopens on every run and the fee is charged again each time.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_paid_up_customer_is_not_dunned_again_for_the_mahngebuehr() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    let account_id = pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();

    let billed = mako_fristen::heute() - time::Duration::days(60);
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "RECHNUNG",
        38_317,
        &uniq("ce"),
        None,
        None,
        billed,
        billed,
        Some("Jahresrechnung"),
        None,
    )
    .await
    .unwrap();

    let first = pg::run_auto_dunning(&ledger, &pool, TENANT, 14, &crate::receivables::STUFEN)
        .await
        .unwrap();
    assert_eq!(
        first.mahnstufe1_created, 1,
        "an aged, unpaid invoice reaches Mahnstufe 1"
    );

    // The customer pays the invoice in full. The Mahngebühr stays open.
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "ZAHLUNG",
        -38_317,
        &uniq("ce"),
        None,
        None,
        mako_fristen::heute(),
        mako_fristen::heute(),
        Some("Zahlungseingang"),
        None,
    )
    .await
    .unwrap();

    let (balance_ct, verzug_ct): (i64, i64) =
        sqlx::query_as("SELECT balance_ct, verzug_ct FROM accounts WHERE account_id = $1")
            .bind(account_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(verzug_ct, 0, "the supply debt is settled");
    assert_eq!(balance_ct, 500, "…and only the Mahngebühr is still open");

    assert_eq!(
        pg::settle_paid_dunning_cases(&pool, TENANT).await.unwrap(),
        1,
        "the case closes on the settled supply debt"
    );

    // A second sweep on a later day: the run-date guard is per (tenant, day),
    // so clear it to model tomorrow rather than a same-day replay.
    sqlx::query("DELETE FROM auto_dunning_runs WHERE tenant = $1")
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();

    let second = pg::run_auto_dunning(&ledger, &pool, TENANT, 14, &crate::receivables::STUFEN)
        .await
        .unwrap();
    assert_eq!(
        second.mahnstufe1_created, 0,
        "an open Mahngebühr is not a ground to dun again"
    );

    let tb = ledger.trial_balance().await.unwrap();
    let mahn = tb
        .iter()
        .find(|l| l.account.contains("Mahnerloese"))
        .expect("Mahnerloese line");
    assert_eq!(
        mahn.credits_ct, 500,
        "the Mahngebühr is charged once per Mahnstufe, not once per sweep"
    );
}

/// Instalments step by calendar month, carrying the year and clamping the day.
///
/// Instalments cross the year boundary and clamp to the target month's last day.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_payment_plan_schedule_carries_the_year_and_clamps_the_day() {
    let (pool, _ledger, _pg) = setup().await;

    let invalid_malo = uniq_malo();
    let request = |total_ct, abwendung_lock_id| pg::CreatePaymentPlanRequest {
        malo_id: invalid_malo.clone(),
        lf_mp_id: None,
        total_ct,
        installment_ct: 1,
        billing_day: 15,
        first_due_date: "2026-11-30".into(),
        dunning_case_id: None,
        abwendung_lock_id,
        note: None,
        operator_sub: None,
    };
    let invalid = request(i64::from(i32::MAX), None);
    let missing_lock = request(1, Some(uuid::Uuid::new_v4()));
    let error = pg::create_payment_plan(&pool, TENANT, "LF1", invalid)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("last installment"));
    assert!(
        pg::fetch_account(&pool, &invalid_malo, "LF1", TENANT)
            .await
            .unwrap()
            .is_none()
    );

    assert!(
        pg::create_payment_plan(&pool, TENANT, "LF1", missing_lock)
            .await
            .is_err()
    );
    assert!(
        pg::fetch_account(&pool, &invalid_malo, "LF1", TENANT)
            .await
            .unwrap()
            .is_none()
    );

    // November + 3 instalments crosses into the next year.
    let plan_id = pg::create_payment_plan(
        &pool,
        TENANT,
        "LF1",
        pg::CreatePaymentPlanRequest {
            malo_id: uniq_malo(),
            lf_mp_id: None,
            total_ct: 30_000,
            installment_ct: 10_000,
            billing_day: 15,
            first_due_date: "2026-11-30".to_owned(),
            dunning_case_id: None,
            abwendung_lock_id: None,
            note: None,
            operator_sub: None,
        },
    )
    .await
    .unwrap();

    let (plan, mut inst) = pg::get_payment_plan_with_installments(&pool, plan_id, TENANT)
        .await
        .unwrap()
        .expect("the plan we just created");
    inst.sort_by_key(|i| i.installment_no);

    assert_eq!(plan.installment_count, 3);
    assert_eq!(
        inst.len(),
        3,
        "the whole schedule is written, not part of it"
    );
    assert_eq!(inst[0].due_date, date!(2026 - 11 - 30));
    assert_eq!(inst[1].due_date, date!(2026 - 12 - 30));
    assert_eq!(
        inst[2].due_date,
        date!(2027 - 01 - 30),
        "the year carries — `replace_month` would have gone back to 2026-01-30"
    );
    assert_eq!(
        inst.iter().map(|i| i.amount_ct).sum::<i64>(),
        30_000,
        "the schedule sums back to the total"
    );

    // A 31st clamps to the target month's last day (§ 188 Abs. 3 BGB) and stays
    // distinct — the old fallback repeated 2026-01-31 twice.
    let plan_id = pg::create_payment_plan(
        &pool,
        TENANT,
        "LF1",
        pg::CreatePaymentPlanRequest {
            malo_id: uniq_malo(),
            lf_mp_id: None,
            total_ct: 25_000,
            installment_ct: 10_000,
            // Capped at 28 by the schema; the due dates come from
            // `first_due_date`, which is the point of this half of the test.
            billing_day: 28,
            first_due_date: "2026-01-31".to_owned(),
            dunning_case_id: None,
            abwendung_lock_id: None,
            note: None,
            operator_sub: None,
        },
    )
    .await
    .unwrap();
    let (plan, mut inst) = pg::get_payment_plan_with_installments(&pool, plan_id, TENANT)
        .await
        .unwrap()
        .unwrap();
    inst.sort_by_key(|i| i.installment_no);
    assert_eq!(plan.installment_count, 3, "ceil(25000/10000)");
    assert_eq!(inst[0].due_date, date!(2026 - 01 - 31));
    assert_eq!(
        inst[1].due_date,
        date!(2026 - 02 - 28),
        "February has no 31st"
    );
    assert_eq!(inst[2].due_date, date!(2026 - 03 - 31));
    assert_eq!(
        inst[2].amount_ct, 5_000,
        "the last instalment carries the remainder"
    );
    let dates: std::collections::BTreeSet<_> = inst.iter().map(|i| i.due_date).collect();
    assert_eq!(
        dates.len(),
        3,
        "no two instalments fall due on the same day"
    );
}

/// A plan that cannot be divided is refused, not panicked on.
///
/// `ceil(total / installment)` divided by `installment_ct` before anything
/// checked it was non-zero.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_payment_plan_with_no_instalment_size_is_refused() {
    let (pool, _ledger, _pg) = setup().await;
    let req = |installment_ct, total_ct| pg::CreatePaymentPlanRequest {
        malo_id: uniq_malo(),
        lf_mp_id: None,
        total_ct,
        installment_ct,
        billing_day: 1,
        first_due_date: "2026-05-01".to_owned(),
        dunning_case_id: None,
        abwendung_lock_id: None,
        note: None,
        operator_sub: None,
    };
    assert!(
        pg::create_payment_plan(&pool, TENANT, "LF1", req(0, 10_000))
            .await
            .is_err(),
        "a zero instalment size is a division by zero, not a plan"
    );
    assert!(
        pg::create_payment_plan(&pool, TENANT, "LF1", req(-500, 10_000))
            .await
            .is_err()
    );
    assert!(
        pg::create_payment_plan(&pool, TENANT, "LF1", req(10_000, 0))
            .await
            .is_err(),
        "there is nothing to pay down"
    );
}

/// The R-transactions act on a collection the bank already settled.
///
/// `set_collection_entry_status` matched `status = 'SUBMITTED'` for every
/// target, so `RETURNED` (a camt.054 Rückläufer, by definition after
/// settlement) and `REVERSED` (a pain.007 against a booked collection) could
/// never be reached. The update affected nothing and reported it only through a
/// `bool` every caller dropped.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_settled_collection_can_still_be_returned_or_reversed() {
    let (pool, _ledger, _pg) = setup().await;

    let (_run, entry, _malo) = seed_collection(&pool, date!(2026 - 04 - 10), 4_400).await;
    assert!(
        pg::set_collection_entry_status(&pool, entry.entry_id, "SETTLED", None)
            .await
            .unwrap()
    );
    assert!(
        pg::set_collection_entry_status(&pool, entry.entry_id, "RETURNED", Some("MS03"))
            .await
            .unwrap(),
        "a Rückläufer reaches a settled collection"
    );

    let (_run, entry2, _malo2) = seed_collection(&pool, date!(2026 - 04 - 11), 5_500).await;
    pg::set_collection_entry_status(&pool, entry2.entry_id, "SETTLED", None)
        .await
        .unwrap();
    assert!(
        pg::set_collection_entry_status(&pool, entry2.entry_id, "REVERSED", Some("MD06"))
            .await
            .unwrap(),
        "a pain.007 reverses a settled collection"
    );
}

/// A replayed or out-of-order bank reply does not walk a terminal state back.
///
/// This is the half of the old fixed `SUBMITTED` guard that was right, and the
/// transition table has to keep it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_terminal_collection_state_is_not_walked_back() {
    let (pool, _ledger, _pg) = setup().await;
    let (_run, entry, _malo) = seed_collection(&pool, date!(2026 - 05 - 12), 3_300).await;

    assert!(
        pg::set_collection_entry_status(&pool, entry.entry_id, "REJECTED", Some("AM04"))
            .await
            .unwrap()
    );
    assert!(
        !pg::set_collection_entry_status(&pool, entry.entry_id, "SETTLED", None)
            .await
            .unwrap(),
        "a rejected collection never settled — a replayed pain.002 must not say it did"
    );
    assert!(
        !pg::set_collection_entry_status(&pool, entry.entry_id, "REVERSED", Some("MD06"))
            .await
            .unwrap(),
        "there is nothing to send back: it never left the bank"
    );

    let after = pg::list_collection_entries(&pool, TENANT, Some("REJECTED"), None, 100)
        .await
        .unwrap();
    assert!(
        after.iter().any(|e| e.entry_id == entry.entry_id),
        "the entry is still REJECTED"
    );

    // An unknown target is a programming error, not a silent no-op.
    assert!(
        pg::set_collection_entry_status(&pool, entry.entry_id, "SETTLED_MAYBE", None)
            .await
            .is_err()
    );
}

/// Lifting a lock is by `lock_id`. A second live lock on the same ground would
/// therefore make lifting the first a release nobody can observe: the record
/// says the halt was ended and the dunning run still skips the account.
/// `dl_no_overlap` refuses the second instead.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn one_live_lock_per_ground_per_account() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let case = seed_stufe3(&pool, &ledger, &malo, 15_000).await;

    async fn place(
        pool: &sqlx::PgPool,
        case: uuid::Uuid,
        von: Option<time::Date>,
        bis: Option<time::Date>,
        grund: pg::LockGrund,
    ) -> anyhow::Result<Option<uuid::Uuid>> {
        pg::place_dunning_lock(
            pool,
            case,
            TENANT,
            grund,
            None,
            Some("n"),
            von,
            bis,
            Some("op-1"),
        )
        .await
    }

    let first = place(
        &pool,
        case,
        Some(date!(2026 - 01 - 01)),
        Some(date!(2026 - 03 - 31)),
        pg::LockGrund::Schutzbeduerftigkeit,
    )
    .await
    .unwrap()
    .expect("lock placed");

    assert!(
        place(
            &pool,
            case,
            Some(date!(2026 - 03 - 31)),
            None,
            pg::LockGrund::Schutzbeduerftigkeit,
        )
        .await
        .is_err(),
        "a second Schutzbedürftigkeit sharing even one day is refused — \
         `valid_to` is inclusive"
    );

    // A different ground is a different fact with its own end, so the two run
    // together: § 41f Abs. 2 and § 41g Abs. 1 S. 10 are lifted separately.
    place(
        &pool,
        case,
        Some(date!(2026 - 02 - 01)),
        None,
        pg::LockGrund::Abwendungsvereinbarung,
    )
    .await
    .unwrap()
    .expect("a different ground may run alongside");

    // Once lifted, the ground is free again — the constraint only binds live
    // locks, so the same Schutzbedürftigkeit can be re-established later.
    pg::lift_dunning_lock(&pool, first, TENANT, "entfallen")
        .await
        .unwrap()
        .expect("lifted");
    place(
        &pool,
        case,
        Some(date!(2026 - 02 - 15)),
        None,
        pg::LockGrund::Schutzbeduerftigkeit,
    )
    .await
    .unwrap()
    .expect("a lifted lock no longer blocks its ground");
}

/// `GET /api/v1/eeg/payouts` narrows on `billing_year` and `billing_month`, both
/// `SMALLINT`. A filter bound as text reaches the server as `smallint = text` —
/// an operator Postgres does not define — and takes the whole listing down with
/// it, so the filters have to be exercised against a real server to be known to
/// work at all.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_payout_filters_narrow_instead_of_failing() {
    let (pool, _ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let account = pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();

    for (year, month, ptype) in [
        (2026i16, 1i16, "SCT_INST"),
        (2026, 2, "SCT_CORE"),
        (2025, 1, "SCT_INST"),
    ] {
        sqlx::query(
            r"INSERT INTO eeg_payout_orders
                  (malo_id, account_id, tr_id, billing_year, billing_month, amount_ct,
                   creditor_iban, creditor_name, payment_type, end_to_end_ref, source_ce_id,
                   tenant)
              VALUES ($1, $2, 'TR-1', $3, $4, 1000, 'DE02120300000000202051', 'Betreiber',
                      $5, $6, $6, $7)",
        )
        .bind(&malo)
        .bind(account)
        .bind(year)
        .bind(month)
        .bind(ptype)
        .bind(format!("E2E-{year}-{month}"))
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    }

    let count = async |f: pg::EegPayoutFilter<'_>| {
        pg::list_eeg_payouts(&pool, TENANT, &f, 200)
            .await
            .unwrap()
            .len()
    };

    assert_eq!(count(pg::EegPayoutFilter::default()).await, 3);
    assert_eq!(
        count(pg::EegPayoutFilter {
            year: Some(2026),
            ..Default::default()
        })
        .await,
        2,
        "the SMALLINT year filter narrows"
    );
    assert_eq!(
        count(pg::EegPayoutFilter {
            year: Some(2026),
            month: Some(1),
            ..Default::default()
        })
        .await,
        1,
        "year and month compose"
    );
    assert_eq!(
        count(pg::EegPayoutFilter {
            payment_type: Some("SCT_CORE"),
            ..Default::default()
        })
        .await,
        1
    );
    // Nothing has been submitted, so every order is in the not-yet-submitted set
    // and none carries a reported state.
    assert_eq!(
        count(pg::EegPayoutFilter {
            status: Some(None),
            ..Default::default()
        })
        .await,
        3
    );
    assert_eq!(
        count(pg::EegPayoutFilter {
            status: Some(Some("ACCP")),
            ..Default::default()
        })
        .await,
        0
    );
}

// ── Booking drafts ───────────────────────────────────────────────────────────

/// A draft committed with its business change and never booked — the process
/// died between the two commits — is booked exactly once by the recovery
/// worker, and a second recovery books nothing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_crash_after_the_business_commit_books_once() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    let draft = PostEntry::new(
        &malo,
        "LF1",
        "RECHNUNG",
        12_300,
        uniq("crash"),
        date!(2026 - 05 - 04),
    );

    // The business transaction commits the draft; the process dies before
    // `book` runs.
    let mut tx = pool.begin().await.unwrap();
    let expected = accountingd::booking::stage(&mut tx, &ledger, TENANT, &draft)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        ledger.balance_ct("LF1", &malo).await.unwrap(),
        0,
        "nothing booked yet"
    );

    // Past the grace period the recovery takes it.
    sqlx::query("UPDATE booking_drafts SET updated_at = now() - interval '1 hour' WHERE key = $1")
        .bind(&draft.idempotency)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        accountingd::booking::recover(&ledger, &pool, TENANT)
            .await
            .unwrap(),
        1
    );
    assert_eq!(ledger.balance_ct("LF1", &malo).await.unwrap(), 12_300);
    let (status, entry): (String, Option<Uuid>) =
        sqlx::query_as("SELECT status, entry_id FROM booking_drafts WHERE key = $1")
            .bind(&draft.idempotency)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "gebucht");
    assert_eq!(entry, Some(expected), "the id staged is the id booked");

    // Recovery again, and the inline path replaying: still one entry.
    assert_eq!(
        accountingd::booking::recover(&ledger, &pool, TENANT)
            .await
            .unwrap(),
        0
    );
    let replay = accountingd::booking::book(&ledger, &pool, TENANT, &draft.idempotency)
        .await
        .unwrap();
    assert_eq!(replay.entry_id(), Some(expected));
    assert_eq!(
        ledger.balance_ct("LF1", &malo).await.unwrap(),
        12_300,
        "booked once"
    );
}

/// A draft the ledger refuses for good parks with its code and shows in the
/// parked list with what to do; it is never retried in a loop.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_refused_draft_parks_with_its_code() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    ledger.seal_through("2026-01").await.unwrap();

    let late = PostEntry::new(
        &malo,
        "LF1",
        "RECHNUNG",
        900,
        uniq("late"),
        date!(2026 - 01 - 20),
    );
    let err = accountingd::booking::post(&ledger, &pool, TENANT, &late)
        .await
        .expect_err("a sealed month refuses the booking");
    assert_eq!(err.to_api().code(), Some("ledger.301"));

    let parked = accountingd::booking::parked(&ledger, &pool, TENANT, 50)
        .await
        .unwrap();
    assert_eq!(parked.count, 1);
    let item = &parked.buchungen[0];
    assert_eq!(item.code, Some(301));
    assert_eq!(item.vorschlag_datum.as_deref(), Some("2026-02-01"));
    assert!(item.hinweis.contains("neu buchen"), "{}", item.hinweis);

    // Recovery leaves a parked draft alone.
    assert_eq!(
        accountingd::booking::recover(&ledger, &pool, TENANT)
            .await
            .unwrap(),
        0
    );
}

/// Rebooking a parked draft on an open date books it once under a derived key
/// and retires the parked one; discarding needs a reason and books nothing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn rebook_and_discard_resolve_a_parked_draft() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    ledger.seal_through("2026-01").await.unwrap();
    let a = PostEntry::new(
        &malo,
        "LF1",
        "RECHNUNG",
        900,
        uniq("a"),
        date!(2026 - 01 - 20),
    );
    let b = PostEntry::new(
        &malo,
        "LF1",
        "RECHNUNG",
        400,
        uniq("b"),
        date!(2026 - 01 - 21),
    );
    for d in [&a, &b] {
        assert!(
            accountingd::booking::post(&ledger, &pool, TENANT, d)
                .await
                .is_err(),
            "a sealed month parks the booking"
        );
    }

    let booked = accountingd::booking::rebook(
        &ledger,
        &pool,
        TENANT,
        &a.idempotency,
        date!(2026 - 02 - 01),
        "sachbearbeiterin",
    )
    .await
    .unwrap();
    assert!(booked.entry_id().is_some());
    assert_eq!(ledger.balance_ct("LF1", &malo).await.unwrap(), 900);
    assert!(
        accountingd::booking::rebook(
            &ledger,
            &pool,
            TENANT,
            &a.idempotency,
            date!(2026 - 02 - 01),
            "x"
        )
        .await
        .is_err_and(|e| matches!(e, accountingd::booking::BookingError::NotParked(_))),
        "a retired draft is no longer parked — a 404 the Desk reads as already resolved"
    );

    assert!(
        accountingd::booking::discard(&pool, TENANT, &b.idempotency, "  ", "x")
            .await
            .is_err(),
        "a discard needs a reason"
    );
    accountingd::booking::discard(
        &pool,
        TENANT,
        &b.idempotency,
        "doppelt erfasst",
        "sachbearbeiterin",
    )
    .await
    .unwrap();
    assert_eq!(
        ledger.balance_ct("LF1", &malo).await.unwrap(),
        900,
        "discarding books nothing"
    );
    let parked = accountingd::booking::parked(&ledger, &pool, TENANT, 50)
        .await
        .unwrap();
    assert_eq!(parked.count, 0);
}

/// The runtime role holds exactly the grants doubleentry's store names: it
/// books and reads, and an `UPDATE` or `DELETE` of the journal raises — the
/// append-only journal is enforced against the role that runs the service,
/// not promised. It owns no ledger table either.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_runtime_role_cannot_change_the_journal() {
    let (owner, _pg) = postgres(5).await;
    let url = owner.connect_options().to_url_lossy().to_string();
    sqlx::query("CREATE ROLE accountingd_app LOGIN PASSWORD 'app'")
        .execute(&owner)
        .await
        .unwrap();
    // The owner creates the ledger and grants the runtime role its list.
    PgLedger::connect(&url, TENANT, date!(2026 - 03 - 01))
        .await
        .unwrap()
        .grant_runtime("accountingd_app")
        .await
        .unwrap();

    let app_url = url.replace("postgres:postgres@", "accountingd_app:app@");
    let app = PgLedger::connect(&app_url, TENANT, date!(2026 - 03 - 01))
        .await
        .expect("the runtime role opens the ledger it did not create");
    app.post(&PostEntry::new(
        "51238696012",
        "LF1",
        "RECHNUNG",
        100,
        "rt-1",
        date!(2026 - 03 - 02),
    ))
    .await
    .expect("and books");

    #[expect(
        clippy::disallowed_methods,
        reason = "verify privileges on a connection authenticated as the runtime role"
    )]
    let app_pool = PgPool::connect(&app_url).await.unwrap();
    for (what, sql) in [
        (
            "update an entry",
            "UPDATE ledger.entries SET fingerprint = NULL",
        ),
        ("delete a posting", "DELETE FROM ledger.postings"),
        ("delete a leaf", "DELETE FROM ledger.leaves"),
        ("truncate the log", "TRUNCATE ledger.leaves"),
        ("drop a table", "DROP TABLE ledger.seals"),
    ] {
        assert!(
            sqlx::query(sql).execute(&app_pool).await.is_err(),
            "the runtime role must not {what}"
        );
    }
    let owned: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_tables WHERE schemaname = 'ledger' AND tableowner = 'accountingd_app'",
    )
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!(owned, 0, "the runtime role owns no ledger table");
    assert!(app.audit().await.is_ok(), "the books still audit clean");
}

/// A ledger line names the Beleg its booking cites, so a duplicate shows from
/// the ledger read itself.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_ledger_line_carries_its_beleg() {
    let (pool, ledger, _pg) = setup().await;
    let malo = uniq_malo();
    pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    pg::post_entry(
        &ledger,
        &pool,
        TENANT,
        &malo,
        "LF1",
        "RECHNUNG",
        900,
        &uniq("ce"),
        None,
        Some("RE-2026-0815"),
        date!(2026 - 03 - 02),
        date!(2026 - 03 - 02),
        None,
        None,
    )
    .await
    .unwrap();
    let window = pg::list_ledger(
        &ledger,
        &pool,
        TENANT,
        "LF1",
        &malo,
        &doubleentry::BalanceQuery::all(),
        10,
    )
    .await
    .unwrap();
    assert_eq!(window.lines[0].beleg.as_deref(), Some("RE-2026-0815"));
    let parked = accountingd::booking::parked_one(&ledger, &pool, TENANT, "no-such-key")
        .await
        .unwrap();
    assert!(parked.is_none(), "an unknown key is not a parked booking");
}

/// `GET /api/v1/eeg/enfg-zahlungen` serves what was **paid**: a payout the bank
/// settled (`ACSC`) and an Aufrechnung (§ 13 Abs. 1 Satz 2 EnFG), never a payout
/// still pending or rejected.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn enfg_zahlungen_serve_settled_payouts_and_aufrechnungen_only() {
    use accountingd::enfg::{AufrechnungRequest, Gegenforderung, Quelle};
    let (pool, _ledger, _pg) = setup().await;
    let tenant = uniq("T");
    let malo = uniq_malo();
    let account_id: Uuid = sqlx::query_scalar(
        "INSERT INTO accounts (malo_id, mp_id, tenant) VALUES ($1, '', $2) RETURNING account_id",
    )
    .bind(&malo)
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .expect("account");
    for (tr, status) in [
        ("TR-PAID", Some("ACSC")),
        ("TR-PENDING", Some("PDNG")),
        ("TR-NONE", None),
    ] {
        sqlx::query(
            "INSERT INTO eeg_payout_orders
                 (malo_id, account_id, tr_id, billing_year, billing_month, amount_ct,
                  creditor_iban, creditor_name, payment_type, end_to_end_ref, source_ce_id,
                  pain002_status, tenant)
             VALUES ($1, $2, $3, 2026, 3, 1234, 'DE02120300000000202051', 'X', 'SCT_CORE',
                     $4, $4, $5, $6)",
        )
        .bind(&malo)
        .bind(account_id)
        .bind(tr)
        .bind(uniq("E2E"))
        .bind(status)
        .bind(&tenant)
        .execute(&pool)
        .await
        .expect("payout");
    }
    let req = AufrechnungRequest {
        tr_id: "TR-SET-OFF".to_owned(),
        malo_id: malo.clone(),
        billing_year: 2026,
        billing_month: 3,
        amount_ct: 900,
        gegenforderung: Gegenforderung::Eeg52Pflichtzahlung,
        erklaert_am: "2026-04-10".to_owned(),
        vermerk: None,
    };
    accountingd::enfg::record_aufrechnung(&pool, &tenant, &req, Some("test"))
        .await
        .expect("aufrechnung");
    assert!(matches!(
        accountingd::enfg::record_aufrechnung(&pool, &tenant, &req, Some("test")).await,
        Err(accountingd::enfg::AufrechnungFehler::Doppelt)
    ));

    let out = accountingd::enfg::zahlungen_im_monat(&pool, &tenant, 2026, 3)
        .await
        .expect("read");
    let got: Vec<(Quelle, &str)> = out.iter().map(|z| (z.quelle, z.tr_id.as_str())).collect();
    assert_eq!(
        got,
        vec![
            (Quelle::Auszahlung, "TR-PAID"),
            (Quelle::Aufrechnung, "TR-SET-OFF"),
        ]
    );
}

/// An escalation resolves the old Mahnstufe and opens the next one in one
/// transaction. The dunning run selects only open cases, so an old case
/// resolved on its own — the next one then failing to open — is never
/// escalated again: the customer simply stops being dunned.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_escalation_that_fails_leaves_the_old_mahnstufe_open() {
    let (pool, _ledger, _pg) = setup().await;
    let malo = uniq("MALO");
    let account_id = pg::upsert_account(&pool, &malo, "LF1", TENANT)
        .await
        .unwrap();
    let stufe1 = pg::create_dunning_case_announced(
        &pool,
        TENANT,
        account_id,
        &malo,
        "LF1",
        1,
        4_500,
        date!(2026 - 07 - 15),
        None,
    )
    .await
    .expect("Mahnstufe 1");

    sqlx::raw_sql("ALTER TABLE event_outbox RENAME TO event_outbox_away")
        .execute(&pool)
        .await
        .unwrap();
    let escalated = pg::escalate_dunning_case_announced(
        &pool,
        stufe1,
        TENANT,
        account_id,
        &malo,
        "LF1",
        2,
        4_500,
        date!(2026 - 07 - 29),
        None,
    )
    .await;
    sqlx::raw_sql("ALTER TABLE event_outbox_away RENAME TO event_outbox")
        .execute(&pool)
        .await
        .unwrap();
    assert!(escalated.is_err());
    let resolved: Option<time::OffsetDateTime> =
        sqlx::query_scalar("SELECT resolved_at FROM dunning_cases WHERE id = $1")
            .bind(stufe1)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        resolved.is_none(),
        "the old Mahnstufe stays open until the next one exists"
    );
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn only_the_two_case_owned_processes_can_prove_physical_execution() {
    use accountingd::suspension_evidence::read_case;
    use mako_service::http::{Upstream, default_client};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    let (pool, ledger, _db) = setup().await;
    let malo = "51238696012";
    let lf = "9900357000004";
    let case = seed_supplier_case(&pool, &ledger, malo, lf, 15_000).await;
    let process = Uuid::new_v4();
    let restoration = Uuid::new_v4();
    let second = Uuid::new_v4();
    let first = json!({"tenant":TENANT,"process_id":process,"order_id":case,"lf_mp_id":lf,"malo_id":malo,
        "pid":17115,"issued_at":100,"earliest_start":200,"executed_at":null});
    let restore = json!({"tenant":TENANT,"process_id":second,"order_id":restoration,"lf_mp_id":lf,"malo_id":malo,
        "pid":17117,"issued_at":300,"earliest_start":null,"executed_at":400});
    let pending = Arc::new(Mutex::new(first.clone()));
    let response = pending.clone();
    let app = axum::Router::new().route(
        "/api/v1/processes/{id}/supplier-execution",
        axum::routing::get(
            move |axum::extract::Path(id): axum::extract::Path<Uuid>,
                  headers: axum::http::HeaderMap| {
                assert_eq!(headers["authorization"], "Bearer reader");
                let body = if id == process {
                    response.lock().unwrap().clone()
                } else {
                    assert_eq!(id, second);
                    restore.clone()
                };
                async move { axum::Json(body) }
            },
        ),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = Upstream::new(
        "makod",
        &format!("http://{}", socket.local_addr().unwrap()),
        Some("reader".to_owned().into()),
        default_client(),
    );
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    assert!(read_case(&pool, TENANT, case, &api).await.is_err());
    sqlx::query("UPDATE dunning_cases SET suspension_request=$1,sperrauftrag_ce_id=$2 WHERE id=$3")
        .bind(json!({"lf_mp_id":lf,"order_id":case,"earliest_start":"1970-01-01T00:03:20Z"}))
        .bind(process.to_string())
        .bind(case)
        .execute(&pool)
        .await
        .unwrap();
    assert!(read_case(&pool, "another", case, &api).await.is_err());
    let evidence =
        serde_json::to_value(read_case(&pool, TENANT, case, &api).await.unwrap()).unwrap();
    assert_eq!(evidence["suspension"], first);
    for (field, bad) in [
        ("tenant", json!("another")),
        ("order_id", json!(restoration)),
        ("process_id", json!(second)),
        ("pid", json!(17117)),
        ("malo_id", json!("51238696020")),
        ("lf_mp_id", json!("9900257000001")),
        ("earliest_start", json!(201)),
        ("executed_at", json!(199)),
    ] {
        let mut wrong = first.clone();
        wrong[field] = bad;
        *pending.lock().unwrap() = wrong;
        assert!(
            read_case(&pool, TENANT, case, &api).await.is_err(),
            "{field}"
        );
    }
    *pending.lock().unwrap() = first;
    sqlx::query(
        "UPDATE dunning_cases SET restoration_request=$1,entsperrauftrag_ce_id=$2 WHERE id=$3",
    )
    .bind(json!({"lf_mp_id":lf,"order_id":restoration}))
    .bind(second.to_string())
    .bind(case)
    .execute(&pool)
    .await
    .unwrap();
    assert!(read_case(&pool, TENANT, case, &api).await.is_err());
    pending.lock().unwrap()["executed_at"] = Value::from(201);
    let evidence =
        serde_json::to_value(read_case(&pool, TENANT, case, &api).await.unwrap()).unwrap();
    assert_eq!(evidence["suspension"]["executed_at"], 201);
    assert_eq!(evidence["restoration"]["executed_at"], 400);
    server.abort();
}

/// umbrella-handoff/SR-217: a shared MaLo, IBAN and mandate reference never establish ownership.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn erasure_is_serialized_and_removes_only_the_owned_payment_aliases() {
    let (pool, _ledger, _pg) = setup().await;
    let key = accountingd::ledger::iban_hash_key("test-secret");
    let iban = "DE89370400440532013000";
    let malo = "51238696012";
    let other = "other-tenant";
    let mandate = |location: &str| pg::CreateMandateRequest {
        malo_id: location.to_owned(),
        lf_mp_id: "LF1".to_owned(),
        iban: iban.to_owned(),
        bic: None,
        kontoinhaber: Some("Erika Mustermann".to_owned()),
        mandatsref: "REF123456".to_owned(),
        sequence_type: "FRST".to_owned(),
        scheme: "CORE".to_owned(),
        signed_at: "2026-01-15".to_owned(),
        debtor_address: Default::default(),
    };
    for tenant in [TENANT, other] {
        pg::create_mandate(&pool, tenant, Some(&key), mandate(malo))
            .await
            .unwrap();
        assert_eq!(
            pg::set_account_kunden_nr(&pool, malo, "LF1", tenant, "K-1")
                .await
                .unwrap(),
            1
        );
    }
    let id = pg::fetch_account(&pool, malo, "LF1", TENANT)
        .await
        .unwrap()
        .unwrap()
        .account_id;
    let conflicting = uniq("MALO");
    assert!(
        pg::create_mandate(&pool, TENANT, Some(&key), mandate(&conflicting))
            .await
            .is_err()
    );
    assert!(
        pg::fetch_account(&pool, &conflicting, "LF1", TENANT)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        pg::anonymize_account(&pool, id, other, "user", "case")
            .await
            .is_err()
    );
    let erase = || pg::anonymize_account(&pool, id, TENANT, "operator", "case");
    let (first, second) = tokio::join!(erase(), erase());
    let conflict = match (first, second) {
        (Ok(_), Err(e)) | (Err(e), Ok(_)) => e,
        _ => panic!("exactly one request must erase the account"),
    };
    assert_eq!(conflict.to_string(), "account already anonymized");
    let audits: Vec<(String, String)> =
        sqlx::query_as("SELECT tenant, requested_by FROM anonymization_log WHERE account_id=$1")
            .bind(id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(audits, [(TENANT.to_owned(), "operator".to_owned())]);
    assert!(
        pg::create_mandate(&pool, TENANT, Some(&key), mandate(malo))
            .await
            .is_err()
    );
    assert_eq!(
        pg::set_account_kunden_nr(&pool, malo, "LF1", TENANT, "K-1")
            .await
            .unwrap(),
        0
    );
    for tenant in [TENANT, other] {
        let active = tenant == other;
        let account = pg::fetch_account(&pool, malo, "LF1", tenant)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.kunden_nr.is_some(), active);
        assert_eq!(account.iban.is_some(), active);
        let hash = accountingd::ledger::iban_hash(Some(&key), iban);
        for (iban_hash, end_to_end_id, remittance) in [
            (Some(hash.as_str()), None, None),
            (None, Some("REF123456"), None),
            (None, None, Some("REF123456")),
        ] {
            let hit = pg::resolve_account_for_payment(
                &pool,
                tenant,
                pg::PaymentClues {
                    iban_hash,
                    end_to_end_id,
                    remittance,
                },
            )
            .await
            .unwrap();
            assert_eq!(hit.is_some(), active);
        }
        let live: bool = sqlx::query_scalar("SELECT revoked_at IS NULL AND iban=$2 AND kontoinhaber=$3 FROM sepa_mandates WHERE tenant=$1 AND mandatsref='REF123456'")
            .bind(tenant).bind(iban).bind("Erika Mustermann").fetch_one(&pool).await.unwrap();
        assert_eq!(live, active);
    }
}
