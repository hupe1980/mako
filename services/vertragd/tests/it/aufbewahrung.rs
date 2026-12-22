//! The retention sweep and the one door it opens in the append-only tables.

use mako_service::policy::ZusatzJahre;
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use super::dispatch_integration::test_pool;

const TENANT: &str = "stadtwerk";

/// A Bestellnachweis received at `eingegangen_am`.
async fn nachweis(pool: &PgPool, tenant: &str, eingegangen_am: OffsetDateTime) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO bestellnachweise
           (tenant, partner, endkunden_angebot_id, angebot_sha256, angezeigte_informationen,
            angezeigte_informationen_sha256, button_beschriftung, dokumente,
            belehrung_angezeigt, wertersatz_info_angezeigt, lieferung_in_widerrufsfrist_verlangt,
            verbraucher, kunde, gewuenschter_lieferbeginn, bestellt_am_gemeldet,
            eingegangen_am, kanal, kanonisch, sha256)
         VALUES ($1, 'web', gen_random_uuid(), 'a', '{}', 'b', 'zahlungspflichtig bestellen',
                 '[]', true, true, false, true, '{}', '2026-01-01', $2, $2, 'WEBSITE',
                 'x'::bytea, encode(sha256('x'::bytea), 'hex'))
         RETURNING id",
    )
    .bind(tenant)
    .bind(eingegangen_am)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// An order on `nachweis` created at `created_at`, in `status`.
