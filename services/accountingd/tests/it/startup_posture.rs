//! Guard: accountingd refuses to start in a posture that admits every caller.
//!
//! Two doors lead into this daemon and neither is visible in the type system.
//! Without `[oidc]` the verifier starts disabled and every request arrives with
//! synthetic `dev-admin` claims carrying every Marktrolle, after which every
//! Cedar check passes. Without the inbound webhook secret,
//! `webhook::verify_request` is handed `None` and verifies nothing, so
//! `POST /webhook` accepts any body at all.
//!
//! Both are configuration absences, so only a startup check can see them.

use accountingd::config::AccountingdConfig;

fn config(extra: serde_json::Value) -> AccountingdConfig {
    let mut cfg = serde_json::json!({
        "database": {"url": "postgres://localhost/accountingd"},
        "tenant": "stadtwerke-musterstadt",
        "lf_mp_id": "9900357000028",
        "creditor_name": "Stadtwerke Musterstadt GmbH",
        "eeg": {"nb_mp_id": "9900357000004", "debtor_name": "Stadtwerke Musterstadt Netz GmbH"},
    });
    let (Some(base), Some(extra)) = (cfg.as_object_mut(), extra.as_object()) else {
        panic!("both must be JSON objects");
    };
    // One level deep, so a test's `eeg` adds to the base's rather than
    // replacing it; a `null` removes the key.
    for (k, v) in extra {
        match (base.get_mut(k), v) {
            (Some(serde_json::Value::Object(b)), serde_json::Value::Object(e)) => {
                for (ek, ev) in e {
                    if ev.is_null() {
                        b.remove(ek);
                    } else {
                        b.insert(ek.clone(), ev.clone());
                    }
                }
            }
            _ => {
                base.insert(k.clone(), v.clone());
            }
        }
    }
    serde_json::from_value(cfg).expect("the test configuration parses")
}

fn oidc() -> serde_json::Value {
    serde_json::json!({
        "issuer": "https://login.example.test/v2.0",
        "audience": "api://mako-accountingd",
    })
}

#[test]
fn startup_refuses_without_oidc() {
    let err = config(serde_json::json!({ "inbound_webhook_secret": "s3cret" }))
        .check_auth_posture()
        .expect_err("a deployment with no [oidc] must not start");
    let msg = err.to_string();
    for named in [
        "[oidc]",
        "SEPA",
        "IBAN",
        "Kontokorrent",
        "pain.001",
        "Art. 17 DSGVO",
    ] {
        assert!(
            msg.contains(named),
            "the refusal must name what would otherwise be unauthenticated — {named:?} is \
             missing from: {msg}"
        );
    }
}

#[test]
fn startup_refuses_an_unsigned_inbound_webhook() {
    let err = config(serde_json::json!({ "oidc": oidc() }))
        .check_auth_posture()
        .expect_err("an unsigned inbound webhook must not start");
    let msg = err.to_string();
    for named in ["inbound_webhook_secret", "ledger entry"] {
        assert!(
            msg.contains(named),
            "the refusal must name the unsigned door — {named:?} is missing from: {msg}"
        );
    }
}

#[test]
fn the_ledger_verifier_and_outbound_signer_use_different_keys() {
    for outgoing in [
        serde_json::Value::Null,
        "inbound".into(),
        "whsec_aW5ib3VuZA==".into(),
        "whsec_!".into(),
    ] {
        let cfg = config(serde_json::json!({
            "allow_insecure_no_auth":true,
            "inbound_webhook_secret":"inbound",
            "erp_webhook_url":"https://erp.example/events",
            "erp_hmac_secret":outgoing,
        }));
        assert!(cfg.check_auth_posture().is_err());
    }
    config(serde_json::json!({
        "oidc":oidc(), "inbound_webhook_secret":"inbound",
        "erp_webhook_url":"https://erp.example/events", "erp_hmac_secret":"outbound",
    }))
    .check_auth_posture()
    .unwrap();
}

#[test]
fn a_fully_configured_deployment_starts() {
    config(serde_json::json!({ "oidc": oidc(), "inbound_webhook_secret": "s3cret" }))
        .check_auth_posture()
        .expect("[oidc] plus a signed inbound webhook is a startable posture");
}

