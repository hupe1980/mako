//! Behaviour that spans modules: how a MaKo outcome is read off the wire, what
//! a `de.mako.vertrag.*` event looks like on it, and how the statutory rules of
//! [`vertragd::domain`] resolve for whole, realistic contracts.
//!
//! The rules themselves are unit-tested beside their definitions; what is
//! checked here is that the pieces agree — that a Grundversorgungsvertrag for a
//! household and a fixed-term B2B supply contract each get the treatment the
//! statute gives *them*, and not each other's.

use time::macros::date;
use vertragd::{
    domain::{self, Kuendigungsgrund, Verlaengerung, Vertragsart},
    events::{parse_mako_outcome, typed_event},
};

// ── MaKo outcome parsing ──────────────────────────────────────────────────────

fn ce(ce_type: &str, data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0",
        "id": "01J0000000000000000000",
        "type": ce_type,
        "source": "/mako/processd/9900357000004",
        "data": data,
    })
}

#[test]
fn a_confirmation_carries_the_process_and_the_confirmed_malo() {
    let outcome = parse_mako_outcome(&ce(
        mako_events::mako::PROCESS_COMPLETED,
        serde_json::json!({ "process_id": "P-1", "accepted":true, "malo_id": "51238696012" }),
    ))
    .expect("explicit confirmation");
    assert!(outcome.confirmed);
    assert_eq!(outcome.process_id.as_deref(), Some("P-1"));
    assert_eq!(outcome.malo_id.as_deref(), Some("51238696012"));
    assert!(
        outcome.erc_code.is_none(),
        "a confirmation carries no rejection code"
    );
}

#[test]
fn unrelated_completions_cannot_settle_a_contract() {
    for kind in [
        mako_events::vpp::DISPATCH_CONFIRMED,
        "de.mako.messwert.reading.order.completed",
        "de.mako.accounting.eeg.payout.rejected",
    ] {
        assert!(
            parse_mako_outcome(&ce(
                kind,
                serde_json::json!({"process_id":"P", "accepted":true})
            ))
            .is_none()
        );
    }
}

#[test]
fn a_rejection_keeps_the_erc_code_the_customer_is_told() {
    let outcome = parse_mako_outcome(&ce(
        mako_events::mako::APERAK_REJECTED,
        serde_json::json!({
            "process_id": "P-2",
            "erc_code": "A02",
            "reason": "MaLo nicht im Netzgebiet",
        }),
    ))
    .expect("explicit APERAK rejection");
    assert!(!outcome.confirmed);
    assert_eq!(outcome.erc_code.as_deref(), Some("A02"));
    assert_eq!(outcome.reason.as_deref(), Some("MaLo nicht im Netzgebiet"));
}

/// The refusal `mako-gpke` actually emits, in the envelope it actually uses.
///
/// A GPKE Ablehnung (PID 55003/55080) leaves `mako-gpke` as an outbox entry of
/// type `ProcessCompleted`, which `makod` maps to `de.mako.engine.process.completed` —
/// the same CloudEvent type a Bestätigung uses. Only `accepted`/`outcome` in
/// `data` tell them apart. Reading the suffix alone sets the contract
/// `BESTAETIGT`, enqueues the Beginnablesung and the Abrechnungskonto, and bills
/// a Marktlokation the Netzbetreiber refused to assign.
#[test]
fn a_refusal_wearing_the_completed_type_is_not_a_confirmation() {
    let outcome = parse_mako_outcome(&ce(
        "de.mako.engine.process.completed",
        serde_json::json!({
            "pid": 55003,
            "process_id": "P-3",
            "malo_id": "51238696012",
            "accepted": false,
            "outcome": "rejected",
            "reason": "MaLo nicht im Netzgebiet",
        }),
    ))
    .expect("a terminal process event is an outcome");
    assert!(
        !outcome.confirmed,
        "`accepted: false` is the verdict; the `.completed` suffix is not"
    );
    assert_eq!(outcome.reason.as_deref(), Some("MaLo nicht im Netzgebiet"));
}

/// The acceptance half of the same envelope still reads as one.
#[test]
fn an_acceptance_wearing_the_completed_type_is_a_confirmation() {
    let outcome = parse_mako_outcome(&ce(
        "de.mako.engine.process.completed",
        serde_json::json!({
            "pid": 55002,
            "process_id": "P-4",
            "accepted": true,
            "outcome": "accepted",
        }),
    ))
    .expect("a terminal process event is an outcome");
    assert!(outcome.confirmed);
}