async fn bestellung(
    pool: &PgPool,
    tenant: &str,
    nachweis: Uuid,
    status: &str,
    created_at: OffsetDateTime,
) -> Uuid {
    let auftrag = if status == "EINGEGANGEN" {
        r#"{"kunde": {}}"#
    } else {
        "{}"
    };
    sqlx::query_scalar(
        "INSERT INTO bestellungen
           (tenant, partner, idempotency_key, request_sha256, bestellreferenz, status,
            bestellnachweis_id, auftrag, angebot, antwort, antwort_status, created_at)
         VALUES ($1, 'web', gen_random_uuid()::text, 'r', 'ref', $2, $3, $4::jsonb, '{}',
                 '{}', 200, $5)
         RETURNING id",
    )
    .bind(tenant)
    .bind(status)
    .bind(nachweis)
    .bind(auftrag)
    .bind(created_at)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A timely Widerruf of the order `bestellung`, received at `eingegangen_am`.
async fn widerruf(
    pool: &PgPool,
    tenant: &str,
    bestellung: Uuid,
    eingegangen_am: OffsetDateTime,
) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO widerrufe
           (tenant, bestellung_id, kanal, abgesendet_am, eingegangen_am, erklaerung,
            rechtzeitig, wirkung)
         VALUES ($1, $2, 'EMAIL', $3, $3, '{}', true, 'BESTELLUNG_GESCHLOSSEN')
         RETURNING id",
    )
    .bind(tenant)
    .bind(bestellung)
    .bind(eingegangen_am)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn exists(pool: &PgPool, table: &str, id: Uuid) -> bool {
    let sql = match table {
        "widerrufe" => "SELECT EXISTS (SELECT 1 FROM widerrufe WHERE id = $1)",
        "bestellungen" => "SELECT EXISTS (SELECT 1 FROM bestellungen WHERE id = $1)",
        "bestellnachweise" => "SELECT EXISTS (SELECT 1 FROM bestellnachweise WHERE id = $1)",
        other => panic!("no table {other}"),
    };
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// 2015: past a six-year period in any year from 2022 on.
const ALT: OffsetDateTime = time::macros::datetime!(2015-06-01 10:00 UTC);

/// Inside every period.
fn neu() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

/// The sweep deletes an order chain past its six years from its end, and
/// keeps a chain inside them, an open order, a chain whose latest piece is
/// recent, another tenant's rows — and, with extra years set, the rows they
/// cover.
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn the_sweep_deletes_order_correspondence_past_its_period_and_keeps_the_rest() {
    let (pool, _db) = test_pool().await;
    // Past its period: a refused order and a withdrawn one, both from 2015.
    let n1 = nachweis(&pool, TENANT, ALT).await;
    let b1 = bestellung(&pool, TENANT, n1, "ABGELEHNT", ALT).await;
    let n2 = nachweis(&pool, TENANT, ALT).await;
    let b2 = bestellung(&pool, TENANT, n2, "WIDERRUFEN", ALT).await;
    let w2 = widerruf(&pool, TENANT, b2, ALT).await;
    // Kept: inside the period, still open, a recent Widerruf, another tenant.
    let n3 = nachweis(&pool, TENANT, neu()).await;
    let b3 = bestellung(&pool, TENANT, n3, "ABGELEHNT", neu()).await;
    let n4 = nachweis(&pool, TENANT, ALT).await;
    let b4 = bestellung(&pool, TENANT, n4, "EINGEGANGEN", ALT).await;
    let n5 = nachweis(&pool, TENANT, ALT).await;
    let b5 = bestellung(&pool, TENANT, n5, "WIDERRUFEN", ALT).await;
    let w5 = widerruf(&pool, TENANT, b5, neu()).await;
    let n6 = nachweis(&pool, "anderer", ALT).await;
    let b6 = bestellung(&pool, "anderer", n6, "ABGELEHNT", ALT).await;

    // Forty extra years on the orders keep b1 and b2, so their Nachweise stay.
    let mut zusatz = ZusatzJahre::new();
    zusatz.insert("bestellungen".to_owned(), 40);
    let heute = mako_fristen::heute();
    let geloescht = vertragd::aufbewahrung::sweep(&pool, TENANT, &zusatz, heute)
        .await
        .unwrap();
    assert_eq!(
        geloescht,
        [
            ("widerrufe", 1),
            ("bestellungen", 0),
            ("bestellnachweise", 0)
        ]
    );
    assert!(!exists(&pool, "widerrufe", w2).await);
    for (table, id) in [
        ("bestellungen", b1),
        ("bestellungen", b2),
        ("bestellnachweise", n1),
    ] {
        assert!(
            exists(&pool, table, id).await,
            "{table} {id} kept for the extra years"
        );
    }

    let geloescht = vertragd::aufbewahrung::sweep(&pool, TENANT, &ZusatzJahre::new(), heute)
        .await
        .unwrap();
    assert_eq!(
        geloescht,
        [
            ("widerrufe", 0),
            ("bestellungen", 2),
            ("bestellnachweise", 2)
        ]
    );
    for (table, id) in [
        ("bestellungen", b1),
        ("bestellungen", b2),
        ("bestellnachweise", n1),
        ("bestellnachweise", n2),
    ] {
        assert!(
            !exists(&pool, table, id).await,
            "{table} {id} past its period"
        );
    }
    for (table, id) in [
        ("bestellnachweise", n3),
        ("bestellungen", b3),
        ("bestellnachweise", n4),
        ("bestellungen", b4),
        ("bestellnachweise", n5),
        ("bestellungen", b5),
        ("widerrufe", w5),
        ("bestellnachweise", n6),
        ("bestellungen", b6),
    ] {
        assert!(exists(&pool, table, id).await, "{table} {id} kept");
    }
}

/// An append-only table admits exactly one DELETE: of a row past its floor,
/// inside the sweep's transaction. Every other DELETE and every UPDATE still
/// raises.
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn an_expired_append_only_row_is_deletable_only_by_the_sweep() {
    let (pool, _db) = test_pool().await;
    let alt_n = nachweis(&pool, TENANT, ALT).await;
    let neu_n = nachweis(&pool, TENANT, neu()).await;
    let alt_w = widerruf(
        &pool,
        TENANT,
        bestellung(&pool, TENANT, neu_n, "WIDERRUFEN", neu()).await,
        ALT,
    )
    .await;
    let neu_w = widerruf(
        &pool,
        TENANT,
        bestellung(&pool, TENANT, neu_n, "WIDERRUFEN", neu()).await,
        neu(),
    )
    .await;
    let refused =
        |e: sqlx::Error| e.as_database_error().unwrap().code().as_deref() == Some("23001");
    for (table, delete, update, alt, neu) in [
        (
            "widerrufe",
            "DELETE FROM widerrufe WHERE id = $1",
            "UPDATE widerrufe SET tenant = tenant WHERE id = $1",
            alt_w,
            neu_w,
        ),
        (
            "bestellnachweise",
            "DELETE FROM bestellnachweise WHERE id = $1",
            "UPDATE bestellnachweise SET tenant = tenant WHERE id = $1",
            alt_n,
            neu_n,
        ),
    ] {
        // Outside the sweep: refused, even past the floor.
        let e = sqlx::query(delete)
            .bind(alt)
            .execute(&pool)
            .await
            .unwrap_err();
        assert!(refused(e), "{table}: a plain DELETE of an expired row");
        for (statement, id, what) in [
            (update, alt, "an UPDATE inside the sweep"),
            (delete, neu, "a DELETE of a row inside its period"),
        ] {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('mako.aufbewahrung_sweep', 'an', true)")
                .execute(&mut *tx)
                .await
                .unwrap();
            let e = sqlx::query(statement)
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap_err();
            assert!(refused(e), "{table}: {what}");
        }
    }
    // Inside the sweep, past the floor: admitted (the Widerruf first — it
    // is the row nothing else cites).
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('mako.aufbewahrung_sweep', 'an', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM widerrufe WHERE id = $1")
        .bind(alt_w)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM bestellnachweise WHERE id = $1")
        .bind(alt_n)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(!exists(&pool, "widerrufe", alt_w).await);
    assert!(!exists(&pool, "bestellnachweise", alt_n).await);
}
