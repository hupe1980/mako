//! The recorded Vorab-Information figures: versions, retries, tenants, and the
//! annual recognition read from them.

use grid_billing::{Anpassung, Quartal};
use mako_service::ApiError;
use netzbilanzd::bilanzausgleich_api::{QuartalVersion, record_quartal, year_recognition};
use rust_decimal::{Decimal, dec};
use sqlx::PgPool;
use time::macros::date;

const TENANT: &str = "stadtwerke-musterstadt";

/// One hour on the first day of the quarter's second month, announced `minutes`
/// before its start.
fn anpassung(year: i16, quarter: i8, kwh: Decimal, minutes: i64) -> Anpassung {
    let start = format!("{year}-{:02}-01T09:00Z", (quarter - 1) * 3 + 2);
    let von: bilarem::QuarterHour = start.parse().unwrap();
    let hour = jiff::SignedDuration::from_hours(1);
    Anpassung {
        tr_id: rubo4e::identifiers::TrId::from_base("D000000001")
            .unwrap()
            .to_string(),
        von,
        bis: bilarem::QuarterHour::new(von.start() + hour).unwrap(),
        ausfallarbeit_kwh: kwh,
        vom_vorgelagerten_nb_angefordert: false,
        vorab_informationen: vec![von.start() - jiff::SignedDuration::from_mins(minutes)],
    }
}

async fn record(
    pool: &PgPool,
    tenant: &str,
    (year, quarter): (i16, i8),
    anpassungen: Vec<Anpassung>,
) -> Result<QuartalVersion, ApiError> {
    let quartal = Quartal::new(year, quarter).unwrap();
    record_quartal(pool, tenant, quartal, anpassungen, date!(2029 - 01 - 01)).await
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_correction_keeps_the_original_and_a_retry_adds_nothing() {
    let (pool, _db) = crate::pg_pool().await;
    let timely = anpassung(2027, 1, dec!(12000000), 45);

    let first = record(&pool, TENANT, (2027, 1), vec![timely.clone()])
        .await
        .unwrap();
    assert_eq!(first.version, 1);
    assert_eq!(first.ausfallarbeit_mwh, dec!(12000));
    assert_eq!(first.rechtzeitig_mwh, dec!(12000));
    assert!(first.veroeffentlichungspflichtig);
    assert_eq!(first.veroeffentlichung_bis, "2027-06-30");

    let respelled = Anpassung {
        ausfallarbeit_kwh: dec!(12000000.00),
        ..timely.clone()
    };
    let (a, b) = tokio::join!(
        record(&pool, TENANT, (2027, 1), vec![timely.clone()]),
        record(&pool, TENANT, (2027, 1), vec![respelled])
    );
    assert_eq!((a.unwrap(), b.unwrap()), (first.clone(), first.clone()));

    // The clearing lowers the energy; the notice proves to have been late.
    let corrected = anpassung(2027, 1, dec!(9000000), 10);
    let second = record(&pool, TENANT, (2027, 1), vec![corrected])
        .await
        .unwrap();
    assert_eq!((second.version, second.rechtzeitig_mwh), (2, dec!(0)));
    assert!(!second.veroeffentlichungspflichtig);

    let kept: Vec<(i32, Decimal)> = sqlx::query_as(
        "SELECT version, ausfallarbeit_mwh FROM vorab_information_quarters
          WHERE tenant = $1 ORDER BY version",
    )
    .bind(TENANT)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(kept, [(1, dec!(12000)), (2, dec!(9000))]);

    let other = record(&pool, "other", (2027, 1), vec![timely])
        .await
        .unwrap();
    assert_eq!(other.version, 1, "versions are counted per tenant");
}

/// Two different corrections at once are two versions, not one lost write.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn concurrent_corrections_both_survive() {
    let (pool, _db) = crate::pg_pool().await;
    let (a, b) = tokio::join!(
        record(
            &pool,
            TENANT,
            (2027, 2),
            vec![anpassung(2027, 2, dec!(1), 45)]
        ),
        record(
            &pool,
            TENANT,
            (2027, 2),
            vec![anpassung(2027, 2, dec!(2), 45)]
        )
    );
    let mut versions = [a.unwrap().version, b.unwrap().version];
    versions.sort_unstable();
    assert_eq!(versions, [1, 2]);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_open_quarter_and_an_invalid_tr_are_refused() {
    let (pool, _db) = crate::pg_pool().await;
    let quartal = Quartal::new(2027, 1).unwrap();
    let a = anpassung(2027, 1, dec!(1), 45);
    let open = record_quartal(
        &pool,
        TENANT,
        quartal,
        vec![a.clone()],
        date!(2027 - 03 - 31),
    )
    .await;
    assert_eq!(open.unwrap_err().code(), Some("quarter_not_over"));
    assert!(
        record_quartal(
            &pool,
            TENANT,
            quartal,
            vec![a.clone()],
            date!(2027 - 04 - 01)
        )
        .await
        .is_ok()
    );
    let bad = Anpassung {
        tr_id: "D0000000019".to_owned(),
        ..a
    };
    let refused = record(&pool, TENANT, (2027, 1), vec![bad]).await;
    assert_eq!(refused.unwrap_err().code(), Some("invalid_tr_id"));
}

/// 4 × 1 000 MWh in 2028. Quarter 1 is recorded late, corrected to timely;
/// quarters 2 and 3 are late: 2 000 late − 800 tolerated = 1 200 × 3,90 = 4 680 EUR.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_year_reads_the_latest_version_of_all_four_quarters() {
    let (pool, _db) = crate::pg_pool().await;
    for (quarter, minutes) in [(1, 10), (1, 45), (2, 10), (3, 10)] {
        let a = anpassung(2028, quarter, dec!(1000000), minutes);
        record(&pool, TENANT, (2028, quarter), vec![a])
            .await
            .unwrap();
    }
    let missing = year_recognition(&pool, TENANT, 2028, dec!(200000)).await;
    assert_eq!(missing.unwrap_err().code(), Some("bilanzausgleich_refused"));

    let a = anpassung(2028, 4, dec!(1000000), 45);
    record(&pool, TENANT, (2028, 4), vec![a]).await.unwrap();
    let k = year_recognition(&pool, TENANT, 2028, dec!(200000))
        .await
        .unwrap();
    assert_eq!(k.uebersteigend_mwh, dec!(1200));
    assert_eq!(k.selbstbehalt_eur, dec!(4680));
    assert_eq!(k.anerkennungsfaehig_eur, dec!(195320));
}
