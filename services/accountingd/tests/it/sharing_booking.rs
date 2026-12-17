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
    let ce = mako_service::CloudEvent::new(
        mako_service::source("billingd", TENANT),
        "de.mako.billing.rechnung.erstellt",
        &malo,
        data,
    )
    .with_id("ce-sharing-1");
    let body = ce.to_bytes().unwrap();
    let request = |key: Option<&str>| {
        let mut req = axum::http::Request::post("/webhook")
            .header("content-type", "application/cloudevents+json");
        if let Some(key) = key {
            for (name, value) in mako_service::webhook::configured_headers(
                key,
                &ce.id,
                time::OffsetDateTime::now_utc().unix_timestamp(),
                &body,
            )
            .unwrap()
            {
                req = req.header(name, value);
            }
        }
        req.body(axum::body::Body::from(body.clone())).unwrap()
    };
    for key in [None, Some("wrong-direction")] {
        let refused = app.clone().oneshot(request(key)).await.unwrap();
        assert_eq!(refused.status(), axum::http::StatusCode::UNAUTHORIZED);
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM accounts WHERE tenant=$1 AND malo_id=$2")
            .bind(TENANT)
            .bind(&malo)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let producer: toml::Value =
        toml::from_str(include_str!("../../../../deploy/demo/billingd.toml")).unwrap();
    let key = producer["erp_hmac_secret"].as_str().unwrap();
    let response = app.oneshot(request(Some(key))).await.unwrap();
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