/// `outcome` alone decides when `accepted` is absent.
#[test]
fn the_outcome_string_decides_without_an_accepted_flag() {
    let rejected = parse_mako_outcome(&ce(
        "de.mako.engine.process.completed",
        serde_json::json!({ "process_id": "P-5", "outcome": "rejected" }),
    ))
    .expect("an outcome");
    assert!(!rejected.confirmed);
}

#[test]
fn incomplete_or_contradictory_answers_leave_the_decision_open() {
    for data in [
        serde_json::json!({}),
        serde_json::json!({"outcome":"cancelled"}),
        serde_json::json!({"accepted":true,"outcome":"rejected"}),
        serde_json::json!({"accepted":false,"outcome":"accepted"}),
        serde_json::json!({"accepted":"true"}),
        serde_json::json!({"accepted":null, "outcome":"accepted"}),
    ] {
        let mut event = ce(mako_events::mako::PROCESS_COMPLETED, data);
        event["subject"] = "P".into();
        assert!(parse_mako_outcome(&event).is_none(), "{event}");
    }
}

/// An `accepted` key on a type this service does not classify is somebody
/// else's verdict and must not become a contract outcome.
#[test]
fn a_foreign_events_accepted_flag_is_not_an_outcome() {
    assert!(
        parse_mako_outcome(&ce(
            "de.mako.markt.malo.updated",
            serde_json::json!({ "accepted": true }),
        ))
        .is_none(),
        "only a recognised outcome type may carry a verdict"
    );
}

#[test]
fn an_unrelated_event_is_not_an_outcome() {
    assert!(parse_mako_outcome(&ce("de.mako.markt.malo.updated", serde_json::json!({}))).is_none());
    assert!(parse_mako_outcome(&serde_json::json!({ "data": {} })).is_none());
}

// ── Emitted events ────────────────────────────────────────────────────────────

#[test]
fn an_emitted_event_correlates_on_the_contract_it_belongs_to() {
    let vertrag_id = uuid::Uuid::new_v4();
    let event = typed_event(
        vertrag_id,
        "9900357000004",
        &vertragd::events::PreisgarantieHinterlegt {
            vertrag_id,
            preisgarantie_bis: None,
        },
    )
    .expect("typed event");
    let json = serde_json::to_value(&event).expect("serialise");
    assert_eq!(json["type"], mako_events::vertrag::PREISGARANTIE_HINTERLEGT);
    assert_eq!(json["subject"], vertrag_id.to_string());
    assert_eq!(json["tenantid"], "9900357000004");
    assert_eq!(
        json["correlationid"], json["subject"],
        "consumers correlate a contract's whole lifecycle without parsing data"
    );
}

#[test]
fn an_order_event_keeps_the_partners_reference_and_schema() {
    let id = uuid::Uuid::new_v4();
    let reference = "reference-order";
    let event = vertragd::events::checkout_event(
        "conformance-stadtwerk",
        &[serde_json::from_value(serde_json::json!({"id":"supply-1","anmeldung":{}})).unwrap()],
        time::OffsetDateTime::UNIX_EPOCH,
        None,
        vertragd::events::BestellungAbgelehnt {
            bestellung_id: id,
            bestellreferenz: reference.to_owned(),
            grund: "refused".to_owned(),
        },
    )
    .expect("typed order event");
    assert_eq!(event.subject.as_deref(), Some(reference));
    assert_eq!(event.extensions["correlationid"], id.to_string());
    assert_eq!(event.ce_type, mako_events::vertrag::BESTELLUNG_ABGELEHNT);
    assert_eq!(
        event.dataschema,
        Some("urn:open-utility-stack:order:1".into())
    );
}

// ── Whole-contract scenarios ─────────────────────────────────────────────────

/// A household in the Grundversorgung terminates on two weeks, whatever the
/// contract record says about a notice period — § 20 Abs. 1 StromGVV is not
/// dispositive.
#[test]
fn the_grundversorgung_ignores_a_longer_agreed_notice_period() {
    let f = domain::kuendigungsfrist(
        date!(2026 - 03 - 02),
        Vertragsart::Grundversorgung,
        true,
        Kuendigungsgrund::Ordentlich,
        6,
        None,
    );
    assert_eq!(f.fruehestens, date!(2026 - 03 - 16));
    assert_eq!(f.rechtsgrundlage, "§ 20 Abs. 1 StromGVV / GasGVV");
}

