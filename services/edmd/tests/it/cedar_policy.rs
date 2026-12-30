//! Role gating in `policies/edmd.cedar`.
//!
//! The tenant check alone is not enough: an LF-role service account of the
//! same tenant (a portal integration, a billing reader) must never be able to
//! write measurement data, dispatch field work, or erase a MaLo. These tests
//! evaluate the shipped policy file — the same bytes `main.rs` loads — so a
//! policy edit that widens a write action fails CI.

use mako_service::cedar::{CedarEnforcer, CedarPrincipal};

const TENANT: &str = "9900001000001";

fn enforcer() -> CedarEnforcer {
    CedarEnforcer::from_policy_str(include_str!("../../policies/edmd.cedar"))
        .expect("shipped policy parses")
}

fn principal(roles: &[&str]) -> CedarPrincipal {
    CedarPrincipal {
        sub: "svc-test".to_owned(),
        tenant: TENANT.to_owned(),
        roles: roles.iter().map(|r| (*r).to_owned()).collect(),
    }
}

#[test]
fn same_tenant_reads_are_role_agnostic() {
    let e = enforcer();
    let lf = principal(&["LF"]);
    for action in [
        "read-timeseries",
        "read-imbalance",
        "read-billing-period",
        "read-archive-olap",
        "read-archive-status",
        "read-reading-order",
        "use-mcp",
        "read-policy",
        "read-config",
    ] {
        assert!(e.check(&lf, action, TENANT).is_ok(), "LF may {action}");
    }
}

#[test]
fn cross_tenant_is_always_denied() {
    let e = enforcer();
    let msb = principal(&["MSB"]);
    for action in ["read-timeseries", "write-meter-reads", "write-timeseries"] {
        assert!(
            e.check(&msb, action, "9900002000002").is_err(),
            "{action} across tenants must be denied"
        );
    }
}

/// Whoever bills states the weights a reading is divided by; the MSB does not
/// decide which price a customer's energy falls under.
#[test]
fn the_billing_roles_write_the_tagesgewichte() {
    let e = enforcer();
    for (rolle, darf) in [("LF", true), ("NB", true), ("ADMIN", true), ("MSB", false)] {
        let ok = e
            .check(&principal(&[rolle]), "write-tagesgewichte", TENANT)
            .is_ok();
        assert_eq!(ok, darf, "{rolle}");
    }
}

#[test]
fn lf_cannot_write_measurement_data() {
    let e = enforcer();
    let lf = principal(&["LF"]);
    for action in [
        "write-meter-reads",
        "write-timeseries",
        "write-corrections",
        "write-quality-rescore",
        "write-reading-order",
        "write-gdpr-erasure",
        // The trail names no person, but it answers whether this deployment's
        // § 60 Abs. 6 sweep is running — an operator's question about the
        // deployment, not a customer's about their own data.
        "read-gdpr-erasures",
    ] {
        assert!(
            e.check(&lf, action, TENANT).is_err(),
            "an LF-role token must not be able to {action}"
        );
    }
}

#[test]
fn msb_writes_readings_nb_dispatches_orders() {
    let e = enforcer();
    let msb = principal(&["MSB"]);
    assert!(e.check(&msb, "write-meter-reads", TENANT).is_ok());
    assert!(e.check(&msb, "write-timeseries", TENANT).is_ok());
    assert!(e.check(&msb, "write-reading-order", TENANT).is_ok());

    let nb = principal(&["NB"]);
    assert!(e.check(&nb, "write-reading-order", TENANT).is_ok());
    assert!(e.check(&nb, "write-timeseries", TENANT).is_ok());
    assert!(
        e.check(&nb, "write-meter-reads", TENANT).is_err(),
        "direct push is the MSB's channel — an NB token does not deliver readings"
    );
}