#[test]
fn an_insecure_deployment_starts_only_when_it_is_asked_for_by_name() {
    config(serde_json::json!({ "allow_insecure_no_auth": true }))
        .check_auth_posture()
        .expect("allow_insecure_no_auth is the dev escape hatch");
}

/// `[eeg] automatic payout mode` pays each Vergütung receipt as it arrives; with no
/// account to pay from, every one of those payouts would fail. The config is
/// refused before the first receipt, not discovered on it.
#[test]
fn auto_payout_without_a_debtor_iban_is_refused() {
    use mako_service::Daemon as _;
    use mako_service::findings::als_ergebnis;
    // The posture is open on purpose here: the auth findings are pinned above.
    let with = |eeg: serde_json::Value| {
        config(serde_json::json!({ "allow_insecure_no_auth": true, "eeg": eeg }))
    };
    let refused = with(serde_json::json!({ "payout_mode": "automatic" }));
    let err = als_ergebnis(accountingd::Accountingd::validate(&refused))
        .expect_err("auto_payout without debtor_iban must not start");
    assert!(err.to_string().contains("debtor_iban"), "{err}");

    let invalid = with(serde_json::json!({ "debtor_iban": "DE00000000000000000000" }));
    als_ergebnis(accountingd::Accountingd::validate(&invalid))
        .expect_err("an invalid debtor IBAN is refused");

    let ok = with(serde_json::json!({
        "payout_mode": "automatic", "debtor_iban": "DE89370400440532013000"
    }));
    als_ergebnis(accountingd::Accountingd::validate(&ok)).expect("a payable configuration starts");
    als_ergebnis(accountingd::Accountingd::validate(&with(
        serde_json::json!({}),
    )))
    .expect("no auto_payout needs no debtor IBAN");
}

#[test]
fn missing_credentials_and_debtor_iban_are_reported_together() {
    use mako_service::Daemon as _;
    let cfg = config(serde_json::json!({ "eeg": { "payout_mode": "automatic" } }));
    let pfade: Vec<String> = accountingd::Accountingd::validate(&cfg)
        .into_iter()
        .map(|b| b.pfad)
        .collect();
    assert_eq!(pfade, ["oidc", "inbound_webhook_secret", "eeg.debtor_iban"]);
}

/// Automatic dunning states a Zahlungsfrist and charges a Mahngebühr on every
/// Mahnung, and both are the operator's: each Stufe's is required, and a
/// missing one (or a zero Frist, or a negative fee) refuses the start at its
/// own path.
#[test]
fn auto_dunning_without_its_zahlungsfristen_or_fees_is_refused() {
    use mako_service::Daemon as _;
    let complete = serde_json::json!({
        "allow_insecure_no_auth": true,
        "dunning_auto_enabled": true,
        "dunning_zahlungsfrist_stufe1_tage": 14,
        "dunning_zahlungsfrist_stufe2_tage": 14,
        "dunning_zahlungsfrist_stufe3_tage": 7,
        "dunning_fee_stufe1_ct": 0,
        "dunning_fee_stufe2_ct": 500,
        "dunning_fee_stufe3_ct": 1000,
    });
    let pfade = |change: &dyn Fn(&mut serde_json::Map<String, serde_json::Value>)| -> Vec<String> {
        let mut v = complete.clone();
        change(v.as_object_mut().expect("an object"));
        accountingd::Accountingd::validate(&config(v))
            .into_iter()
            .map(|b| b.pfad)
            .collect()
    };
    assert!(pfade(&|_| {}).is_empty(), "0 is a valid explicit fee");
    assert_eq!(
        pfade(&|m| {
            m.remove("dunning_zahlungsfrist_stufe1_tage");
            m.insert("dunning_zahlungsfrist_stufe2_tage".into(), 0.into());
            m.remove("dunning_zahlungsfrist_stufe3_tage");
        }),
        [
            "dunning_zahlungsfrist_stufe1_tage",
            "dunning_zahlungsfrist_stufe2_tage",
            "dunning_zahlungsfrist_stufe3_tage",
        ]
    );
    assert_eq!(
        pfade(&|m| {
            m.remove("dunning_fee_stufe2_ct");
            m.insert("dunning_fee_stufe3_ct".into(), (-1).into());
        }),
        ["dunning_fee_stufe2_ct", "dunning_fee_stufe3_ct"],
        "an absent fee is no decision, and a negative one is no fee"
    );
    assert!(
        pfade(&|m| {
            m.retain(|k, _| k == "allow_insecure_no_auth");
        })
        .is_empty(),
        "without automatic dunning nothing is required"
    );
}

