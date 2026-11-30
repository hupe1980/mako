//! Dated reseller evidence gates the invoice and its financial events.

use super::{MALO, TENANT, test_pool};
use axum::{
    Extension, Json, Router,
    routing::{get, post},
};
use billingd::handlers::{post_calculate, post_preview};
use mako_service::{cedar::CedarEnforcer, oidc::OidcVerifier};
use serde_json::{Value, json};
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn stored_recipient_claim_requires_current_evidence_from_both_parties() {
    let (pool, _database) = test_pool("reseller_evidence").await.expect("PostgreSQL");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut deps = super::discovery::deps(&base);
    let config = Arc::get_mut(&mut Arc::get_mut(&mut deps).unwrap().cfg).unwrap();
    let evidence = |reference, until| json!({"reference":reference, "valid_from":"2026-01-01","valid_until":until});
    config.electricity_reseller_issuers.insert(
        TENANT.parse().unwrap(),
        vec![serde_json::from_value(evidence("issuer", "2026-12-31")).unwrap()],
    );
    let contract = json!({
        "vertrag":{"id":"retail","vertragsbeginn":"2026-01-01","kuendigungsfrist_monate":1},
        "rechnungsempfaenger":{"name":"Stromhandel","stromwiederverkaeufer":true,
            "electricity_reseller_evidence":[evidence("recipient", "2026-01-31")]}
    });
    let app = Router::new()
        .route(
            "/api/v1/vertraege/by-malo/{id}",
            get(
                move |axum::extract::Query(query): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| async move {
                    if query.get("from").map(String::as_str) == Some("2026-03-01") {
                        return Json(json!({"vertrag":false}));
                    }
                    Json(contract)
                },
            ),
        )
        .route("/api/v1/billing/{id}/calculate", post(post_calculate))
        .route("/api/v1/billing/{id}/preview", post(post_preview))
        .layer(Extension(Arc::new(
            CedarEnforcer::from_policy_str(include_str!("../../../policies/billingd.cedar"))
                .unwrap(),
        )))
        .layer(Extension(OidcVerifier::disabled(TENANT)))
        .layer(Extension(deps))
        .layer(Extension(pool.clone()));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let calculate = |action, from, to| {
        client.post(format!("{base}/api/v1/billing/{MALO}/{action}")).json(&json!({
        "lf_mp_id":TENANT, "period_from":from, "period_to":to,
        "tariff":{"category":"STROM","product_code":"STROM-BASIS","arbeitspreis_ct_per_kwh":"30"},
        "meter":{"arbeitsmenge_kwh":"100"}
    })).send()
    };
    for action in ["preview", "calculate"] {
        let response = calculate(action, "2026-02-01", "2026-02-28").await.unwrap();
        let status = response.status();
        let body: Value = response.json().await.unwrap();
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], "RESELLER_EVIDENCE_REQUIRED");
        assert_eq!(
            body["error"]["evidence"],
            json!([{"party":"recipient","reason":"expired"}])
        );
    }
    // The claim itself lives on the buyer. A failed decode must never clear it.
    for action in ["preview", "calculate"] {
        let response = calculate(action, "2026-03-01", "2026-03-31").await.unwrap();
        assert_eq!(response.status(), 502);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["code"],
            "UPSTREAM_UNAVAILABLE"
        );
    }
    let committed: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billing_records), (SELECT count(*) FROM event_outbox)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(committed, (0, 0));
    let response = calculate("calculate", "2026-01-01", "2026-01-31")
        .await
        .unwrap();
    let status = response.status();
    let invoice: Value = response.json().await.unwrap();
    assert_eq!(status, 201, "{invoice}");
    let charges = invoice["rated_charges"].as_array().unwrap();
    assert!(!charges.is_empty());
    assert!(
        charges.iter().all(|line| line["tax_category"] == "AE"),
        "{charges:?}"
    );
    server.abort();
}
