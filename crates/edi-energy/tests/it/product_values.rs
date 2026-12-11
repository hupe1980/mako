use edi_energy::profile::validate::bars_sending;
use edi_energy::{EdiEnergyMessage, Platform};

const REGISTRATION: &str = include_str!("../fixtures/utilmd/valid/beispiel_55001_lieferbeginn.edi");
const REGISTRATION_WITH_TRANCHE: &str = include_str!("../fixtures/utilmd/valid/tranche_55077.edi");
const TRANCHE: &str =
    "SEQ+Z79+1'\nPIA+5+9991000002090:Z11'\nCCI+Z66'\nCAV+ZH9:::9991000003014'\nCAV+ZV4:::40'";
const PRODUCT: &str = "SEQ+Z79+1'\nPIA+5+9991000002082:Z11'\nCCI+Z66'\nCAV+ZV4:::11XBK-EEG------Q'";

fn report(release: &str, pid: &str, products: &str) -> edi_energy::EdiEnergyReport {
    wire_report(release, pid, products, None)
}

fn wire_report(
    release: &str,
    pid: &str,
    products: &str,
    una: Option<&str>,
) -> edi_energy::EdiEnergyReport {
    let (seed, selected) = match pid {
        "55001" => (REGISTRATION, PRODUCT),
        "55077" => (REGISTRATION_WITH_TRANCHE, TRANCHE),
        _ => panic!("missing conformant seed for PID {pid}"),
    };
    assert!(seed.contains(selected));
    let wire = seed.replace(selected, products).replace("S2.2", release);
    let (message, trailer) = wire.rsplit_once("UNT+").unwrap();
    let (_, body) = message.split_once("UNH+").unwrap();
    let count = super::count_segments(&format!("UNH+{body}")) + 1;
    let (_, reference) = trailer.split_once('+').unwrap();
    let wire = format!("{message}UNT+{count}+{reference}");
    let wire = format!("{}{wire}", una.unwrap_or_default());
    Platform::with_all_profiles()
        .parse(wire.as_bytes())
        .unwrap()
        .validate()
        .unwrap()
}

fn product(code: &str, property: Option<&str>, value: &str) -> String {
    let property = property
        .map(|p| format!("CAV+ZH9:::{p}'\n"))
        .unwrap_or_default();
    format!("SEQ+Z79+1'\nPIA+5+{code}:Z11'\nCCI+Z66'\n{property}CAV+ZV4:::{value}'")
}

