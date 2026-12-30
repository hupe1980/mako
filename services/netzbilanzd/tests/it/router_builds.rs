//! The router builds the way `mako_service::run` mounts it.
//!
//! `build` runs with a minimal configuration and a lazy pool, and the runner's
//! infra routes are merged in exactly as at boot — so a route axum refuses, a
//! merge collision with the runner's `/metrics` or `/health/*`, or a `build`
//! that panics fails `cargo test` instead of the container start.

/// A peer that answers every request `200` — the subscription `build`
/// registers, if it registers one.
pub(crate) async fn peer() -> String {
    let app = axum::Router::new().fallback(|| async { axum::http::StatusCode::OK });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn the_router_builds_as_the_runner_mounts_it() {
    let peer = peer().await;
    let cfg = serde_json::from_value(serde_json::json!({
        "database": {"url": "postgres://startup-test/netzbilanzd"},
        "tenant": "9900357000004",
        "marktd_url": peer, "marktd_api_key": "test",
        "makod_url": peer, "makod_api_key": "test",
        "inbound_secret": "s3cret",
        "allow_insecure_no_auth": true,
        "zahlungsziel_werktage": 10,
    }))
    .expect("the configuration parses");
    let _app = mako_service::build_for_test::<netzbilanzd::Netzbilanzd>(cfg)
        .await
        .expect("the router builds");
}

pub(crate) fn mabis_config(peer: &str) -> netzbilanzd::config::NetzbilanzConfig {
    serde_json::from_value(serde_json::json!({
        "database": {"url": "postgres://startup-test/netzbilanzd"},
        "tenant": "9900357000004",
        "marktd_url": peer, "marktd_api_key": "test",
        "makod_url": peer, "makod_api_key": "test",
        "edmd_url": peer, "edmd_api_key": "test",
        "inbound_secret": "s3cret",
        "allow_insecure_no_auth": true,
        "zahlungsziel_werktage": 10,
        "mabis": {
            "sender_mp_id": "9900357000004",
            "receiver_mp_id": "9900077000006",
        },
    }))
    .expect("the configuration parses")
}

/// With `[mabis]`, the router builds with the MaBiS routes mounted.
#[tokio::test]
async fn the_router_builds_with_the_mabis_module() {
    let peer = peer().await;
    let _app = mako_service::build_for_test::<netzbilanzd::Netzbilanzd>(mabis_config(&peer))
        .await
        .expect("the router builds");
}

/// A `[mabis]` finding stops `build`, the one start-up path there is: a check
/// nothing calls lets a deployment start that files after the Erstaufschlag.
#[tokio::test]
async fn a_schedule_after_the_erstaufschlag_refuses_at_startup() {
    let mut cfg = mabis_config(&peer().await);
    cfg.mabis
        .as_mut()
        .expect("[mabis]")
        .schedule
        .erstaufschlag_werktag = 13;
    let Err(err) = mako_service::build_for_test::<netzbilanzd::Netzbilanzd>(cfg).await else {
        panic!("a schedule on the 13. Werktag must not start");
    };
    assert!(
        format!("{err:#}").contains("erstaufschlag_werktag"),
        "{err:#}"
    );
}
