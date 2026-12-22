//! The router builds the way `mako_service::run` mounts it.
//!
//! `build` runs with the demo configuration and a lazy pool, and the runner's
//! infra routes are merged in exactly as at boot — so a route axum refuses, a
//! merge collision with the runner's `/metrics` or `/health/*`, or a `build`
//! that panics fails `cargo test` instead of the container start.

use billingd::daemon::Billingd;

fn load(path: &str) -> billingd::config::BillingdConfig {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    mako_service::load_config_file::<billingd::config::BillingdConfig>("billingd", &path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[tokio::test]
async fn the_router_builds_from_the_demo_config() {
    let _app = mako_service::build_for_test::<Billingd>(load("../../deploy/demo/billingd.toml"))
        .await
        .expect("the router builds");
}

/// A database failure inside a handler answers the problem shape with an
/// `error_id` the log line carries, and nothing of the driver's text.
///
/// The lazy pool points at a closed port, so the webhook's idempotency lookup
/// is the fault: without the ledger answer the dispatch must not be settled,
/// and the sender has to see a 500 it retries.
#[tokio::test]
async fn a_database_failure_answers_with_an_error_id_and_no_driver_text() {
    const KEY: &str = "dispatch-test-key";
    let mut cfg = load("../../deploy/demo/billingd.toml");
    cfg.inbound_webhook_secret = Some(KEY.into());
    let app = mako_service::build_for_test::<Billingd>(cfg)
        .await
        .expect("the router builds");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });

    let url = format!("http://{addr}/api/v1/webhooks/vpp-dispatch");
    let client = reqwest::Client::new();
    let mut event = mako_service::CloudEvent::new(
        mako_service::cloudevent::engine_source("stadtwerke-musterstadt"),
        mako_events::vpp::DISPATCH_CONFIRMED,
        "dispatch",
        serde_json::json!({"tx_id":"tx-1"}),
    );
    assert_eq!(
        client
            .post(&url)
            .json(&event)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let signed = |value: &serde_json::Value| {
        let bytes = serde_json::to_vec(value).unwrap();
        let mut req = client
            .post(&url)
            .header("content-type", "application/cloudevents+json");
        for (name, value) in mako_service::webhook::configured_headers(
            KEY,
            value["id"].as_str().unwrap(),
            time::OffsetDateTime::now_utc().unix_timestamp(),
            &bytes,
        )
        .unwrap()
        {
            req = req.header(name, value);
        }
        req.body(bytes)
    };
    for key in [
        "type",
        "dataclassification",
        "dataregulation",
        "datacategory",
    ] {
        let mut bad = serde_json::to_value(&event).unwrap();
        bad.as_object_mut().unwrap().remove(key);
        let response = signed(&bad).send().await.unwrap();
        assert_eq!(response.status(), 422, "{key}");
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["code"],
            "event_handling_invalid"
        );
    }
    event.dataclassification = Some("restricted".into());
    let resp = signed(&serde_json::to_value(&event).unwrap())
        .send()
        .await
        .expect("the request is answered");
    assert_eq!(resp.status(), 500);
    let body: serde_json::Value = resp.json().await.expect("a JSON problem body");
    let error_id = body["error_id"].as_str().expect("an error_id");
    assert!(uuid::Uuid::parse_str(error_id).is_ok(), "{body}");
    let text = body.to_string();
    for leak in ["pool", "timed out", "connect", "127.0.0.1"] {
        assert!(!text.contains(leak), "the body leaks {leak:?}: {text}");
    }
}

/// The token route admits portald's service principal alone. An LF
/// operator holds `read-billing` and is still refused `403`, and so is any
/// opaque key the demo does not name (the synthetic dev principal); portald's
/// configured demo key reaches the lookup, which answers a malformed token
/// `404`.
#[tokio::test]
async fn only_portald_reads_an_invoice_by_its_verify_token() {
    use mako_service::oidc::demo;

    let app = mako_service::build_for_test::<Billingd>(load("../../deploy/demo/billingd.toml"))
        .await
        .expect("the router builds");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });

    let post = |bearer: String| {
        reqwest::Client::new()
            .post(format!("http://{addr}/api/v1/billing/nachrechnen"))
            .bearer_auth(bearer)
            .json(&serde_json::json!({ "token": "not-a-token" }))
            .send()
    };
    let lf = demo::mint(demo::persona("lf").expect("lf persona"));
    let resp = post(lf).await.expect("answered");
    assert_eq!(resp.status(), 403, "an LF operator is not portald");

    let resp = post("some-other-opaque-key".to_owned())
        .await
        .expect("answered");
    assert_eq!(resp.status(), 403, "the dev principal is not portald");

    let resp = post("dev-portald-key".to_owned()).await.expect("answered");
    assert_eq!(resp.status(), 404, "portald reaches the token lookup");

    // Revoking is a write: a caller who may read invoices may not revoke one.
    let nb = demo::mint(demo::persona("nb").expect("nb persona"));
    let resp = reqwest::Client::new()
        .post(format!(
            "http://{addr}/api/v1/billing/{}/verify-token/revoke",
            uuid::Uuid::new_v4()
        ))
        .bearer_auth(nb)
        .send()
        .await
        .expect("answered");
    assert_eq!(resp.status(), 403, "revoke needs correct-billing");
}

/// An MCP tool's database failure answers an `error_id` and nothing of the
/// driver's text, as the REST routes do.
#[tokio::test]
async fn an_mcp_database_failure_answers_with_an_error_id_and_no_driver_text() {
    let app = mako_service::build_for_test::<Billingd>(load("../../deploy/demo/billingd.toml"))
        .await
        .expect("the router builds");
    let endpoint = mako_service::mcp::conformance::Endpoint::serve(app, "/mcp").await;
    let bearer = format!(
        "Bearer {}",
        mako_service::oidc::demo::mint(mako_service::oidc::demo::persona("lf").unwrap())
    );
    for (tool, arguments) in [
        ("list_unbilled_periods", serde_json::json!({})),
        ("summarize_billing_deadlines", serde_json::json!({})),
        ("list_review_queue", serde_json::json!({})),
        (
            "get_billing_summary",
            serde_json::json!({ "malo_id": "51238696012" }),
        ),
        (
            "list_billing_records",
            serde_json::json!({ "malo_id": "51238696012" }),
        ),
    ] {
        let answer = endpoint
            .post(
                &[
                    ("MCP-Protocol-Version", "2025-11-25"),
                    ("Authorization", &bearer),
                ],
                &serde_json::json!({
                    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": { "name": tool, "arguments": arguments },
                }),
            )
            .await;
        let text = answer.message.to_string();
        let id = answer.message["error"]["message"]
            .as_str()
            .and_then(|message| message.strip_prefix("internal error "))
            .unwrap_or_else(|| panic!("{tool}: expected opaque internal failure, received {text}"));
        assert!(uuid::Uuid::parse_str(id).is_ok(), "{tool}: {id}");
        for leak in ["pool", "timed out", "connect", "127.0.0.1"] {
            assert!(!text.contains(leak), "{tool} leaks {leak:?}: {text}");
        }
    }
}
