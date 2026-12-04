use edi_energy::profile::{CodeListEdition, CodeListRegistry};
use edi_energy::{EdiEnergyMessage, EdiEnergyReport, Platform, ReleaseRegistry};
use time::macros::date;

const PARTIN: &str = include_str!("../fixtures/partin/valid/pid_37001_1_0f.edi");
const STROM: &str = include_str!("../fixtures/utilmd/valid/beispiel_55001_lieferbeginn.edi");
const GAS: &str = include_str!("../fixtures/utilmd/valid/beispiel_44001_lieferbeginn_gas.edi");
const ORDRSP: &str = include_str!("../fixtures/ordrsp/valid/geraetewechselabsicht_19015.edi");
const ADDRESS: &str = "Berlin++10115+DE";

fn missing(report: &EdiEnergyReport) -> usize {
    report
        .errors()
        .iter()
        .filter(|i| {
            i.rule_id()
                .is_some_and(|s| s.ends_with("-NAD-3251-MISSING"))
        })
        .count()
}

#[test]
fn the_owning_address_selects_the_postcode_in_every_applicable_edition() {
    for (sample, from, to) in [
        (PARTIN, "1.0f", "1.1"),
        (STROM, "S2.2", "S2.1"),
        (GAS, "G1.1", "G1.2"),
        (ORDRSP, "1.4c", "1.4b"),
    ] {
        for release in [from, to] {
            let wire = sample.replace(&format!(":UN:{from}'"), &format!(":UN:{release}'"));
            assert!(wire.contains(ADDRESS));
            let original = edi_energy::parse(wire.as_bytes())
                .unwrap()
                .validate()
                .unwrap();
            assert!(
                original.is_sendable(),
                "{release}: {:?}",
                original.sending_refusals().collect::<Vec<_>>()
            );
            for (country, required) in [
                ("GB", true),
                ("DE", true),
                ("MD", false),
                ("ME", false),
                ("MK", false),
            ] {
                let wire = wire.replacen(ADDRESS, &format!("Berlin+++{country}"), 1);
                let report = edi_energy::parse(wire.as_bytes())
                    .unwrap()
                    .validate()
                    .unwrap();
                assert_eq!(
                    missing(&report),
                    usize::from(required),
                    "{release}: {country}"
                );
                assert_eq!(report.is_sendable(), !required, "{release}: {country}");
            }
        }
    }
}

#[test]
fn an_unknown_country_and_an_absent_or_ambiguous_country_explain_their_own_condition() {
    for (country, cause) in [
        ("UK", "missing_code_list_row"),
        ("US", "missing_code_list_row"),
        ("", "undetermined"),
        ("DE:GB", "undetermined"),
    ] {
        let wire = PARTIN.replacen(ADDRESS, &format!("Berlin+++{country}"), 1);
        let report = edi_energy::parse(wire.as_bytes())
            .unwrap()
            .validate()
            .unwrap();
        assert_eq!(missing(&report), 0);
        assert!(
            report
                .iter_issues()
                .any(|i| i.context_get(cause) == Some("2") && i.context_get("de") == Some("3251")),
            "{country}: {:?}",
            report.iter_issues().collect::<Vec<_>>()
        );
    }
}

#[test]
fn the_selected_registry_controls_list_availability_in_both_validation_apis() {
    let wire = PARTIN.replacen(ADDRESS, "Berlin+++DE", 1);
    let msg = edi_energy::parse(wire.as_bytes()).unwrap();
    for (lists, available) in [
        (CodeListRegistry::new([]), false),
        (
            CodeListRegistry::new([CodeListEdition::Configurations1_4]),
            false,
        ),
        (
            CodeListRegistry::new([CodeListEdition::EuropeanCountries20230330]),
            true,
        ),
    ] {
        let registry = ReleaseRegistry::new(ReleaseRegistry::global().all_profiles().to_vec())
            .with_code_lists(lists);
        let platform = Platform::new(registry);
        let context = platform.process_context(date!(2026 - 04 - 01));
        for report in [
            platform.validate(&msg).unwrap(),
            msg.validate_with_context(&context).unwrap(),
        ] {
            assert_eq!(missing(&report), usize::from(available));
            assert_eq!(
                report
                    .iter_issues()
                    .any(|i| i.context_get("missing_code_list") == Some("2")),
                !available
            );
        }
    }
}

#[test]
fn a_different_address_cannot_supply_the_country_for_a_missing_postcode() {
    let wire = PARTIN
        .replacen(ADDRESS, "Berlin+++MD", 1)
        .replacen(ADDRESS, "Berlin+++DE", 1);
    let report = edi_energy::parse(wire.as_bytes())
        .unwrap()
        .validate()
        .unwrap();
    assert_eq!(missing(&report), 1);
    assert!(
        report
            .errors()
            .iter()
            .any(|i| i.rule_id() == Some("AHB-37001-00023-NAD-3251-MISSING"))
    );
}

#[test]
fn an_unreviewed_ahb_cannot_inherit_the_country_list_by_wire_release() {
    use edi_energy::profile::Profile;
    let mig = include_str!("../../profiles/partin/fv20260401/mig.json");
    let ahb = include_str!("../../profiles/partin/fv20260401/ahb.json");
    let ahb = ahb.replace(r#""ahb_version": "1.0f""#, r#""ahb_version": "unreviewed""#);
    let profile = Profile::from_json(mig, &ahb).unwrap();
    let wire = PARTIN.replacen(ADDRESS, "Berlin+++DE", 1);
    let msg = edi_energy::parse(wire.as_bytes()).unwrap();
    let segments = msg.segments();
    let first = segments.iter().position(|s| s.tag == "UNH").unwrap();
    let last = segments.iter().position(|s| s.tag == "UNT").unwrap();
    let issues = profile.validate(
        &segments[first..=last],
        Some(msg.detect_pruefidentifikator().unwrap()),
    );
    assert!(
        issues
            .iter()
            .any(|i| i.context_get("missing_code_list") == Some("2"))
    );
    assert!(!issues.iter().any(|i| {
        i.rule_id()
            .is_some_and(|id| id.ends_with("-NAD-3251-MISSING"))
    }));
}
