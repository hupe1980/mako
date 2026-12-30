//! The schema applies, and the per-series table enforces what it promises.
//!
//! `submission_series` says what actually went out: one BK-SZR per
//! Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp. A run spanning four of
//! them whose last one fails is `failed` while three binding Summenzeitreihen
//! are already with the BIKO and cannot be withdrawn, and only this table can
//! tell a retry which three. Its constraints are the part that has to hold.

use mako_mabis::{BilanzierungsgebietId, BilanzkreisId, MaloZeitreihentyp, SzrKombination};
use netzbilanzd::mabis::pg;
use rust_decimal::Decimal;
use uuid::Uuid;

const TENANT: &str = "9900357000004";
const GEBIET: &str = "11YMAKO-TEST-01U";
const KREIS_A: &str = "11XSUEDWESTSTRO8";
const KREIS_B: &str = "11YMAKO-QUALIT-5";
const ZP_A: &str = "DE0001112223334445556667778889990";
const ZP_B: &str = "DE0001112223334445556667778889991";

const PERIOD_FROM: time::Date = time::macros::date!(2026 - 06 - 01);
const PERIOD_TO: time::Date = time::macros::date!(2026 - 06 - 30);

fn lgs(kreis: &str) -> SzrKombination {
    SzrKombination {
        bilanzierungsgebiet_id: BilanzierungsgebietId::new(GEBIET).expect("a Y-type EIC"),
        bilanzkreis_id: BilanzkreisId::new(kreis).expect("an EIC"),
        zeitreihentyp: MaloZeitreihentyp::Lgs,
    }
}

async fn a_run(pool: &sqlx::PgPool) -> Uuid {
    run_for(pool, time::macros::datetime!(2026-07-14 05:07:09 UTC), None).await
}

/// A run over the June 2026 Bilanzierungsmonat. `corrects` is what makes it a
/// correction rather than a first filing (or a retry of one).
async fn run_for(
    pool: &sqlx::PgPool,
    version: time::OffsetDateTime,
    corrects: Option<(Uuid, &[Uuid])>,
) -> Uuid {
    pg::insert_run(
        pool,
        pg::InsertRunParams {
            period_from: PERIOD_FROM,
            period_to: PERIOD_TO,
            version,
            abrechnungslauf: pg::Abrechnungslauf::Bka,
            phase: pg::SubmissionPhase::Erstaufschlag,
            corrects,
            sender_mp_id: TENANT,
            receiver_mp_id: "9900077000006",
            tenant: TENANT,
        },
    )
    .await
    .expect("create the run")
}

async fn series(
    pool: &sqlx::PgPool,
    run_id: Uuid,
    kombination: &SzrKombination,
    zp: &str,
) -> Result<Uuid, sqlx::Error> {
    pg::insert_series(
        pool,
        pg::InsertSeriesParams {
            run_id,
            kombination,
            mabis_zp_id: zp,
            malo_count: 120,
            interval_count: 2880,
            total_kwh: Decimal::from(4_500),
        },
    )
    .await
}

async fn skip_list(pool: &sqlx::PgPool) -> Vec<SzrKombination> {
    pg::acked_for_period(pool, TENANT, PERIOD_FROM, PERIOD_TO)
        .await
        .expect("read the acked series")
}

/// A retry — a new run — skips the Bilanzkreise that reached the BIKO, and only
/// those. Read with the new run's id the skip list is empty by construction,
/// and keyed on the Bilanzierungsgebiet it holds back the Bilanzkreis that
/// never went out.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_retry_skips_the_acked_bilanzkreis_and_no_other() {
    let (pool, _guard) = crate::pg_pool().await;
    let first = a_run(&pool).await;
    let a = series(&pool, first, &lgs(KREIS_A), ZP_A)
        .await
        .expect("record");
    let b = series(&pool, first, &lgs(KREIS_B), ZP_B)
        .await
        .expect("record");
    pg::mark_series_acked(&pool, a, "MSCONS-2026-07-0001", None, None)
        .await
        .expect("A reached the BIKO");
    pg::mark_series_failed(&pool, b, "makod returned 503")
        .await
        .expect("B did not");
    assert_eq!(pg::list_series(&pool, first).await.expect("list").len(), 2);

    run_for(
        &pool,
        time::macros::datetime!(2026-07-14 06:11:00 UTC),
        None,
    )
    .await;
    assert_eq!(skip_list(&pool).await, [lgs(KREIS_A)]);
}