/// The same customer under a Sondervertrag is capped at one month by
/// § 309 Nr. 9 lit. c BGB — a longer clause is void, not enforceable.
#[test]
fn a_consumer_sondervertrag_is_capped_at_one_month() {
    let f = domain::kuendigungsfrist(
        date!(2026 - 03 - 02),
        Vertragsart::Sondervertrag,
        true,
        Kuendigungsgrund::Ordentlich,
        6,
        None,
    );
    assert_eq!(f.fruehestens, date!(2026 - 04 - 02));
    assert!(f.rechtsgrundlage.contains("§ 309 Nr. 9 lit. c BGB"));
}

/// A price change gives that customer a way out on the day it lands, free of
/// charge, whichever regime they are in.
#[test]
fn a_price_change_ends_the_contract_on_the_day_it_takes_effect() {
    for (art, norm) in [
        (Vertragsart::Sondervertrag, "§ 41 Abs. 5 Satz 4 EnWG"),
        (Vertragsart::Grundversorgung, "§ 5 Abs. 3 StromGVV / GasGVV"),
    ] {
        let f = domain::kuendigungsfrist(
            date!(2026 - 03 - 02),
            art,
            true,
            Kuendigungsgrund::Preisanpassung,
            6,
            Some(date!(2026 - 04 - 01)),
        );
        assert_eq!(f.fruehestens, date!(2026 - 04 - 01));
        assert_eq!(f.rechtsgrundlage, norm);
    }
}

/// The three price-change notice periods are genuinely different, and the
/// Grundversorgung additionally may only change at a month boundary.
#[test]
fn the_notice_a_price_change_needs_depends_on_the_regime_and_the_customer() {
    let gv = domain::preisanpassungsregime(Vertragsart::Grundversorgung, true);
    let haushalt = domain::preisanpassungsregime(Vertragsart::Sondervertrag, true);
    let gewerbe = domain::preisanpassungsregime(Vertragsart::Sondervertrag, false);
    // Compared as dates, because the three periods are denominated in
    // different units — six weeks, one calendar month, two weeks.
    let ab = time::macros::date!(2026 - 01 - 15);
    assert!(gv.frist.fruehestens_ab(ab) > haushalt.frist.fruehestens_ab(ab));
    assert!(haushalt.frist.fruehestens_ab(ab) > gewerbe.frist.fruehestens_ab(ab));
    assert!(gv.nur_zum_monatsersten);
    assert!(!haushalt.nur_zum_monatsersten);
}

/// A 24-month consumer contract that rolls over into another 24 months is two
/// § 309 Nr. 9 BGB problems, and both are named.
#[test]
fn an_unlawful_consumer_term_reports_every_clause_it_breaks() {
    let verstoesse = domain::pruefe_laufzeit(
        true,
        Vertragsart::Sondervertrag,
        date!(2026 - 01 - 01),
        Some(date!(2029 - 01 - 01)),
        3,
        true,
        24,
    );
    let normen: Vec<&str> = verstoesse.iter().map(|v| v.rechtsgrundlage).collect();
    assert!(normen.contains(&"§ 309 Nr. 9 lit. a BGB"), "{normen:?}");
    assert!(normen.contains(&"§ 309 Nr. 9 lit. b BGB"), "{normen:?}");
    assert!(normen.contains(&"§ 309 Nr. 9 lit. c BGB"), "{normen:?}");
}

/// The same terms are lawful for a business customer — § 309 does not reach
/// them (§ 310 Abs. 1 BGB).
#[test]
fn the_same_terms_are_lawful_for_a_business_customer() {
    assert!(
        domain::pruefe_laufzeit(
            false,
            Vertragsart::Sondervertrag,
            date!(2026 - 01 - 01),
            Some(date!(2029 - 01 - 01)),
            3,
            true,
            24,
        )
        .is_empty()
    );
}

/// The extension a consumer contract actually receives is open-ended, so the
/// customer can leave on a month's notice — extending it by a further fixed
/// term is what the clause forbids.
#[test]
fn a_consumer_contract_rolls_into_an_open_ended_one_and_a_business_one_does_not() {
    assert_eq!(
        domain::verlaengerung(true, date!(2026 - 12 - 31), 12, date!(2027 - 01 - 01)),
        Verlaengerung::Unbefristet
    );
    assert_eq!(
        domain::verlaengerung(false, date!(2026 - 12 - 31), 12, date!(2027 - 01 - 01)),
        Verlaengerung::Befristet(date!(2027 - 12 - 31))
    );
}
