use edi_energy::profile::{Profile, SkeletonParties, validate::bars_sending};
use edi_energy::{MessageType, Pruefidentifikator, ReleaseRegistry};
use edifact::{OwnedSegment, ValidationIssue, ValidationSeverity};

fn registration(profile: &mut Profile) -> &mut edi_energy::profile::model::Anwendungsfall {
    profile
        .ahb
        .anwendungsfaelle
        .iter_mut()
        .find(|c| c.pid == Some(55001))
        .unwrap()
}

fn example() -> (Profile, Vec<OwnedSegment>) {
    let source = ReleaseRegistry::global()
        .profiles_for(MessageType::Utilmd)
        .find(|p| p.release().as_str() == "S2.1")
        .unwrap();
    let mut segments = source.skeleton(
        source.anwendungsfall(55001).unwrap(),
        &SkeletonParties::default(),
    );
    segments.retain(|s| !s.is("LOC", "Z17"));
    let mut profile = Profile::new(source.mig.clone(), source.ahb.clone()).unwrap();
    profile.ahb.conditions.remove("499");
    let case = registration(&mut profile);
    case.rows
        .retain(|row| matches!(row.nr.as_deref(), Some("00003" | "00004" | "00005")));
    case.elements.clear();
    (profile, segments)
}

fn advisories(profile: &Profile, segments: &[OwnedSegment]) -> Vec<ValidationIssue> {
    profile
        .validate(segments, Pruefidentifikator::new(55001).ok())
        .into_iter()
        .filter(|i| i.severity == ValidationSeverity::Info)
        .collect()
}

fn set_row(profile: &mut Profile, nr: &str, statuses: &[&str]) {
    let case = registration(profile);
    case.rows
        .iter_mut()
        .find(|r| r.nr.as_deref() == Some(nr))
        .unwrap()
        .status = statuses.iter().map(|s| (*s).to_owned()).collect();
}

#[test]
fn each_unresolved_place_names_its_own_cause() {
    let (mut profile, segments) = example();
    set_row(&mut profile, "00003", &["Muss [499]"]);
    set_row(&mut profile, "00004", &["Muss [5]"]);
    set_row(&mut profile, "00005", &["Muss [2284]"]);
    let findings = advisories(&profile, &segments);
    assert_eq!(findings.len(), 3);
    for (nr, kind, id) in [
        ("00003", "unreadable", "499"),
        ("00004", "missing_context", "5"),
        ("00005", "undetermined", "2284"),
    ] {
        let issue = findings
            .iter()
            .find(|i| i.context_get("nr") == Some(nr))
            .unwrap();
        assert_eq!(issue.context_get(kind), Some(id));
        assert_eq!(issue.context_get("pid"), Some("55001"));
        assert!(!bars_sending(issue));
    }
}

#[test]
fn causes_only_survive_undecided_branches_and_status_alternatives() {
    let (mut profile, segments) = example();
    profile
        .ahb
        .conditions
        .insert("8".into(), "Wenn FTX+ZZZ vorhanden".into());
    set_row(
        &mut profile,
        "00003",
        &["Muss ([5] ∧ [8]) ∨ ([499] ∧ [499])"],
    );
    set_row(&mut profile, "00004", &["Muss [5]", "Muss"]);
    let findings = advisories(&profile, &segments);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].context_get("unreadable"), Some("499"));
    assert_eq!(findings[0].context_get("missing_context"), None);
}

#[test]
fn an_unreadable_status_or_package_is_attributed_to_the_profile() {
    let (mut profile, segments) = example();
    profile.ahb.packages.insert("90P".into(), "[90P]".into());
    profile.ahb.packages.insert("91P".into(), "[".into());
    profile.ahb.packages.insert("92P".into(), "[5]".into());
    for (status, kind, id) in [
        ("Muss [", "unreadable", ""),
        ("Mus", "unreadable", ""),
        ("Muss [90P]", "unreadable", "90P"),
        ("Muss [91P]", "unreadable", "91P"),
        ("Muss [93P]", "unreadable", "93P"),
        ("Muss [92P]", "missing_context", "5"),
    ] {
        set_row(&mut profile, "00003", &[status]);
        let findings = advisories(&profile, &segments);
        assert_eq!(findings.len(), 1, "{status}");
        assert_eq!(findings[0].context_get(kind), Some(id), "{status}");
    }
}

#[test]
fn a_package_without_its_required_code_names_only_an_unresolved_minimum() {
    use edi_energy::profile::model::{ElementRule, Operand};

    let (mut profile, segments) = example();
    profile.ahb.packages.insert("92P".into(), "[5]".into());
    let case = registration(&mut profile);
    case.elements.push(ElementRule {
        nr: "00003".into(),
        de: "0062".into(),
        occurrence: 0,
        operands: vec![Operand {
            code: Some("ABSENT".into()),
            operand: "X [92P1..1]".into(),
        }],
    });
    let findings = advisories(&profile, &segments);
    assert_eq!(findings.len(), 1);
    assert_eq!(
        findings[0].rule_id(),
        Some("AHB-55001-00003-UNH-0062-PAKET-92P-ABSENT-MIN-CONDITION-UNKNOWN")
    );
    assert_eq!(findings[0].context_get("missing_context"), Some("5"));
    profile.ahb.packages.insert("90P".into(), String::new());
    let case = registration(&mut profile);
    case.elements[0].operands[0].operand = "X [92P1..1] ∨ [90P]".into();
    let findings = advisories(&profile, &segments);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].context_get("missing_context"), Some("5"));
    let case = registration(&mut profile);
    case.elements[0].operands[0].operand = "X [92P0..1]".into();
    assert!(advisories(&profile, &segments).is_empty());
}

