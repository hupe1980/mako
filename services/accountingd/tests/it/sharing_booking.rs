//! The webhook books the gross amount from billingd's SHARING invoice fixture.

use mako_test_support::postgres::postgres;
use sqlx::ConnectOptions as _;
use testcontainers::ContainerAsync;
use testcontainers_modules::postgres::Postgres;

const TENANT: &str = "stadtwerke-musterstadt";

const FIXTURE: &str =
    include_str!("../../../billingd/tests/fixtures/sharing_rechnung_erstellt.json");

async fn app() -> (axum::Router, sqlx::PgPool, ContainerAsync<Postgres>) {
    let (pool, pg) = postgres(4).await;
    let url = pool.connect_options().to_url_lossy().to_string();
    let mut cfg: toml::Value =
        toml::from_str(include_str!("../../../../deploy/demo/accountingd.toml"))
            .expect("the demo configuration parses");
    cfg["database"]["url"] = toml::Value::String(url);
    if let Some(db) = cfg["database"].as_table_mut() {
        db.remove("migration_url");
    }
    let cfg = cfg.try_into().expect("an accountingd configuration");
    let app = mako_service::build_for_test_on::<accountingd::Accountingd>(cfg, pool.clone())
        .await
        .expect("the router builds");
    (app, pool, pg)
}

/// **Invariant: the receivable booked for a SHARING invoice is the invoice's
/// gross, § 42c credit included.**
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_sharing_invoice_is_booked_at_its_gross() {
    use tower::ServiceExt as _;
    let (app, pool, _pg) = app().await;
    let mut data: serde_json::Value = serde_json::from_str(FIXTURE).expect("the fixture");
    data["record_id"] = serde_json::json!(uuid::Uuid::new_v4());
    let malo = data["malo_id"].as_str().expect("malo_id").to_owned();
    let gross: rust_decimal::Decimal = data["rechnung"]["gesamtbrutto"]["wert"]
        .as_str()
        .expect("gesamtbrutto")
        .parse()
        .expect("a decimal");
    let ce = serde_json::json!({
        "specversion": "1.0",
        "id": "ce-sharing-1",
        "source": mako_service::source("billingd", TENANT),
        "dataclassification": "confidential", "dataregulation": "GDPR", "datacategory": "standard",
        "type": "de.mako.billing.rechnung.erstellt",
        "time": "2026-08-03T08:00:00Z",
        "subject": malo,
        "datacontenttype": "application/json",
        "data": data,
    });
    let response = app
        .oneshot(
            axum::http::Request::post("/webhook")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(ce.to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    assert!(response.status().is_success(), "{}", response.status());

    let booked: i64 =
        sqlx::query_scalar("SELECT balance_ct FROM accounts WHERE tenant = $1 AND malo_id = $2")
            .bind(TENANT)
            .bind(&malo)
            .fetch_one(&pool)
            .await
            .expect("the account");
    assert_eq!(
        rust_decimal::Decimal::from(booked),
        gross * rust_decimal::Decimal::ONE_HUNDRED,
        "the receivable is the invoice's gross, the § 42c credit included"
    );
}
