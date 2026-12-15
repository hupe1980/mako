//! A revised reading reverses exactly the last issued bill.

use super::{MALO, TENANT, test_pool};
use axum::{Extension, Router, routing::post};
use billingd::handlers::{post_calculate, post_correction, post_invoice_versenden, post_preview};
use mako_service::{cedar::CedarEnforcer, oidc::OidcVerifier};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn successive_readings_issue_one_cancellation_and_one_replacement_together() {
    let (pool, _database) = test_pool("replacement").await.expect("PostgreSQL");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let delivered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let requested = delivered.clone();
    let mut revised_deps = super::discovery::deps(&base);
    let revised_cfg = Arc::get_mut(&mut Arc::get_mut(&mut revised_deps).unwrap().cfg).unwrap();
    revised_cfg
        .rates
        .get_or_insert_with(Default::default)
        .mwst_rate = Some(rust_decimal::dec!(0.07));
    let app = Router::new()
        .route("/api/v1/billing/{id}/preview", post(post_preview))
        .route("/api/v1/documents/issue/INVOICE", post(move |axum::Json(doc): axum::Json<Value>| {
            let requested = requested.clone();
            async move {
                requested.lock().unwrap().push(doc["subject_ref"].clone());
                axum::Json(json!({"document_id": uuid::Uuid::new_v4(), "template_hash":"a".repeat(64)}))
            }
        }))
        .route("/api/v1/billing/{id}/versenden", post(post_invoice_versenden))
        .route("/api/v1/billing/{id}/calculate", post(post_calculate))
        .route("/api/v1/billing/{id}/correction", post(post_correction).layer(Extension(revised_deps)))
        .layer(Extension(Arc::new(
            CedarEnforcer::from_policy_str(include_str!("../../../policies/billingd.cedar"))
                .unwrap(),
        )))
        .layer(Extension(OidcVerifier::disabled(TENANT)))
        .layer(Extension(super::discovery::deps(&base)))
        .layer(Extension(pool.clone()));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let reading = |kwh| {
        json!({
            "lf_mp_id":TENANT, "period_from":"2026-01-01","period_to":"2026-01-31",
            "tariff":{"category":"STROM","product_code":"STROM-BASIS","arbeitspreis_ct_per_kwh":"30"},
            "meter":{"arbeitsmenge_kwh":kwh}
        })
    };
    let mut claimed = reading("100");
    claimed["recipient_electricity_reseller"] = json!(true);
    for action in ["preview", "calculate"] {
        let response = client
            .post(format!("{base}/api/v1/billing/{MALO}/{action}"))
            .json(&claimed)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let refusal: Value = response.json().await.unwrap();
        assert_eq!(status, 422, "{refusal}");
        assert_eq!(refusal["error"]["code"], "RESELLER_EVIDENCE_REQUIRED");
        assert_eq!(
            refusal["error"]["evidence"],
            json!([{"party":"issuer","reason":"missing"},{"party":"recipient","reason":"missing"}])
        );
    }
    let committed: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billing_records), (SELECT count(*) FROM event_outbox)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(committed, (0, 0));
    let response = client
        .post(format!("{base}/api/v1/billing/{MALO}/calculate"))
        .json(&reading("100"))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let mut current: Value = response.json().await.unwrap();
    assert_eq!(status, 201, "{current}");
    let amount = |v: &Value| serde_json::from_value::<Decimal>(v.clone()).unwrap();
    let mut basis = current["rated_charges"].as_array().unwrap().clone();
    let mut emitted = std::collections::HashSet::new();
    for (index, quantity) in ["120", "90"].into_iter().enumerate() {
        let id = current["id"].as_str().unwrap();
        let endpoint = format!("{base}/api/v1/billing/{id}/correction");
        let submit = |replacement| {
            client
                .post(&endpoint)
                .json(&json!({"reason":"Revised meter reading","replacement":replacement}))
                .send()
        };
        let mut typo = reading(quantity);
        typo["rechnungsnumer"] = json!("invalid");
        let refusal = submit(typo).await.unwrap();
        assert_eq!(refusal.status(), 422);
        let error = refusal.json::<Value>().await.unwrap();
        assert_eq!(error["code"], "invalid_request_body", "{error}");
        assert!(error["detail"].as_str().unwrap().contains("rechnungsnumer"));
        let mut duplicate_number = reading(quantity);
        duplicate_number["rechnungsnummer"] = current["rechnungsnummer"].clone();
        let failed = submit(duplicate_number).await.unwrap();
        let status = failed.status();
        assert_eq!(status, 409, "{}", failed.text().await.unwrap());
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM billing_records")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 1 + 2 * index as i64);

        let (left, right) = tokio::join!(submit(reading(quantity)), submit(reading(quantity)));
        let (left, right) = (left.unwrap(), right.unwrap());
        let (response, retry) = if left.status() == 201 {
            (left, right)
        } else {
            (right, left)
        };
        let status = response.status();
        let next: Value = response.json().await.unwrap();
        assert_eq!(status, 201, "{next}");
        let retry_status = retry.status();
        let refused: Value = retry.json().await.unwrap();
        assert_eq!(retry_status, 409, "{refused}");
        assert_eq!(refused["error"]["replacement_id"], next["id"], "{refused}");
        let credit = &next["correction"];
        assert_eq!(credit["original_id"], current["id"]);
        assert_eq!(
            amount(&credit["credit_brutto_eur"]),
            -amount(&current["brutto_eur"])
        );
        assert_eq!(credit["rated_charges"], json!([]));
        let preview: Value = client
            .post(format!("{base}/api/v1/billing/{MALO}/preview"))
            .json(&reading(quantity))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let valuations = preview["rated_charges"].as_array().unwrap();
        let deltas = next["rated_charges"].as_array().unwrap();
        assert!(!deltas.is_empty());
        let mut changed = 0;
        for new in valuations {
            let old = basis
                .iter()
                .find(|v| v["client_reference"] == new["client_reference"])
                .unwrap();
            let difference =
                amount(&new["net_amount"]["value"]) - amount(&old["net_amount"]["value"]);
            if difference.is_zero() && old["quantity"] == new["quantity"] {
                continue;
            }
            changed += 1;
            let delta = deltas
                .iter()
                .find(|v| v["corrects"] == old["client_reference"])
                .unwrap();
            assert_eq!(amount(&delta["net_amount"]["value"]), difference);
            assert_eq!(delta["tax_rate"], old["tax_rate"]);
            assert_eq!(delta["tax_category"], old["tax_category"]);
            assert!(emitted.insert(delta["client_reference"].as_str().unwrap().to_owned()));
        }
        assert_eq!(changed, deltas.len());
        basis.clone_from(valuations);
        let stored: (String, Value) =
            sqlx::query_as("SELECT outcome, rechnung_json FROM billing_records WHERE id=$1")
                .bind(uuid::Uuid::parse_str(id).unwrap())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            stored,
            ("cancelled".to_owned(), current["rechnung"].clone())
        );
        let transaction_sizes: Vec<i64> = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE ce_type='de.mako.billing.rechnung.erstellt' GROUP BY txid ORDER BY min(seq)")
            .fetch_all(&pool).await.unwrap();
        assert_eq!(
            transaction_sizes,
            if index == 0 {
                vec![1, 2]
            } else {
                vec![1, 2, 2]
            }
        );
        let linked: Vec<Value> = sqlx::query_scalar(
            "SELECT c.envelope FROM event_outbox c JOIN event_outbox i
             ON c.txid=i.txid AND c.envelope->>'causationid'=i.envelope->>'id'
             WHERE c.ce_type='de.mako.billing.charge.rated'
               AND i.ce_type='de.mako.billing.rechnung.erstellt'
               AND c.envelope->>'correlationid'=$1 ORDER BY c.seq",
        )
        .bind(next["id"].as_str().unwrap())
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(linked.len(), deltas.len());
        for (envelope, line) in linked.iter().zip(deltas) {
            assert!(mako_service::cloudevent::accepts_handling(envelope));
            assert_eq!(
                envelope["dataschema"],
                "urn:open-utility-stack:rated-charge:1"
            );
            assert_eq!(envelope["subject"], line["client_reference"]);
            assert_eq!(envelope["partitionkey"], line["source_reference"]);
            assert_eq!(&envelope["data"], line);
        }
        let replay = submit(reading(quantity)).await.unwrap();
        assert_eq!(replay.status(), 409);
        let refused: Value = replay.json().await.unwrap();
        assert_eq!(refused["error"]["replacement_id"], next["id"], "{refused}");
        let delivery = client
            .post(format!(
                "{base}/api/v1/billing/{}/versenden",
                next["id"].as_str().unwrap()
            ))
            .send()
            .await
            .unwrap();
        let status = delivery.status();
        assert_eq!(status, 202, "{}", delivery.text().await.unwrap());
        assert_eq!(
            *delivered.lock().unwrap(),
            [
                credit["rechnungsnummer"].clone(),
                next["rechnungsnummer"].clone()
            ]
        );
        delivered.lock().unwrap().clear();
        current = next;
    }
    let balance: Decimal = sqlx::query_scalar("SELECT sum(total_brutto_eur) FROM billing_records")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(balance, amount(&current["brutto_eur"]));
    let cancelled = client
        .post(format!(
            "{base}/api/v1/billing/{}/correction",
            current["id"].as_str().unwrap()
        ))
        .json(&json!({"reason":"End settlement"}))
        .send()
        .await
        .unwrap();
    assert_eq!(cancelled.status(), 201);
    let remaining: Decimal = sqlx::query_scalar("SELECT sum((envelope->'data'->'net_amount'->>'value')::numeric) FROM event_outbox WHERE ce_type='de.mako.billing.charge.rated'").fetch_one(&pool).await.unwrap();
    assert!(
        remaining.is_zero(),
        "a final cancellation must close every booked line"
    );
    server.abort();
}