#[test]
fn an_unconditional_uncoded_operand_settles_a_present_value() {
    use edi_energy::profile::model::{ElementRule, Operand};

    let (mut profile, segments) = example();
    let case = registration(&mut profile);
    case.elements.push(ElementRule {
        nr: "00003".into(),
        de: "0062".into(),
        occurrence: 0,
        operands: vec![Operand {
            code: None,
            operand: "X [5]".into(),
        }],
    });
    let findings = advisories(&profile, &segments);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].context_get("missing_context"), Some("5"));
    let case = registration(&mut profile);
    case.elements[0].operands.push(Operand {
        code: None,
        operand: "X".into(),
    });
    assert!(advisories(&profile, &segments).is_empty());
}

#[test]
fn separate_parent_occurrences_survive_the_sdk_summary() {
    let source = ReleaseRegistry::global()
        .profiles_for(MessageType::Utilmd)
        .find(|p| p.release().as_str() == "S2.1")
        .unwrap();
    let segments = source.skeleton(
        source.anwendungsfall(55235).unwrap(),
        &SkeletonParties::default(),
    );
    let mut profile = Profile::new(source.mig.clone(), source.ahb.clone()).unwrap();
    let case = profile
        .ahb
        .anwendungsfaelle
        .iter_mut()
        .find(|c| c.pid == Some(55235))
        .unwrap();
    case.rows
        .iter_mut()
        .find(|r| r.nr.as_deref() == Some("00399"))
        .unwrap()
        .status = vec!["Muss [5]".into()];
    let summaries: Vec<_> = profile
        .validate(&segments, Pruefidentifikator::new(55235).ok())
        .iter()
        .filter(|i| i.rule_id() == Some("AHB-55235-00399-SEQ-CONDITION-UNKNOWN"))
        .map(|i| edi_energy::ValidationIssueSummary::from_issue_with_pid(i, Some(55235)))
        .collect();
    assert!(summaries.len() >= 2);
    for (index, summary) in summaries.iter().enumerate() {
        assert_eq!(summary.parent_repetition, Some(index));
        assert_eq!(summary.condition_causes["missing_context"], ["5"]);
    }
}

#[test]
fn a_package_maximum_names_the_nested_failed_gate_and_the_public_code() {
    use edi_energy::profile::model::{ElementRule, Operand};

    let (mut profile, segments) = example();
    profile.ahb.packages.insert("90P".into(), "[91P]".into());
    profile.ahb.packages.insert("91P".into(), "[".into());
    let code = segments[0].component_str(1, 0).unwrap();
    assert_eq!(code, "UTILMD");
    registration(&mut profile).elements.push(ElementRule {
        nr: "00003".into(),
        de: "0065".into(),
        occurrence: 0,
        operands: vec![Operand {
            code: Some("UTILMD".into()),
            operand: "X [90P0..0]".into(),
        }],
    });
    let findings = advisories(&profile, &segments);
    let bounds: Vec<_> = findings
        .iter()
        .filter(|i| i.rule_id().is_some_and(|id| id.contains("-PAKET-")))
        .collect();
    assert_eq!(bounds.len(), 1);
    assert_eq!(
        bounds[0].rule_id(),
        Some("AHB-55001-00003-UNH-0065-PAKET-90P-UTILMD-MAX-CONDITION-UNKNOWN")
    );
    assert_eq!(bounds[0].context_get("unreadable"), Some("91P"));
}

#[test]
fn the_negated_gas_msb_condition_requires_only_facts_that_can_change_the_answer() {
    use edi_energy::profile::{PartnerContext, PartyFacts, Sparte};
    let (mut profile, segments) = example();
    profile.ahb.conditions.insert(
        "101".into(),
        "Wenn MP-ID in SG2 NAD+MR mit Rolle MSB in der Sparte Gas nicht vorhanden".into(),
    );
    set_row(&mut profile, "00005", &["Muss [101]"]);
    let without_dtm: Vec<_> = segments.into_iter().filter(|s| s.tag != "DTM").collect();
    for (role, sector, unknown, required) in [
        (Some("MSB"), Some(Sparte::Gas), false, false),
        (Some("MSB"), None, true, false),
        (None, Some(Sparte::Gas), true, false),
        (None, None, true, false),
        (Some("NB"), None, false, true),
        (None, Some(Sparte::Strom), false, true),
    ] {
        let partners = PartnerContext {
            receiver: PartyFacts {
                role: role.map(str::to_owned),
                sector,
            },
            ..Default::default()
        };
        let issues = profile.validate_with_partners(
            &without_dtm,
            Pruefidentifikator::new(55001).ok(),
            &partners,
            '.',
        );
        let at_place = || {
            issues
                .iter()
                .filter(|i| i.context_get("nr") == Some("00005"))
        };
        assert_eq!(
            at_place().any(|i| i.context_get("missing_context") == Some("101")),
            unknown,
            "{role:?} {sector:?} {issues:?}"
        );
        assert_eq!(
            at_place().any(|i| i.rule_id().is_some_and(|r| r.ends_with("-MISSING"))),
            required,
            "{role:?} {sector:?} {issues:?}"
        );
    }
}
