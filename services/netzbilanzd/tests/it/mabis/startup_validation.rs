//! The `[mabis]` checks run at start-up, where they can still refuse.
//!
//! # Why this is a test
//!
//! A configuration check that is never reached is worse than none, because the
//! doc comment claims a guarantee. Each check below refuses a deployment that
//! could otherwise start cleanly and fail at 05:00 on the
//! Erstaufschlag-Werktag, or never file at all.
//! `a_schedule_after_the_erstaufschlag_refuses_at_startup` in
//! `tests/it/router_builds.rs` pins that `build` calls them.

use netzbilanzd::config::NetzbilanzConfig;

/// A configuration with a `[mabis]` section, its keys overridden by `mabis`.
fn config_with(mabis: serde_json::Value) -> NetzbilanzConfig {
    let mut section = serde_json::json!({
        "sender_mp_id": "9900357000004",
        "receiver_mp_id": "9900077000006",
    });
    let (Some(base), Some(extra)) = (section.as_object_mut(), mabis.as_object()) else {
        panic!("both must be JSON objects");
    };
    for (k, v) in extra {
        base.insert(k.clone(), v.clone());
    }
    serde_json::from_value(serde_json::json!({
        "database": { "url": "postgres://localhost/netzbilanzd" },
        "tenant": "9900357000004",
        "marktd_url": "http://marktd:8180", "marktd_api_key": "k",
        "makod_url": "http://makod:8080", "makod_api_key": "k",
        "edmd_url": "http://edmd:8380", "edmd_api_key": "k",
        "mabis": section,
    }))
    .expect("config parses")
}

/// The default deployment validates.
#[test]
fn the_documented_configuration_is_accepted() {
    config_with(serde_json::json!({}))
        .check_mabis()
        .expect("the default is valid");
}

/// Without `[mabis]` there is nothing to check: a Netzbetreiber that files no
/// Summenzeitreihe starts without one.
#[test]
fn a_deployment_without_mabis_is_accepted() {
    let mut cfg = config_with(serde_json::json!({}));
    cfg.mabis = None;
    cfg.edmd_url = None;
    cfg.check_mabis().expect("no [mabis], no MaBiS check");
}

/// The scheduled day defaults to the last Werktag of the BK-SZR Erstaufschlag
/// (BK6-24-174 Anlage 3 Kap. 3.10 Tabelle 2) and stays inside it. A day after
/// it files Prüfdaten every month, which settle only once a BKV has answered;
/// day 0 never comes.
#[test]
fn the_schedule_stays_inside_the_erstaufschlag() {
    let default = config_with(serde_json::json!({}));
    assert_eq!(
        default
            .mabis
            .expect("[mabis]")
            .schedule
            .erstaufschlag_werktag,
        12
    );
    let mit = |schedule| config_with(serde_json::json!({ "schedule": schedule })).check_mabis();
    for wt in [1, 11, 12] {
        mit(serde_json::json!({ "erstaufschlag_werktag": wt })).expect("inside the window");
    }
    for wt in [0, 13] {
        let msg = mit(serde_json::json!({ "erstaufschlag_werktag": wt }))
            .expect_err("outside the window")
            .to_string();
        assert!(msg.contains("erstaufschlag_werktag"), "{msg}");
    }
    assert!(mit(serde_json::json!({ "run_hour_utc": 24 })).is_err());
}

/// The section names neither a Bilanzierungsgebiet nor a target: the series
/// follow from marktd's Bilanzierungen and go to the BIKO. An accepted and
/// ignored key reads as a setting in force.
#[test]
fn keys_the_filing_does_not_read_are_refused() {
    for key in ["bilanzierungsgebiet_id", "submission_target"] {
        let mut section = serde_json::json!({
            "sender_mp_id": "9900357000004", "receiver_mp_id": "9900077000006",
        });
        section[key] = "x".into();
        assert!(
            serde_json::from_value::<netzbilanzd::mabis::config::MabisConfig>(section).is_err(),
            "{key}"
        );
    }
}

/// Every Lastgang a Summenzeitreihe sums is read from `edmd`, so `[mabis]`
/// without `edmd_url` cannot build a filing and refuses to start.
#[test]
fn mabis_without_edmd_refuses_at_startup() {
    let mut cfg = config_with(serde_json::json!({}));
    cfg.edmd_url = None;
    let msg = cfg
        .check_mabis()
        .expect_err("no edmd, no aggregate")
        .to_string();
    assert!(msg.contains("edmd_url"), "{msg}");
}

/// A misspelt key in `[mabis]` is refused, not ignored: an ignored
/// `erstaufschlag_werktag` files on a Werktag nobody chose.
#[test]
fn an_unknown_mabis_key_is_refused() {
    let err = serde_json::from_value::<NetzbilanzConfig>(serde_json::json!({
        "database": { "url": "postgres://localhost/netzbilanzd" },
        "marktd_url": "http://marktd:8180", "marktd_api_key": "k",
        "makod_url": "http://makod:8080", "makod_api_key": "k",
        "mabis": {
            "sender_mp_id": "9900357000004",
            "receiver_mp_id": "9900077000006",
            "schedule": { "erstaufschlag_werktag": 10, "run_hour": 5 },
        },
    }))
    .expect_err("run_hour is not a key; run_hour_utc is");
    assert!(err.to_string().contains("run_hour"), "{err}");
}