/// The operator role reaches every write.
///
/// Spelled as the platform mints it. `mako_roles` carries `ADMIN` — the role
/// `OidcVerifier::disabled_claims` issues for operator-level capabilities — and
/// Cedar's `contains` is an exact match, so a policy written against any other
/// spelling is a disjunct that is false for every caller. A test may not settle
/// that by constructing the principal it wants: the assertion below pins the
/// lowercase form as *unprivileged*, so the two spellings cannot both pass and
/// the policy has to name the issued one.
#[test]
fn admin_role_covers_all_writes() {
    let e = enforcer();
    let admin = principal(&["ADMIN"]);
    let misspelled = principal(&["admin"]);
    for action in [
        "write-meter-reads",
        "write-timeseries",
        "write-corrections",
        "write-quality-rescore",
        "write-reading-order",
        "write-gdpr-erasure",
        "read-gdpr-erasures",
    ] {
        assert!(
            e.check(&admin, action, TENANT).is_ok(),
            "ADMIN may {action}"
        );
        assert!(
            e.check(&misspelled, action, TENANT).is_err(),
            "a role the platform does not mint must not reach {action} — \
             `contains` is an exact match, so this spelling grants nobody anything"
        );
    }
}

/// The Kapitel-4.6.2 SMGW push is written by the **ESA's** SM-PKI gateway — the
/// address the Werteanfrage's `FTX+Z17` points at — so it carries the `ESA`
/// role. Gated on `write-meter-reads` it would be denied in the only deployment
/// it exists for, since that policy demands `MSB`.
#[test]
fn an_esa_may_file_typ2_values_from_its_smgw_gateway() {
    let e = enforcer();
    assert!(
        e.check(&principal(&["ESA"]), "write-esa-typ2", TENANT)
            .is_ok()
    );
    // The integrated deployment that holds both roles runs the handshake
    // against itself.
    assert!(
        e.check(&principal(&["MSB"]), "write-esa-typ2", TENANT)
            .is_ok()
    );
    assert!(
        e.check(&principal(&["ESA"]), "write-esa-typ2", "9900002000002")
            .is_err(),
        "cross-tenant is denied like everything else"
    );
}

/// …and the separation runs the other way too. A Typ-2 value is
/// non-authoritative by regulation (Codeliste 1.4 Kap. 4.6 · WiM Strom Teil 2
/// Kap. 4) and may never reach `meter_reads`, so the gateway that files one must
/// not be able to write the authoritative store — nor correct it, nor erase.
#[test]
fn the_typ2_gateway_cannot_reach_the_authoritative_store() {
    let e = enforcer();
    let esa = principal(&["ESA"]);
    for action in [
        "write-meter-reads",
        "write-timeseries",
        "write-corrections",
        "write-quality-rescore",
        "write-reading-order",
        "write-gdpr-erasure",
    ] {
        assert!(
            e.check(&esa, action, TENANT).is_err(),
            "an ESA gateway must not be able to {action}"
        );
    }
}

/// An LF-role account of the right tenant gets no ESA write either — the
/// consent-derived role is not a general write grant.
#[test]
fn lf_cannot_file_typ2_values() {
    let e = enforcer();
    assert!(
        e.check(&principal(&["LF"]), "write-esa-typ2", TENANT)
            .is_err()
    );
}

/// A webhook endpoint receives every event edmd emits, so registering one and
/// reading the outbox feed are the operator's: no market role reaches them,
/// and no tenant reaches another's.
#[test]
fn only_an_admin_manages_webhooks_and_reads_the_event_feed() {
    let e = enforcer();
    for action in ["manage-subscription", "read-events"] {
        assert!(
            e.check(&principal(&["ADMIN"]), action, TENANT).is_ok(),
            "ADMIN may {action}"
        );
        for role in ["LF", "NB", "MSB", "ESA"] {
            assert!(
                e.check(&principal(&[role]), action, TENANT).is_err(),
                "{role} must not {action}"
            );
        }
        assert!(
            e.check(&principal(&["ADMIN"]), action, "9900002000002")
                .is_err(),
            "{action} across tenants must be denied"
        );
    }
}