/// A correction owes the series it names until each is filed, by it or by a
/// retry of it. Without that a retry sends an acked correction a second time.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_failed_correction_owes_only_what_it_did_not_file() {
    let (pool, _guard) = crate::pg_pool().await;
    let first = a_run(&pool).await;
    let mut filed = Vec::new();
    for (kreis, zp) in [(KREIS_A, ZP_A), (KREIS_B, ZP_B)] {
        let id = series(&pool, first, &lgs(kreis), zp).await.expect("record");
        pg::mark_series_acked(&pool, id, "MSCONS-1", None, None)
            .await
            .expect("filed");
        filed.push(id);
    }

    let correction = run_for(
        &pool,
        time::macros::datetime!(2026-08-03 09:00:00 UTC),
        Some((first, &filed)),
    )
    .await;
    let open = async || {
        let run = pg::get_run(&pool, correction, TENANT)
            .await
            .expect("read")
            .expect("the run");
        pg::open_targets(&pool, &run).await.expect("read").len()
    };
    assert_eq!(open().await, 2, "nothing corrected yet");

    let corrected = series(&pool, correction, &lgs(KREIS_A), ZP_A)
        .await
        .expect("record");
    pg::mark_series_acked(&pool, corrected, "MSCONS-2", None, Some(filed[0]))
        .await
        .expect("filed");
    assert_eq!(open().await, 1, "the other Bilanzkreis");
    assert_eq!(
        skip_list(&pool).await,
        [lgs(KREIS_A), lgs(KREIS_B)],
        "the first filing's own list is unchanged by a correction"
    );
}

/// A run that files nothing is still recorded as `acked`, and carries **no**
/// message reference of its own: an earlier run's points an auditor at a
/// message this run never sent.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_run_that_filed_nothing_is_acked_without_a_reference() {
    let (pool, _guard) = crate::pg_pool().await;
    let run_id = a_run(&pool).await;
    pg::mark_acked(&pool, run_id, None, None)
        .await
        .expect("a run that re-filed nothing is complete, not failed");
    let run = pg::get_run(&pool, run_id, TENANT)
        .await
        .expect("read")
        .expect("the run");
    assert_eq!(run.status, "acked");
    assert_eq!(run.message_ref, None);
}

/// What the schema refuses: a filing nobody can point at, a second series for
/// one combination, one Zählpunkt under two Bilanzkreise, and a correction that
/// does not say of what.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_ambiguous_filing_is_refused_by_the_schema() {
    let (pool, _guard) = crate::pg_pool().await;
    let run_id = a_run(&pool).await;
    let id = series(&pool, run_id, &lgs(KREIS_A), ZP_A)
        .await
        .expect("record");

    assert!(
        sqlx::query("UPDATE submission_series SET status = 'acked' WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .is_err(),
        "'acked' without a message_ref"
    );
    assert!(
        series(&pool, run_id, &lgs(KREIS_A), ZP_B).await.is_err(),
        "a second series for one combination"
    );
    assert!(
        series(&pool, run_id, &lgs(KREIS_B), ZP_A).await.is_err(),
        "one Zählpunkt for two Bilanzkreise"
    );
    assert!(
        sqlx::query("UPDATE submission_runs SET corrects_run_id = id WHERE id = $1")
            .bind(run_id)
            .execute(&pool)
            .await
            .is_err(),
        "a correction without its series"
    );
}

/// Deleting a run takes its series with it — the audit trail is the run, and a
/// series orphaned from it says nothing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn series_are_owned_by_their_run() {
    let (pool, _guard) = crate::pg_pool().await;
    let run_id = a_run(&pool).await;
    series(&pool, run_id, &lgs(KREIS_A), ZP_A)
        .await
        .expect("record");
    sqlx::query("DELETE FROM submission_runs WHERE id = $1")
        .bind(run_id)
        .execute(&pool)
        .await
        .expect("delete the run");
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM submission_series")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(remaining, 0);
}

/// Recording a run's aggregation does not mark it submitted. Nothing has gone
/// to the BIKO at that point, and a crash or an error between the aggregation
/// and the submission would otherwise leave a run that reads `submitted` while
/// no MSCONS was ever filed — and that no retry looks at, because only a
/// `failed` run is retried.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_aggregated_run_is_not_submitted_until_it_is_filed() {
    let (pool, _guard) = crate::pg_pool().await;
    let run_id = a_run(&pool).await;
    let read = async || {
        pg::get_run(&pool, run_id, TENANT)
            .await
            .expect("read")
            .expect("the run")
    };
    pg::update_run_aggregated(
        &pool,
        run_id,
        pg::RunFigures {
            malo_count: 3,
            interval_count: 2880,
            total_kwh: Decimal::from(1234),
            ..Default::default()
        },
    )
    .await
    .expect("record the aggregation");
    let run = read().await;
    assert_eq!(run.status, "pending", "nothing has been filed yet");
    assert!(run.submitted_at.is_none());

    pg::mark_acked(&pool, run_id, Some("MSG-1"), None)
        .await
        .expect("ack");
    let run = read().await;
    assert_eq!(run.status, "acked");
    assert!(
        run.submitted_at.is_some(),
        "the filing stamps when it went out"
    );
}