fn failures(report: &edi_energy::EdiEnergyReport) -> Vec<&str> {
    report
        .iter_issues()
        .filter_map(|issue| {
            let rule = issue.rule_id.as_deref()?;
            if rule.starts_with("FMT-") && rule.contains("-CAV-7110-") {
                assert!(bars_sending(issue));
                rule.rsplit('-').next()
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn the_bilanzkreis_limit_counts_characters_in_both_releases() {
    for release in ["S2.1", "S2.2"] {
        for good in ["LOCAL-BK-000001", "11XBK-EEG------Q", "ABCDEFGHIJKLMNOPQ"] {
            let r = report(release, "55001", &product("9991000002082", None, good));
            assert!(
                r.is_sendable(),
                "{release}: {:?}",
                r.sending_refusals().collect::<Vec<_>>()
            );
        }
        let r = report(
            release,
            "55001",
            &product("9991000002082", None, "ABCDEFGHIJKLMNOPQR"),
        );
        assert_eq!(failures(&r), ["970"]);
        let issue = r
            .issues_by_origin(edi_energy::RuleOrigin::Ahb)
            .find(|i| {
                i.rule_id()
                    .is_some_and(|id| id.starts_with("FMT-") && id.ends_with("-970"))
            })
            .expect("format findings belong to the AHB column");
        assert_eq!(
            edi_energy::ValidationIssueSummary::from_issue_with_pid(issue, Some(55001)).rule_origin,
            Some(edi_energy::RuleOrigin::Ahb)
        );
        assert!(r.is_valid());
        assert!(!r.is_sendable());
    }
}

#[test]
fn only_the_product_and_property_of_this_occurrence_select_the_format() {
    let percentage = |v| product("9991000002090", Some("9991000003014"), v);
    for release in ["S2.1", "S2.2"] {
        for (value, failed) in [("0", "914"), ("4.123", "930"), ("100", "955")] {
            let r = report(release, "55077", &percentage(value));
            assert_eq!(failures(&r), [failed]);
            assert!(r.is_valid());
            assert_eq!(r.sending_refusals().count(), 1);
        }
        let good = report(release, "55077", TRANCHE);
        assert!(
            good.is_sendable(),
            "{:?}",
            good.sending_refusals().collect::<Vec<_>>()
        );
        for sibling in [
            product("9991000002090", Some("9991000003022"), "123"),
            product("9991000002090", None, "123"),
        ] {
            let products = format!("{}\n{sibling}", percentage("40"));
            assert!(failures(&report(release, "55077", &products)).is_empty());
        }
    }
}

#[test]
fn a_new_list_row_cannot_apply_to_an_earlier_edition() {
    let resource = product("9991000002090", Some("9991000003220"), "UNKNOWN");
    let maximum = product("9991000003254", None, "-1");
    for (wire, pid, condition) in [(resource, "55077", "922"), (maximum, "55001", "909")] {
        assert!(failures(&report("S2.1", pid, &wire)).is_empty());
        assert_eq!(failures(&report("S2.2", pid, &wire)), [condition]);
    }
    for release in ["S2.1", "S2.2"] {
        assert_eq!(
            failures(&report(
                release,
                "55001",
                &product("9991000002397", None, "1.5")
            )),
            ["937"]
        );
    }
}

#[test]
fn the_owning_product_decides_whether_a_value_is_required() {
    for release in ["S2.1", "S2.2"] {
        let missing = PRODUCT.replace("\nCAV+ZV4:::11XBK-EEG------Q'", "");
        let r = report(release, "55001", &missing);
        assert!(
            r.errors()
                .iter()
                .any(|i| i.segment_tag.as_deref() == Some("CAV")
                    && i.message.contains("[39]")
                    && i.message.contains("missing"))
        );
        let minimum = product("9991000003262", None, "-1");
        assert_eq!(
            failures(&report(release, "55001", &minimum)).contains(&"909"),
            release == "S2.2"
        );
    }
}

#[test]
fn an_unknown_or_ambiguous_selector_is_reported_at_the_value() {
    let share = product("9991000002090", Some("9991000003014"), "100");
    let extra_characteristic = share.replace("CAV+ZV4", "CCI+Z66'\nCAV+ZV4");
    let r = report("S2.2", "55077", &extra_characteristic);
    assert!(
        r.errors()
            .iter()
            .any(|issue| issue.rule_id.as_deref() == Some("MIG-STRUCTURE"))
    );
    assert!(failures(&r).is_empty());
    for (wire, cause) in [
        (
            share.replace("9991000002090:Z11'", "9991000002090:Z11+9991000002082:Z11'"),
            "undetermined",
        ),
        (
            share.replace("9991000003014'", "9991000003014:9991000003022'"),
            "undetermined",
        ),
        (
            share.replace(
                "PIA+5+9991000002090:Z11'",
                "PIA+5+9991000002090:Z11'\nPIA+5+9991000002082:Z11'",
            ),
            "undetermined",
        ),
        (
            share.replace(
                "CAV+ZH9:::9991000003014'",
                "CAV+ZH9:::9991000003014'\nCAV+ZH9:::9991000003022'",
            ),
            "undetermined",
        ),
        (
            share
                .replace("9991000002090", "9991000002082")
                .replace("PIA+5+9991000002082:Z11'", "PIA+5+9991000002082:SRW'"),
            "undetermined",
        ),
        (
            share.replace("9991000003014", "UNKNOWN"),
            "missing_code_list_row",
        ),
    ] {
        let r = report("S2.2", "55077", &wire);
        assert!(failures(&r).is_empty(), "{wire}");
        let issue = r
            .iter_issues()
            .find(|i| i.context_get(cause) == Some("40"))
            .unwrap_or_else(|| panic!("{wire}: {:?}", r.iter_issues().collect::<Vec<_>>()));
        assert_eq!(issue.context_get("de"), Some("7110"));
        assert!(!bars_sending(issue));
    }
}

#[test]
fn a_percentage_uses_the_declared_decimal_mark_and_a_resource_uses_its_own_identifier() {
    let share = product("9991000002090", Some("9991000003014"), "99,99");
    assert!(failures(&wire_report("S2.2", "55077", &share, Some("UNA:+,? '"))).is_empty());
    assert!(failures(&report("S2.2", "55077", &share)).contains(&"914"));
    let resource = product("9991000002090", Some("9991000003220"), "D0000000010");
    assert!(report("S2.2", "55077", &resource).is_sendable());
}

#[test]
fn an_explicitly_empty_value_column_is_distinct_from_an_unavailable_row() {
    // Codeliste 1.3c ch. 6.1.2 p. 48; 1.4 ch. 6.1.3 p. 51.
    for (release, code) in [("S2.1", "9991000002008"), ("S2.2", "9991000003270")] {
        let wire = product(code, None, "1");
        let r = report(release, "55001", &wire);
        assert!(r.errors().iter().any(|i| {
            i.segment_tag.as_deref() == Some("CAV")
                && i.rule_id
                    .as_deref()
                    .is_some_and(|id| id.ends_with("NOT-PERMITTED"))
        }));
        let without_value = wire.replace("\nCAV+ZV4:::1'", "");
        let r = report(release, "55001", &without_value);
        assert!(
            !r.iter_issues()
                .any(|i| i.context_get("missing_code_list_row").is_some())
        );
    }
    let old = report("S2.1", "55001", &product("9991000003270", None, "1"));
    assert!(
        old.iter_issues()
            .any(|i| i.context_get("missing_code_list_row") == Some("40"))
    );
}
