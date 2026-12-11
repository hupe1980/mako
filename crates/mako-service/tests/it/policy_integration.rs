//! Real-PostgreSQL tests for `service_policy_log`, the runner's record of
//! which value each operator setting first ran under.
//!
//! `#[ignore]`d by default (Docker required):
//!
//! ```bash
//! cargo test -p mako-service --test it -- --include-ignored --test-threads=1 policy_integration::
//! ```

use mako_service::policy::{self, PolicyClass, PolicyEntry, PolicyReport};
use mako_test_support::postgres::{Database, postgres};

async fn boot() -> Database {
    let (pool, container) = postgres(3).await;
    policy::ensure_schema(&pool).await.expect("schema");
    (pool, container)
}

fn report(form: &str) -> PolicyReport {
    let mut r = PolicyReport::new().posture_flag("allow_insecure_no_auth", false);
    r.entries.push(PolicyEntry {
        key: "settlement_form".into(),
        value: form.into(),
        origin: policy::Origin::Explicit,
        class: PolicyClass::Policy,
        quelle: Some("§ 14 Abs. 5 Satz 2 UStG".into()),
        doc: Some("@/docs/services/billingd.md#policy-settlement-form".into()),
        insecure: false,
        review_by: None,
        review_grund: None,
    });
    r
}

async fn rows(pool: &sqlx::PgPool, key: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM service_policy_log WHERE service = 'billingd' AND key = $1",
    )
    .bind(key)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Two boots under different values leave two rows and one change with the
/// old value; two identical boots leave one row.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_changed_value_appends_a_row_and_an_unchanged_one_does_not() {
    let (pool, _postgres) = boot().await;

    let first = policy::record(&pool, "billingd", &report("endrechnung"))
        .await
        .unwrap();
    assert!(first.iter().all(|c| c.old.is_none()), "{first:?}");
    let same = policy::record(&pool, "billingd", &report("endrechnung"))
        .await
        .unwrap();
    assert!(same.is_empty(), "{same:?}");
    assert_eq!(rows(&pool, "settlement_form").await, 1);

    let changed = policy::record(&pool, "billingd", &report("restrechnung"))
        .await
        .unwrap();
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0].key, "settlement_form");
    assert_eq!(changed[0].old.as_deref(), Some("endrechnung"));
    assert_eq!(changed[0].new, "restrechnung");
    assert_eq!(rows(&pool, "settlement_form").await, 2);
    assert_eq!(rows(&pool, "allow_insecure_no_auth").await, 1);
}
