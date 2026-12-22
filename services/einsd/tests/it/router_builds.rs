//! The router builds the way `mako_service::run` mounts it.
//!
//! `build` runs with a lazy pool and the runner's infra routes are merged in
//! exactly as at boot — so a route axum refuses, a merge collision with the
//! runner's `/metrics` or `/health/*`, or a `build` that refuses its own config
//! fails `cargo test` instead of the container start.

/// `deploy/demo/einsd.toml` — what `just dev` and `just demo` start — builds a router.
#[tokio::test]
async fn the_demo_config_builds_a_router() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/demo/einsd.toml");
    let cfg = mako_service::load_config_file::<einsd::config::EinsdConfig>("einsd", &path)
        .expect("the demo configuration loads");
    let _app = mako_service::build_for_test::<einsd::Einsd>(cfg)
        .await
        .expect("the router builds");
}

#[tokio::test]
async fn the_router_builds_as_the_runner_mounts_it() {
    let cfg = serde_json::from_value(serde_json::json!({
        "database": {"url": "postgres://startup-test/einsd"},
        "tenant": "9900357000004",
        "allow_insecure_no_auth": true,
    }))
    .expect("the configuration parses");
    let _app = mako_service::build_for_test::<einsd::Einsd>(cfg)
        .await
        .expect("the router builds");
}

/// With no `[policy]`, the § 52 set-off reading is reported as the
/// tightening default — in the startup report, on `/metrics` and at
/// `GET /api/v1/policy` — with its source.
#[tokio::test]
async fn an_unset_policy_is_reported_as_its_default_with_its_source() {
    use tower::ServiceExt as _;

    let cfg: einsd::config::EinsdConfig = serde_json::from_value(serde_json::json!({
        "database": {"url": "postgres://startup-test/einsd"},
        "tenant": "9900357000004",
        "allow_insecure_no_auth": true,
    }))
    .expect("the configuration parses");
    let lines = cfg.policy_report().lines("einsd");
    assert!(
        lines.iter().any(|l| {
            l.starts_with(
                "einsd.sect52_aufrechnung=gesondert origin=default class=policy quelle=\"",
            ) && l.contains("§ 52 Abs. 6 Satz 1 EEG 2023")
        }),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("einsd.allow_insecure_no_auth=true") && l.ends_with("insecure")),
        "{lines:?}"
    );
    let app = mako_service::build_for_test::<einsd::Einsd>(cfg)
        .await
        .expect("the router builds");
    let get = |path: &'static str| {
        app.clone().oneshot(
            axum::http::Request::get(path)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
    };
    assert_ne!(get("/metrics").await.unwrap().status(), 200);
    let metrics =
        axum::response::IntoResponse::into_response(mako_service::metrics::metrics_handler().await);
    let text = String::from_utf8(
        axum::body::to_bytes(metrics.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        text.lines().any(|l| l.starts_with("mako_policy_info{")
            && l.contains(r#"key="sect52_aufrechnung""#)
            && l.contains(r#"value="gesondert""#)
            && l.contains(r#"origin="default""#)
            && l.contains(r#"service="einsd""#)
            && l.ends_with(" 1")),
        "{text}"
    );
    let policy = get("/api/v1/policy").await.unwrap();
    assert_eq!(policy.status(), axum::http::StatusCode::OK);
    let body = axum::body::to_bytes(policy.into_body(), 1 << 16)
        .await
        .unwrap();
    let report: mako_service::policy::PolicyReport = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        report.get("sect52_aufrechnung").map(|e| e.value.as_str()),
        Some("gesondert")
    );
}

/// A config with two defects reports both, each at its path, not the first.
#[test]
fn two_defects_are_both_reported() {
    use mako_service::Daemon as _;
    let cfg: einsd::config::EinsdConfig = serde_json::from_value(serde_json::json!({
        "database": {"url": "postgres://startup-test/einsd"},
        "tenant": "9900357000004",
        "erp_webhook_url": "http://erp.example/hook",
    }))
    .expect("the configuration parses");
    let pfade: Vec<String> = einsd::Einsd::validate(&cfg)
        .into_iter()
        .map(|b| b.pfad)
        .collect();
    assert_eq!(pfade, ["oidc", "erp_hmac_secret"]);
}

/// An approval that ends before it starts, or carries a key nothing reads, is
/// refused at load — read as covering nothing, it would hold a payment the
/// operator believes is released.
#[test]
fn an_unreadable_approval_is_refused_at_load() {
    let parse = |extra: serde_json::Value| {
        let mut g = serde_json::json!({
            "eingang": "2027-02-10",
            "gilt_ab": "2027-01-01",
            "bundesanzeiger": "BAnz AT (Fixture)",
        });
        g.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value::<einsd::config::EinsdConfig>(serde_json::json!({
            "database": {"url": "postgres://startup-test/einsd"},
            "tenant": "9900357000004",
            "allow_insecure_no_auth": true,
            "beihilfevorbehalt": {"genehmigungen": [g]},
        }))
        .map_err(|e| e.to_string())
    };
    let cfg = parse(serde_json::json!({})).expect("an open-ended approval parses");
    assert_eq!(cfg.beihilfevorbehalt.genehmigungen[0].gilt_bis, None);
    let err = parse(serde_json::json!({"gilt_bis": "2026-12-31"})).unwrap_err();
    assert!(err.contains("gilt_bis"), "{err}");
    let err = parse(serde_json::json!({"umfang": "alles"})).unwrap_err();
    assert!(err.contains("umfang"), "{err}");
}

/// A database failure answers the problem shape with an `error_id`, never the
/// driver's text — the pool here points at a port nothing listens on.
#[tokio::test]
async fn a_database_failure_answers_an_error_id_and_no_driver_text() {
    use tower::ServiceExt as _;

    let cfg: einsd::config::EinsdConfig = serde_json::from_value(serde_json::json!({
        "database": {"url": "postgres://startup-test/einsd"},
        "tenant": "9900357000004",
        "allow_insecure_no_auth": true,
    }))
    .expect("the configuration parses");
    let app = mako_service::build_for_test::<einsd::Einsd>(cfg)
        .await
        .expect("the router builds");
    let res = app
        .oneshot(
            axum::http::Request::get("/api/v1/anlagen")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    let body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(res.into_body(), 1 << 16)
            .await
            .unwrap(),
    )
    .expect("the body is the JSON problem shape");
    assert!(body["error_id"].is_string(), "{body}");
    assert_eq!(body["detail"], "internal server error", "{body}");
}