/// The ledger's Lieferant is a setting of its own: the tenant is an isolation
/// key, so a value that is no MP-ID refuses the start at `lf_mp_id`.
#[test]
fn an_lf_mp_id_that_is_no_mp_id_is_refused() {
    use mako_service::Daemon as _;
    let pfade = |cfg: serde_json::Value| -> Vec<(String, bool)> {
        accountingd::Accountingd::validate(&config(cfg))
            .into_iter()
            .map(|b| (b.pfad.clone(), b.ist_blockiert()))
            .collect()
    };
    let open = serde_json::json!({ "allow_insecure_no_auth": true });
    assert!(pfade(open.clone()).is_empty());
    let mut tenant_as_lf = open.clone();
    tenant_as_lf["lf_mp_id"] = "stadtwerke-musterstadt".into();
    assert_eq!(pfade(tenant_as_lf), [("lf_mp_id".to_owned(), true)]);
}

/// Every pain.008 and Mahnung names the Lieferant by `creditor_name`; without
/// it each is refused, never filled with the tenant. The EEG pain.001 is the
/// Netzbetreiber's and does not read it, so `[eeg] auto_payout` does not make
/// it blocking.
#[test]
fn a_missing_creditor_name_is_named() {
    use mako_service::Daemon as _;
    let pfade = |cfg: serde_json::Value| -> Vec<(String, bool)> {
        accountingd::Accountingd::validate(&config(cfg))
            .into_iter()
            .map(|b| (b.pfad.clone(), b.ist_blockiert()))
            .collect()
    };
    assert_eq!(
        pfade(serde_json::json!({ "allow_insecure_no_auth": true, "creditor_name": null })),
        [("creditor_name".to_owned(), false)]
    );
    assert_eq!(
        pfade(serde_json::json!({
            "allow_insecure_no_auth": true,
            "creditor_name": "  ",
            "eeg": { "payout_mode": "automatic", "debtor_iban": "DE89370400440532013000" },
        })),
        [("creditor_name".to_owned(), false)]
    );
}

/// § 19 Abs. 1 EEG 2023: the EEG payout is owed „gegen den Netzbetreiber", so
/// its plant accounts are kept under `[eeg] nb_mp_id` and its pain.001 names
/// `[eeg] debtor_name`. Absent, each is named — a warning, and a refused start
/// where `auto_payout` would pay unattended — and a value that is no MP-ID is
/// refused outright. The Lieferant's `lf_mp_id` and `creditor_name` never
/// stand in.
#[test]
fn the_eeg_netzbetreiber_is_a_setting_of_its_own() {
    use mako_service::Daemon as _;
    let pfade = |cfg: serde_json::Value| -> Vec<(String, bool)> {
        accountingd::Accountingd::validate(&config(cfg))
            .into_iter()
            .map(|b| (b.pfad.clone(), b.ist_blockiert()))
            .collect()
    };
    let ohne_nb = serde_json::json!({
        "allow_insecure_no_auth": true,
        "eeg": { "nb_mp_id": null, "debtor_name": null },
    });
    assert_eq!(
        pfade(ohne_nb),
        [
            ("eeg.nb_mp_id".to_owned(), false),
            ("eeg.debtor_name".to_owned(), false)
        ]
    );
    assert_eq!(
        pfade(serde_json::json!({
            "allow_insecure_no_auth": true,
            "eeg": {
                "nb_mp_id": null,
                "debtor_name": "  ",
                "payout_mode": "automatic",
                "debtor_iban": "DE89370400440532013000",
            },
        })),
        [
            ("eeg.nb_mp_id".to_owned(), true),
            ("eeg.debtor_name".to_owned(), true)
        ]
    );
    assert_eq!(
        pfade(serde_json::json!({
            "allow_insecure_no_auth": true,
            "eeg": { "nb_mp_id": "stadtwerke-musterstadt" },
        })),
        [("eeg.nb_mp_id".to_owned(), true)]
    );
}
