//! The retention sweep over issued documents and the one door it opens.

use mako_service::Daemon as _;
use mako_service::policy::ZusatzJahre;
use mako_test_support::postgres::{Database, postgres};
use sqlx::{ConnectOptions as _, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

const TENANT: &str = "stadtwerk";

async fn test_pool() -> Database {
    let (pool, container) = postgres(5).await;
    let mut config: outputd::config::OutputdConfig =
        toml::from_str(include_str!("../../../../deploy/demo/outputd.toml")).unwrap();
    config.database.url = pool.connect_options().to_url_lossy().to_string();
    outputd::Outputd::migrate(&config, &pool).await.unwrap();
    (pool, container)
}

/// An issued document of `kind`, issued at `issued_at`, with a PORTAL delivery.
async fn document(pool: &PgPool, tenant: &str, kind: &str, issued_at: OffsetDateTime) -> Uuid {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO documents
           (tenant, kind, template_hash, subject_ref, content, content_sha256, byte_size,
            anrede, issued_at)
         VALUES ($1, $2, 'h', gen_random_uuid()::text, 'x'::bytea, 's', 1, 'sie', $3)
         RETURNING document_id",
    )
    .bind(tenant)
    .bind(kind)
    .bind(issued_at)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO document_deliveries (document_id, tenant, channel, status, delivered_at)
         VALUES ($1, $2, 'PORTAL', 'DELIVERED', $3)",
    )
    .bind(id)
    .bind(tenant)
    .bind(issued_at)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn exists(pool: &PgPool, id: Uuid) -> (bool, bool) {
    sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM documents WHERE document_id = $1),
                EXISTS (SELECT 1 FROM document_deliveries WHERE document_id = $1)",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The start of the year `n` years before this one, Berlin.
fn jahre_her(n: i32) -> OffsetDateTime {
    let heute = mako_fristen::heute();
    let tag = time::Date::from_calendar_date(heute.year() - n, time::Month::June, 15).unwrap();
    mako_fristen::berlin_midnight(tag)
}

/// A letter seven years old is past its six; an invoice and a Mahnung of the
/// same age are inside their eight, and one nine years old is past them. The
/// delivery evidence goes with its document; another tenant's stays; extra
/// years keep what they cover.
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn the_sweep_deletes_documents_past_the_period_of_their_kind() {
    let (pool, _db) = test_pool().await;
    let brief_7 = document(&pool, TENANT, "PREISANPASSUNG", jahre_her(7)).await;
    let rechnung_7 = document(&pool, TENANT, "INVOICE", jahre_her(7)).await;
    let mahnung_7 = document(&pool, TENANT, "MAHNUNG", jahre_her(7)).await;
    let rechnung_9 = document(&pool, TENANT, "INVOICE", jahre_her(9)).await;
    let brief_5 = document(&pool, TENANT, "VERTRAGSBESTAETIGUNG", jahre_her(5)).await;
    let fremd = document(&pool, "anderer", "PREISANPASSUNG", jahre_her(9)).await;
    let heute = mako_fristen::heute();

    let mut zusatz = ZusatzJahre::new();
    zusatz.insert("documents".to_owned(), 3);
    assert_eq!(
        outputd::aufbewahrung::sweep(&pool, TENANT, &zusatz, heute)
            .await
            .unwrap(),
        0,
        "three extra years keep every document"
    );

    assert_eq!(
        outputd::aufbewahrung::sweep(&pool, TENANT, &ZusatzJahre::new(), heute)
            .await
            .unwrap(),
        2
    );
    for id in [brief_7, rechnung_9] {
        assert_eq!(
            exists(&pool, id).await,
            (false, false),
            "{id} past its period"
        );
    }
    for id in [rechnung_7, mahnung_7, brief_5, fremd] {
        assert_eq!(exists(&pool, id).await, (true, true), "{id} kept");
    }
}

/// A document can be deleted only by the sweep, and only past its floor: a
/// plain DELETE is refused even for an expired one, and inside the sweep an
/// invoice inside its eight years is refused.
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn an_issued_document_is_deletable_only_by_the_sweep_past_its_floor() {
    let (pool, _db) = test_pool().await;
    let mahnung_9 = document(&pool, TENANT, "MAHNUNG", jahre_her(9)).await;
    let rechnung_7 = document(&pool, TENANT, "INVOICE", jahre_her(7)).await;
    let delete = "DELETE FROM documents WHERE document_id = $1";
    let refused =
        |e: sqlx::Error| e.as_database_error().unwrap().code().as_deref() == Some("23001");

    let e = sqlx::query(delete)
        .bind(mahnung_9)
        .execute(&pool)
        .await
        .unwrap_err();
    assert!(refused(e), "a plain DELETE of an expired document");

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('mako.aufbewahrung_sweep', 'an', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let e = sqlx::query(delete)
        .bind(rechnung_7)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert!(refused(e), "an invoice inside its eight years");
    drop(tx);

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('mako.aufbewahrung_sweep', 'an', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(delete)
        .bind(mahnung_9)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(exists(&pool, mahnung_9).await, (false, false));
}
