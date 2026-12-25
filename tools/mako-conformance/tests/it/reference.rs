//! Every suite holds against its reference service: vertragd, built through
//! its own `Daemon::build` with its subscription worker running, on a real
//! PostgreSQL, behind production OIDC whose principals are service keys.
//!
//! ```bash
//! just test-conformance-db
//! ```
use std::sync::Arc;

use mako_service::Daemon;
use serde_json::json;

const TENANT: &str = "conformance-stadtwerk";
const LF_MP_ID: &str = "9900357000004";
const OPERATOR: &str = "conformance-operator-key";
const REFUSED: &str = "conformance-nb-key";
const INBOUND: &str = "conformance-inbound-secret";

/// A discovery document and an empty JWKS: production OIDC on this machine,
/// its principals the service keys.
async fn issuer() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let discovery = json!({ "issuer": base, "jwks_uri": format!("{base}/jwks") });
    let app = axum::Router::new()
        .route(
            "/.well-known/openid-configuration",
            axum::routing::get(move || {
                let d = discovery.clone();
                async move { axum::Json(d) }
            }),
        )
        .route(
            "/jwks",
            axum::routing::get(|| async { axum::Json(json!({ "keys": [] })) }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    base
}

fn historical_examples() -> std::collections::BTreeMap<String, serde_json::Value> {
    serde_json::from_str(include_str!("fixtures/vertragd-history.json")).unwrap()
}

/// The same native withdrawal type carries two different product transitions.
#[test]
fn the_withdrawal_schema_accepts_both_product_outcomes() {
    use mako_events::vertrag::{GEKUENDIGT, WIDERRUF_EINGEGANGEN};

    let examples = historical_examples();
    let schema = mako_conformance::documents::event_schemas("vertragd")
        .find(|(kind, _)| *kind == WIDERRUF_EINGEGANGEN)
        .unwrap()
        .1;
    let schema = serde_json::from_str(schema).unwrap();
    let validator = jsonschema::draft202012::new(&schema).unwrap();
    for (state, previous, effect) in [
        ("cancelled", "created", "STORNIERT"),
        ("pendingTerminate", "active", "LIEFERENDE"),
    ] {
        let mut product = examples[GEKUENDIGT].clone();
        product["state"] = json!(state);
        product["previous_state"] = json!(previous);
        product["reason"]["code"] = json!("withdrawn");
        let mut detail = examples[WIDERRUF_EINGEGANGEN].clone();
        detail["type"] = json!(WIDERRUF_EINGEGANGEN);
        detail["widerruf"]["rechtzeitig"] = json!(true);
        detail["widerruf"]["wirkung"] = json!(effect);
        if state == "pendingTerminate" {
            detail["widerruf"]["lieferende"] = product["effective"]["date"].clone();
        }
        product["extensions"]["de.mako"] = detail;
        validator
            .validate(&product)
            .unwrap_or_else(|e| panic!("{state}: {e}"));
    }
}

/// A consumer finds its order by `client_reference`, so the published example of
/// a confirmed supply names it, and it is the native payload's `bestellreferenz`.
#[test]
fn the_confirmed_supply_names_the_order_it_came_from() {
    let examples = historical_examples();
    let example = &examples[mako_events::vertrag::LIEFERBEGINN_BESTAETIGT];
    let reference = example["client_reference"].as_str().expect("an order");
    assert_eq!(
        example["extensions"]["de.mako"]["bestellreferenz"],
        reference
    );
}

/// A schema that admits every JSON object would pass the positive replay. Each
/// contract must refuse a payload missing its contract or order identity.
#[test]
fn the_historical_examples_need_an_identity_and_a_published_shape() {
    let mut examples = historical_examples();
    for (ty, text) in mako_conformance::documents::event_schemas("vertragd") {
        if matches!(
            ty,
            mako_events::vertrag::ERSATZVERSORGUNG_BEGONNEN | mako_events::vertrag::ERSTELLT
        ) {
            continue;
        }
        let mut example = examples
            .remove(ty)
            .expect("historical example for this type");
        let schema: serde_json::Value = serde_json::from_str(text).unwrap();
        let validator = jsonschema::draft202012::new(&schema).unwrap();
        assert!(
            validator.is_valid(&example),
            "invalid reference fixture for {ty}"
        );
        let fields = example.as_object_mut().unwrap();
        let identity = if fields.contains_key("order") {
            "order"
        } else if fields.contains_key("product") {
            "product"
        } else if fields.contains_key("client_reference") {
            "client_reference"
        } else if ty == mako_events::vertrag::PARTY_ERASED {
            "subject"
        } else if fields.contains_key("bestellung_id") {
            "bestellung_id"
        } else {
            "vertrag_id"
        };
        fields.remove(identity);
        assert!(
            !validator.is_valid(&example),
            "{ty} admits a missing {identity}"
        );
    }
    assert!(examples.is_empty(), "fixture with no published schema");
}

/// Replay historical examples alongside a real worker-generated termination.
async fn seed_history(pool: &sqlx::PgPool, cfg: &vertragd::config::VertragdConfig) {
    sqlx::query("WITH customer AS (
            INSERT INTO kunden (tenant, kundentyp) VALUES ($1, 'B2C') RETURNING id
        ), contract AS (
            INSERT INTO versorgungsvertraege (customer_id, tenant, vertragsbeginn, kundentyp, status)
            SELECT id, $1, DATE '2020-01-01','B2C','AKTIV' FROM customer RETURNING id
        ) INSERT INTO vertragskomponenten (vertrag_id, tenant, sparte, lf_mp_id, lieferbeginn, lieferende, status)
          SELECT id, $1, 'STROM', $2, DATE '2020-01-01', DATE '2020-06-30','AKTIV' FROM contract")
        .bind(TENANT).bind(LF_MP_ID).execute(pool).await.unwrap();
    vertragd::workers::ablauf(pool, cfg).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    for (event_type, data) in historical_examples() {
        if event_type == mako_events::vertrag::BELIEFERUNG_BEENDET {
            continue;
        }
        assert_ne!(event_type, mako_events::vertrag::ERSATZVERSORGUNG_BEGONNEN);
        let source = mako_service::source("vertragd", TENANT);
        let schema = match data["profile"].as_str() {
            Some("order@1") => "urn:open-utility-stack:order:1".to_owned(),
            Some("product-lifecycle@1") => "urn:open-utility-stack:product-lifecycle:1".to_owned(),
            Some("product-notice@1") => "urn:open-utility-stack:product-notice:1".to_owned(),
            Some("erasure@1") => "urn:open-utility-stack:erasure:1".to_owned(),
            Some(profile) => panic!("unrecognised historical profile {profile}"),
            None => mako_service::cloudevent::schema_url(&event_type),
        };
        let event = if event_type == mako_events::vertrag::PARTY_ERASED {
            mako_service::CloudEvent::new_subjectless(source, &event_type, data)
        } else {
            let (subject, correlation) = if data.get("order").is_some() {
                (&data["client_reference"], &data["order"]["id"])
            } else if data.get("client_reference").is_some() && data["profile"] == "order@1" {
                (&data["client_reference"], &data["client_reference"])
            } else if data.get("product").is_some() {
                (&data["product"]["id"], &data["product"]["id"])
            } else if data.get("bestellung_id").is_some() {
                (&data["bestellreferenz"], &data["bestellung_id"])
            } else {
                (&data["vertrag_id"], &data["vertrag_id"])
            };
            mako_service::CloudEvent::new(
                source,
                &event_type,
                subject.as_str().unwrap(),
                data.clone(),
            )
            .extension("correlationid", correlation.as_str().unwrap())
        }
        .with_dataschema(schema)
        .extension("tenantid", TENANT);
        mako_service::outbox::enqueue(&mut tx, &event)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn vertragd_keeps_its_own_contract() {
    let (pool, _pg) = mako_test_support::postgres::postgres(4).await;
    let url = mako_test_support::postgres::database_url(&pool);

    let issuer = issuer().await;
    let cfg: vertragd::config::VertragdConfig = serde_json::from_value(json!({
        "database": { "url": url },
        "tenant": TENANT,
        "lf_mp_id": LF_MP_ID,
        "processd_url": "http://processd.invalid",
        "accountingd_url": "http://accountingd.invalid",
        "edmd_url": "http://edmd.invalid",
        "inbound_secret": INBOUND,
        "oidc": {
            "issuer": issuer,
            "audience": "mako",
            "service_keys": [
                { "name": "operator", "key": OPERATOR, "roles": ["LF", "ADMIN"] },
                { "name": "nb", "key": REFUSED, "roles": ["NB"] },
            ],
        },
        "subscriptions": { "allow_loopback": true },
        // MCP takes the same two principals as named keys.
        "mcp": {
            "named_keys": [
                { "name": "operator", "api_key": OPERATOR, "roles": ["LF", "ADMIN"] },
                { "name": "nb", "api_key": REFUSED, "roles": ["NB"] },
            ],
        },
    }))
    .expect("config");
    vertragd::daemon::Vertragd::migrate(&cfg, &pool)
        .await
        .expect("migrate");
    seed_history(&pool, &cfg).await;
    let ctx = mako_service::ServiceContext {
        pool: Some(pool),
        http: reqwest::Client::new(),
        shutdown: tokio_util::sync::CancellationToken::new(),
        einrichtung: Arc::new(mako_service::setup::Einrichtung::neu(
            "vertragd",
            env!("CARGO_PKG_VERSION"),
            Vec::new(),
            mako_service::policy::PolicyReport::new(),
            Vec::new(),
        )),
    };
    let router = vertragd::daemon::Vertragd::build(Arc::new(cfg), ctx)
        .await
        .expect("build");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let directory = tempfile::tempdir().unwrap();
    let report = directory.path().join("reference.json");
    // Replay can be queued just after the seed notification has drained.
    // Allow the production worker its 30-second polling interval.
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_mako-conformance"))
        .args([
            "vertragd",
            &base,
            "--token",
            OPERATOR,
            "--refused-token",
            REFUSED,
            "--tenant",
            TENANT,
            "--inbound-secret",
            INBOUND,
            "--listen",
            "127.0.0.1:0",
            "--wait",
            "45",
            "--acceptance",
            "--target-build",
            "postgres-reference",
            "--report",
        ])
        .arg(&report)
        .output()
        .await
        .expect("run acceptance executable");
    let summary = String::from_utf8(output.stdout).unwrap();
    let evidence: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&report).expect("acceptance must produce its JSON report"),
    )
    .unwrap();
    let blockers: Vec<_> = evidence["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["state"] == "unknown" || c["state"] == "broken")
        .collect();
    assert_eq!(output.status.code(), Some(0), "{summary}\n{blockers:?}");
    assert!(summary.starts_with("PASSED  vertragd"), "{summary}");
    assert_eq!(evidence["verdict"], "passed");
    let counts = &evidence["counts"];
    assert!(counts["required"].as_u64().unwrap() > 0);
    assert_eq!(counts["held"], counts["required"]);
    assert_eq!(counts["broken"], 0);
    assert_eq!(counts["unknown"], 0);
    println!("{summary}");
}
