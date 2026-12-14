//! Every Anwendungsfall of every embedded profile has a skeleton that its own
//! Prüfschablone accepts.
//!
//! The skeleton is generated from the profile, so this is not a test of BDEW
//! conformance; it is the consistency check between the three things the
//! profile pipeline produces — the extracted MIG, the extracted AHB column and
//! the validator's reading of both. A contradiction (a data element the AHB
//! column lists but the MIG marks `N`, a group the column requires whose
//! trigger it does not list, an element the MIG requires that the column
//! omits) surfaces here as a finding on a skeleton, per Anwendungsfall.

use edi_energy::profile::SkeletonParties;
use edi_energy::profile::validate::bars_sending;
use edi_energy::{Platform, Pruefidentifikator};

#[test]
fn every_anwendungsfall_has_a_conformant_skeleton() {
    let platform = Platform::with_all_profiles();
    let mut failures: Vec<String> = Vec::new();
    let mut checked = 0usize;
    for profile in platform.registry().all_profiles() {
        for af in profile.anwendungsfaelle() {
            let segs = profile.skeleton(af, &SkeletonParties::default());
            let pid = af.pid.and_then(|p| Pruefidentifikator::new(p).ok());
            let issues = profile.validate(&segs, pid);
            let errors: Vec<_> = issues.iter().filter(|i| bars_sending(i)).collect();
            checked += 1;
            let errors: Vec<_> = errors.into_iter().collect();
            if !errors.is_empty() {
                let wire =
                    String::from_utf8_lossy(&edifact::segments_to_bytes(&segs).unwrap_or_default())
                        .replace('\'', "'\n  ");
                failures.push(format!(
                    "{} {} {}: {} error(s)\n  {}\n{}",
                    profile.message_type(),
                    profile.release(),
                    af.pid.map_or_else(|| af.name.clone(), |p| p.to_string()),
                    errors.len(),
                    wire.trim_end(),
                    errors
                        .iter()
                        .map(|e| format!("    [{}] {}", e.rule_id().unwrap_or("-"), e.message))
                        .collect::<Vec<_>>()
                        .join("\n")
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} skeletons do not validate against their own Prüfschablone:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[cfg(feature = "utilmd")]
#[test]
fn the_55235_skeleton_assigns_the_ngz_rule_to_its_own_sg8() {
    for release in ["S2.1", "S2.2"] {
        let profile = edi_energy::ReleaseRegistry::global()
            .profiles_for(edi_energy::MessageType::Utilmd)
            .find(|profile| profile.release().as_str() == release)
            .expect(release);
        let case = profile.anwendungsfall(55235).expect("UTILMD 55235");
        let segments = profile.skeleton(case, &SkeletonParties::default());
        let wire = String::from_utf8(edifact::segments_to_bytes(&segments).unwrap()).unwrap();
        let groups: Vec<_> = wire
            .split("SEQ+")
            .filter_map(|group| group.strip_prefix("Z22'"))
            .collect();
        for (qualifier, requires_ngz) in [("CAV+ZA5'", false), ("CAV+ZF1'", true)] {
            let group = groups
                .iter()
                .find(|group| group.contains(qualifier))
                .expect(qualifier);
            assert_eq!(
                group.contains("CCI+Z48++ZE7'"),
                requires_ngz,
                "{} {qualifier}",
                profile.release()
            );
        }
    }
}

#[cfg(feature = "utilmd")]
#[test]
fn the_emob_registration_and_ngz_assignment_require_their_sg8() {
    for profile in edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .filter(|p| matches!(p.release().as_str(), "S2.1" | "S2.2"))
    {
        for (number, old_trigger, new_trigger) in
            [(55235, "00399", "00359"), (55238, "00115", "00109")]
        {
            let pid = Pruefidentifikator::new(number).unwrap();
            let case = profile.anwendungsfall(number).unwrap();
            let mut segments = profile.skeleton(case, &SkeletonParties::default());
            assert!(
                !profile
                    .validate(&segments, Some(pid))
                    .iter()
                    .any(bars_sending)
            );
            let resolution = profile.structure.resolve(&segments);
            let ranges: Vec<_> = resolution
                .instances
                .iter()
                .filter(|instance| {
                    instance.node.and_then(|n| profile.structure.group(n)) == Some("SG8")
                })
                .map(|instance| instance.first..instance.last)
                .collect();
            assert!(!ranges.is_empty());
            for range in ranges.into_iter().rev() {
                segments.drain(range);
            }
            let trigger = if profile.release().as_str() == "S2.1" {
                old_trigger
            } else {
                new_trigger
            };
            let expected = format!("AHB-{number}-SG8-{trigger}-MISSING");
            let issues = profile.validate(&segments, Some(pid));
            assert!(
                issues
                    .iter()
                    .any(|issue| bars_sending(issue) && issue.rule_id() == Some(expected.as_str())),
                "{number} {}: {issues:?}",
                profile.release()
            );
        }
    }
}

#[cfg(feature = "utilmd")]
#[test]
fn the_emob_reply_requires_sg8_only_for_its_confirming_decision() {
    for profile in edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .filter(|p| matches!(p.release().as_str(), "S2.1" | "S2.2"))
    {
        let case = profile.anwendungsfall(55239).unwrap();
        let pid = Pruefidentifikator::new(55239).unwrap();
        let mut wire = profile.skeleton(case, &SkeletonParties::default());
        let res = profile.structure.resolve(&wire);
        for group in res
            .instances
            .iter()
            .rev()
            .filter(|g| g.node.and_then(|n| profile.structure.group(n)) == Some("SG8"))
        {
            wire.drain(group.first..group.last);
        }
        let status = wire
            .iter()
            .position(|seg| seg.tag == "STS" && seg.component_str(0, 0) == Some("E01"))
            .unwrap();
        for (tree, code, required) in [
            ("E_0510", "A02", true),
            ("E_0510", "A01", false),
            ("E_0510", "A99", false),
            ("E_0513", "A99", false),
        ] {
            wire[status].elements[2] = edifact::Element::of(&[code, tree]).into_owned();
            let issues = profile.validate(&wire, Some(pid));
            for trigger in if profile.release().as_str() == "S2.1" {
                ["00115", "00196"]
            } else {
                ["00109", "00183"]
            } {
                let rule = format!("AHB-55239-SG8-{trigger}-MISSING");
                assert_eq!(
                    issues
                        .iter()
                        .any(|issue| bars_sending(issue) && issue.rule_id() == Some(rule.as_str())),
                    required,
                    "{tree} {code} {rule}"
                );
            }
        }
    }
}

/// UTILMD Strom AHB 2.2 ch. 13.16 pp. 933–934 `[2096]`, `[594]` and `[662]`.
#[cfg(feature = "utilmd")]
#[test]
fn a_ngz_assignment_has_exactly_two_points_per_ide() {
    for profile in edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .filter(|p| matches!(p.release().as_str(), "S2.1" | "S2.2"))
    {
        for pid in [55235, 55236, 55237] {
            let segments = profile.skeleton(
                profile.anwendungsfall(pid).unwrap(),
                &SkeletonParties::default(),
            );
            let points = segments
                .iter()
                .filter(|s| s.tag == "LOC" && s.component_str(0, 0) == Some("Z15"))
                .collect::<Vec<_>>();
            assert_eq!(points.len(), 2, "{} {pid}", profile.release());
            assert_ne!(points[0].component_str(1, 0), points[1].component_str(1, 0));
            if pid == 55235 {
                let refs = segments
                    .iter()
                    .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("AVE"))
                    .map(|s| s.component_str(0, 1).unwrap())
                    .collect::<std::collections::BTreeSet<_>>();
                assert_eq!(
                    refs,
                    points
                        .iter()
                        .map(|s| s.component_str(1, 0).unwrap())
                        .collect()
                );
            }
            let loc = segments.iter().position(|s| s.tag == "LOC").unwrap();
            for n in [1, 3] {
                let mut wrong = segments.clone();
                if n == 1 {
                    wrong.remove(loc);
                } else {
                    wrong.insert(loc, segments[loc].clone());
                }
                let issues = profile.validate(&wrong, Some(Pruefidentifikator::new(pid).unwrap()));
                assert!(
                    issues
                        .iter()
                        .any(|i| i.rule_id().is_some_and(|id| id.ends_with("-CARDINALITY"))),
                    "{} {pid}: {issues:?}",
                    profile.release()
                );
            }
        }
    }
}

/// The sweep above holds a skeleton to what a sender may send, and that is
/// stricter than validity: a Formatbedingung finding is a warning, which a
/// receiver answers with „Z35 Format nicht eingehalten" (APERAK AHB 1.1
/// Kap. 2.1.2.1, S. 12). A 55001 skeleton whose Marktlokations-ID carries a
/// wrong check digit stays valid and is still not sendable.
#[cfg(feature = "utilmd")]
#[test]
fn a_formatbedingung_finding_keeps_a_skeleton_from_being_sent() {
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .find(|p| p.release().as_str() == "S2.1")
        .expect("UTILMD S2.1 is shipped");
    let af = profile.anwendungsfall(55001).expect("55001");
    let segs = profile.skeleton(af, &SkeletonParties::default());
    let wire = String::from_utf8(edifact::segments_to_bytes(&segs).unwrap()).unwrap();
    let malo = wire
        .split('\'')
        .find_map(|s| s.strip_prefix("LOC+Z16+"))
        .expect("the skeleton names its Marktlokation")
        .to_owned();
    let mut wrong = malo.clone();
    let last = wrong.pop().and_then(|c| c.to_digit(10)).expect("a digit");
    wrong.push(char::from_digit((last + 1) % 10, 10).expect("a digit"));
    let tampered = wire.replace(&format!("LOC+Z16+{malo}'"), &format!("LOC+Z16+{wrong}'"));
    let segs: Vec<edifact::OwnedSegment> = edifact::from_bytes(tampered.as_bytes())
        .map(|s| s.map(edifact::Segment::into_owned))
        .collect::<Result<_, _>>()
        .expect("the tampered skeleton parses");
    let issues = profile.validate(&segs, Pruefidentifikator::new(55001).ok());
    assert!(
        issues
            .iter()
            .all(|i| i.severity != edifact::ValidationSeverity::Error),
        "the tampered skeleton is still valid: {issues:#?}"
    );
    let refusals: Vec<_> = issues
        .iter()
        .filter(|i| bars_sending(i))
        .filter_map(|i| i.rule_id())
        .collect();
    assert!(
        refusals
            .iter()
            .any(|r| r.starts_with("FMT-55001-") && r.ends_with("-950")),
        "a wrong check digit bars sending under [950]: {refusals:?}\n{tampered}"
    );
}

/// The same device-number format binds on gateway and Steuerbox CAVs and on
/// the Z14 reference. Each selected column must locate its own DE 7110 or 1154.
#[cfg(feature = "utilmd")]
#[test]
fn device_number_findings_reach_every_binding_utilmd_column() {
    use std::collections::BTreeSet;

    let mut checked = 0;
    for profile in
        edi_energy::ReleaseRegistry::global().profiles_for(edi_energy::MessageType::Utilmd)
    {
        for af in profile.anwendungsfaelle() {
            let expected: BTreeSet<_> = af
                .elements
                .iter()
                .filter(|field| field.operands.iter().any(|op| op.operand == "X [952]"))
                .map(|field| {
                    let layout = profile.mig.segment(&field.nr).unwrap();
                    format!(
                        "FMT-{}-{}-{}-{}-952",
                        af.pid.unwrap(),
                        field.nr,
                        layout.tag,
                        field.de
                    )
                })
                .collect();
            if expected.is_empty() {
                continue;
            }
            for (value, refused) in [
                ("7ELS9636042229", false),
                ("EBSI0063539421", false),
                ("7ELSFF36042229", true),
            ] {
                let wire = format!(
                    "IDE+24+1'SEQ+Z20'RFF+Z14:{value}'SEQ+Z13'CCI+++Z75'CAV+Z30:::{value}'SEQ+Z14'CCI+++Z76'CAV+Z30:::{value}'"
                );
                let segments = edifact::from_bytes(wire.as_bytes())
                    .map(|s| s.map(edifact::Segment::into_owned))
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                let issues =
                    profile.validate(&segments, Pruefidentifikator::new(af.pid.unwrap()).ok());
                let found: BTreeSet<_> = issues
                    .iter()
                    .filter(|i| bars_sending(i))
                    .filter_map(|i| i.rule_id())
                    .filter(|id| id.ends_with("-952"))
                    .map(str::to_owned)
                    .collect();
                if refused {
                    assert_eq!(found, expected, "{} {:?}", profile.release(), af.pid);
                } else {
                    assert!(found.is_empty(), "{value}: {found:?}");
                }
            }
            checked += expected.len();
        }
    }
    assert_eq!(checked, 86);
}

/// PRICAT MIG 2.1 Segmentlayout pp. 18, 27 gives both SG17 variants the same
/// message-wide LIN number. Each IFTSTA Vorgang is likewise numbered within
/// its Nachricht (IFTSTA MIG 2.1 Segmentlayout pp. 14, 25).
#[cfg(all(feature = "pricat", feature = "iftsta"))]
#[test]
fn message_ordinals_span_groups_and_restart_on_the_next_message() {
    use edi_energy::MessageType;
    for (kind, pid, seed, tag, ei, de, bad_third) in [
        (
            MessageType::Pricat,
            27003,
            "PGI+9'LIN+1++1-01-1-001:Z09'LIN+2++1-01-1-002:Z09'LIN+3++1-01-1-003:Z09'",
            "LIN",
            0,
            "1082",
            "1",
        ),
        (
            MessageType::Pricat,
            27003,
            "BGM+Z70+DOK27003'PGI+Z01'LIN+1++1-08-1-03254005:Z09'LIN+2++1-08-1-03254005-01:Z09'LIN+3++1-08-1-03254005-01-1:Z09'",
            "LIN",
            0,
            "1082",
            "1",
        ),
        (
            MessageType::Iftsta,
            21029,
            "CNI+1'CNI+2'CNI+3'",
            "CNI",
            0,
            "1490",
            "4",
        ),
        (
            MessageType::Iftsta,
            21000,
            "EQD+Z01+1'EQD+Z01+2'EQD+Z01+3'",
            "EQD",
            1,
            "8260",
            "2",
        ),
    ] {
        let profile = edi_energy::ReleaseRegistry::global()
            .profiles_for(kind)
            .find(|p| p.release().as_str() == "2.1")
            .expect("published profile");
        let af = profile.anwendungsfall(pid).unwrap();
        let seed = edifact::from_bytes(seed.as_bytes())
            .map(|s| s.map(edifact::Segment::into_owned))
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let segments = profile.complete(&seed, af, &SkeletonParties::default());
        let validate = |segs: &[edifact::OwnedSegment]| {
            profile.validate(segs, Pruefidentifikator::new(pid).ok())
        };
        let clean = validate(&segments);
        assert!(
            clean.iter().all(|i| !bars_sending(i)),
            "{kind} has a conformant sequence: {clean:?}"
        );
        let places: Vec<_> = segments
            .iter()
            .enumerate()
            .filter_map(|(index, seg)| (seg.tag == tag).then_some(index))
            .collect();
        assert_eq!(places.len(), 3);
        for (ordinal, wrong) in [(1, "0"), (1, "X"), (3, bad_third)] {
            let mut tampered = segments.clone();
            let index = places[ordinal - 1];
            tampered[index].elements[ei] = edifact::Element::of(&[wrong]).into_owned();
            let findings: Vec<_> = validate(&tampered)
                .into_iter()
                .filter(|i| i.rule_id().is_some_and(|id| id.ends_with("-911")))
                .collect();
            assert_eq!(
                findings.len(),
                1,
                "{kind} still counts the malformed occurrence"
            );
            let finding = &findings[0];
            assert!(bars_sending(finding));
            assert_eq!(finding.segment_position, u32::try_from(index + 1).ok());
            assert!(finding.rule_id().unwrap().ends_with(&format!("-{de}-911")));
            assert!(
                finding
                    .message
                    .contains(&format!("expected position {ordinal}"))
            );
        }
        assert!(
            validate(&segments).iter().all(|i| !bars_sending(i)),
            "{kind} restarts at one"
        );
    }
}

/// A wrong first position reaches the sender through each release's normal
/// parse and date-selected validation paths, including both IFTSTA Vorgänge.
#[cfg(all(
    feature = "iftsta",
    feature = "invoic",
    feature = "orders",
    feature = "pricat",
    feature = "quotes",
    feature = "reqote"
))]
#[test]
fn every_sequence_edition_refuses_a_wrong_first_position_on_the_wire() {
    use edi_energy::{EdiEnergyMessage, MessageType};
    let cases = [
        (MessageType::Iftsta, 21000, "EQD+Z01+"),
        (MessageType::Iftsta, 21029, "CNI+"),
        (MessageType::Invoic, 31002, "LIN+"),
        (MessageType::Orders, 17121, "LIN+"),
        (MessageType::Pricat, 27001, "LIN+"),
        (MessageType::Quotes, 15001, "LIN+"),
        (MessageType::Reqote, 35005, "LIN+"),
    ];
    for (kind, pid, prefix) in cases {
        let profiles: Vec<_> = edi_energy::ReleaseRegistry::global()
            .profiles_for(kind)
            .collect();
        assert_eq!(profiles.len(), 2, "{kind} editions in the reviewed corpus");
        for profile in profiles {
            let af = profile.anwendungsfall(pid).unwrap();
            let wire = String::from_utf8(
                profile
                    .skeleton_interchange(af, &SkeletonParties::default())
                    .unwrap(),
            )
            .unwrap();
            let day = profile.valid_from().unwrap();
            let validate = |wire: &str| {
                edi_energy::parse(wire.as_bytes())
                    .unwrap()
                    .validate_on_date(day)
                    .unwrap()
            };
            let report = validate(&wire);
            assert!(
                report.is_sendable(),
                "{kind} {day} conformant original: {report:?}"
            );
            let wrong = wire.replacen(&format!("'{prefix}1"), &format!("'{prefix}2"), 1);
            assert_ne!(wire, wrong, "{kind} {day} has a first {prefix} position");
            let report = validate(&wrong);
            let findings: Vec<_> = report
                .iter_issues()
                .filter(|i| i.rule_id().is_some_and(|id| id.ends_with("-911")))
                .collect();
            assert_eq!(findings.len(), 1, "{kind} {day}: {findings:?}");
            assert!(report.is_valid() && !report.is_sendable());
        }
    }
}

/// PRICAT MIG 2.1 Segmentlayout pp. 13–15 gives the MP-ID's agency
/// on NAD+MR/MS and the area EIC of the Regelzone on LOC+231.
#[cfg(feature = "pricat")]
#[test]
fn pricat_skeleton_uses_party_agencies_and_an_area_eic() {
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Pricat)
        .find(|p| p.release().as_str() == "2.1")
        .unwrap();
    let af = profile.anwendungsfall(27001).unwrap();
    let parties = SkeletonParties {
        sender: "9900357000004".to_owned(),
        ..SkeletonParties::default()
    };
    let completion = profile.completion(&[], af, &parties);
    let find = |tag: &str, qualifier: &str| {
        completion
            .segments
            .iter()
            .find(|s| s.tag == tag && s.component_str(0, 0) == Some(qualifier))
            .unwrap()
    };
    assert_eq!(find("NAD", "MR").component_str(1, 2), Some("9"));
    assert_eq!(find("NAD", "MS").component_str(1, 2), Some("293"));
    assert!(completion.unstated.iter().all(|u| u.de != "3055"));
    let area = find("LOC", "231").component_str(1, 0).unwrap();
    let eic = rubo4e::identifiers::EicCode::new(area).expect("valid Regelzone EIC");
    assert_eq!(eic.eic_type(), rubo4e::identifiers::EicType::Area);

    let invalid = SkeletonParties {
        sender: "unknown".into(),
        ..parties
    };
    let segments = profile.skeleton(af, &invalid);
    assert!(
        profile
            .validate(&segments, Pruefidentifikator::new(27001).ok())
            .iter()
            .any(|i| i
                .rule_id()
                .is_some_and(|id| id.ends_with("-NAD-3055-MISSING")))
    );
}

/// ORDERS MIG 1.4c Segmentlayout pp. 90, 99 numbers products within the
/// request, including two products identified by different LIN qualifiers.
#[cfg(feature = "orders")]
#[test]
fn completion_derives_a_missing_ordinal_and_preserves_a_stated_one() {
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Orders)
        .find(|p| p.release().as_str() == "1.4c")
        .unwrap();
    let af = profile.anwendungsfall(17121).unwrap();
    let parties = SkeletonParties::default();
    let skeleton = profile.skeleton(af, &parties);
    let numbers = |segments: &[edifact::OwnedSegment]| {
        segments
            .iter()
            .filter(|s| s.tag == "LIN")
            .map(|s| s.component_str(0, 0).unwrap_or("").to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(numbers(&skeleton), ["1", "2"]);
    let mut seeded = skeleton;
    let second = seeded.iter_mut().filter(|s| s.tag == "LIN").nth(1).unwrap();
    second.elements[0] = edifact::Element::of(&["8"]).into_owned();
    let completed = profile.completion(&seeded, af, &parties);
    assert_eq!(numbers(&completed.segments), ["1", "8"]);
    assert!(
        profile
            .validate(&completed.segments, Pruefidentifikator::new(17121).ok())
            .iter()
            .any(|i| i.rule_id().is_some_and(|r| r.ends_with("-1082-911")))
    );
    let second = seeded.iter_mut().filter(|s| s.tag == "LIN").nth(1).unwrap();
    second.elements[0] = edifact::Element::of::<&str>(&[]).into_owned();
    let completed = profile.completion(&seeded, af, &parties);
    assert_eq!(numbers(&completed.segments), ["1", "2"]);
    assert!(completed.unstated.iter().all(|u| u.de != "1082"));
}

/// `Profile::complete` keeps what a sender states and fills the rest of the
/// column: a 55001 seed that names only the Vorgang, the Marktlokation and
/// the Bilanzkreis comes back conformant with those values intact. Completion
/// only adds — a place the column does not permit (`LOC+Z17` on a
/// Lieferbeginn) stays where the sender put it, and validation says so.
#[cfg(feature = "utilmd")]
#[test]
fn a_seed_is_completed_to_its_column_and_keeps_its_values() {
    use edi_energy::profile::SkeletonParties;

    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .find(|p| p.release().as_str() == "S2.1")
        .expect("UTILMD S2.1 is shipped");
    let af = profile.anwendungsfall(55001).expect("55001");
    // `DTM+92` is 31.01.2026 23:00 UTC because [UB1] puts a Beginn-Zeitpunkt on
    // the day boundary in gesetzlicher deutscher Zeit: 01.02.2026 00:00 MEZ.
    let seed = b"UNH+MSG-7+UTILMD:D:11A:UN:S2.1'BGM+E01+DOC-7'DTM+137:202601150800?+00:303'\
NAD+MS+4012345000023::9'NAD+MR+9900357000004::293'IDE+24+VG-ABC'\
DTM+92:202601312300?+00:303'LOC+Z16+51238696781'LOC+Z17+DE00056266802AO6G56M11SN51G21M24S'\
RFF+Z13:55001'SEQ+Z79+1'PIA+5+9991000002082:Z11'CCI+Z66'CAV+ZV4:::11XBK-STD------Y'UNT+15+MSG-7'";
    let seed: Vec<edifact::OwnedSegment> = edifact::from_bytes(seed)
        .map(|s| s.map(edifact::Segment::into_owned))
        .collect::<Result<_, _>>()
        .expect("the seed parses");
    let parties = SkeletonParties {
        sender: "4012345000023".into(),
        receiver: "9900357000004".into(),
    };
    let done = profile.complete(&seed, af, &parties);
    let wire = String::from_utf8(edifact::segments_to_bytes(&done).unwrap()).unwrap();
    let issues = profile.validate(&done, edi_energy::Pruefidentifikator::new(55001).ok());
    let ids: Vec<&str> = issues
        .iter()
        .filter(|i| i.severity != edifact::ValidationSeverity::Info)
        .filter_map(|i| i.rule_id())
        .collect();
    assert_eq!(
        ids,
        ["AHB-55001-00055-LOC-NOT-PERMITTED"],
        "only what the sender chose is left to report: {wire}\n{issues:#?}"
    );
    for kept in [
        "IDE+24+VG-ABC'",
        "LOC+Z16+51238696781'",
        "CAV+ZV4:::11XBK-STD------Y'",
        "BGM+E01+DOC-7'",
        "UNH+MSG-7+",
    ] {
        assert!(
            wire.contains(kept),
            "{kept} must survive completion: {wire}"
        );
    }
    assert!(
        wire.contains("LOC+Z17+DE00056266802AO6G56M11SN51G21M24S'"),
        "kept as stated: {wire}"
    );
    assert!(
        wire.contains("NAD+Z09+"),
        "the column's Kunde is filled in: {wire}"
    );
    assert!(
        wire.contains("STS+7++E01"),
        "the Transaktionsgrund is filled in: {wire}"
    );
}

/// Every `303` value a skeleton samples is the UTC instant a German day
/// begins — 00:00 Europe/Berlin in Strom, the Gastag's 06:00 in Gas
/// (Allgemeine Festlegungen V6.1d Kap. 3.1) — so a skeleton used as a fixture
/// or completed into a message never carries an instant that names no day.
///
/// A UTILMD release says its Sparte (`S…` Strom, `G…` Gas); the other AHBs are
/// Sparte-neutral, and there a day start of either Sparte is a day start.
#[test]
fn every_303_sample_begins_a_german_day() {
    use mako_fristen::{Sparte, tag_des_beginns};

    let platform = Platform::with_all_profiles();
    let mut failures: Vec<String> = Vec::new();
    for profile in platform.registry().all_profiles() {
        let release = profile.release().to_string();
        let sparten: &[Sparte] = match release.chars().next() {
            Some('S') => &[Sparte::Strom],
            Some('G') => &[Sparte::Gas],
            _ => &[Sparte::Strom, Sparte::Gas],
        };
        for af in profile.anwendungsfaelle() {
            let segs = profile.skeleton(af, &SkeletonParties::default());
            let wire = String::from_utf8(edifact::segments_to_bytes(&segs).unwrap_or_default())
                .unwrap_or_default();
            for seg in wire.split('\'') {
                let Some(body) = seg.trim().strip_prefix("DTM+") else {
                    continue;
                };
                let parts: Vec<String> = body
                    .replace("?+", "+")
                    .split(':')
                    .map(str::to_owned)
                    .collect();
                if parts.get(2).map(String::as_str) != Some("303") {
                    continue;
                }
                let value = &parts[1];
                let instant = time::PrimitiveDateTime::parse(
                    &value[..12],
                    time::macros::format_description!("[year][month][day][hour][minute]"),
                )
                .map(|t| t.assume_utc());
                let begins_a_day = instant.is_ok_and(|i| {
                    value[12..] == *"+00" && sparten.iter().any(|&s| tag_des_beginns(i, s).is_ok())
                });
                if !begins_a_day {
                    failures.push(format!(
                        "{} {release} {}: DTM+{} {value}",
                        profile.message_type(),
                        af.pid.map_or_else(|| af.name.clone(), |p| p.to_string()),
                        parts[0],
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} skeleton 303 values begin no German day:\n  {}",
        failures.len(),
        failures.join("\n  ")
    );
}

/// Every skeleton `DTM` value has the shape its own DE 2379 names — the code
/// the column fixes and the generator writes beside it. A `303`-shaped value
/// under `304` (`CCYYMMDDHHMMSSZZZ`, MSCONS AHB 3.2 Kap. 8.3.3, S. 96, the
/// Versionsangabe) is refused by any receiver that reads the version.
#[test]
fn every_dtm_value_has_the_shape_of_its_format_code() {
    let platform = Platform::with_all_profiles();
    let mut failures: Vec<String> = Vec::new();
    for profile in platform.registry().all_profiles() {
        for af in profile.anwendungsfaelle() {
            let segs = profile.skeleton(af, &SkeletonParties::default());
            let wire = String::from_utf8(edifact::segments_to_bytes(&segs).unwrap_or_default())
                .unwrap_or_default();
            for seg in wire.split('\'') {
                let Some(body) = seg.trim().strip_prefix("DTM+") else {
                    continue;
                };
                let parts: Vec<String> = body
                    .replace("?+", "+")
                    .split(':')
                    .map(str::to_owned)
                    .collect();
                let (Some(value), Some(format)) = (parts.get(1), parts.get(2)) else {
                    continue;
                };
                let digits =
                    |n: usize| value.len() == n && value.bytes().all(|b| b.is_ascii_digit());
                let zoned = |n: usize| {
                    value.len() == n + 3
                        && value[..n].bytes().all(|b| b.is_ascii_digit())
                        && value[n..] == *"+00"
                };
                let fits = match format.as_str() {
                    "102" => digits(8),
                    "203" => digits(12),
                    "204" => digits(14),
                    "303" => zoned(12),
                    "304" => zoned(14),
                    "610" => digits(6),
                    "602" => digits(4),
                    _ => continue,
                };
                if !fits {
                    failures.push(format!(
                        "{} {} {}: DTM+{}:{value}:{format}",
                        profile.message_type(),
                        profile.release(),
                        af.pid.map_or_else(|| af.name.clone(), |p| p.to_string()),
                        parts[0],
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} skeleton DTM values do not match their format code:\n  {}",
        failures.len(),
        failures.join("\n  ")
    );
}

#[test]
fn the_contact_address_must_fit_its_own_com_channel() {
    use edi_energy::{EdiEnergyMessage as _, MessageType, ReleaseRegistry};
    for (kind, pid) in [(MessageType::Reqote, 35003), (MessageType::Quotes, 15003)] {
        for profile in ReleaseRegistry::global().profiles_for(kind) {
            let wire = String::from_utf8(
                profile
                    .skeleton_interchange(
                        profile.anwendungsfall(pid).unwrap(),
                        &SkeletonParties::default(),
                    )
                    .unwrap(),
            )
            .unwrap();
            let old = "COM+info@example.de:EM";
            assert!(wire.contains(old));
            for (com, sendable) in [
                ("COM+?+4912345:TE", true),
                ("COM+?+4912345:EM", false),
                ("COM+info@example.de:TE", false),
            ] {
                let msg = edi_energy::parse(wire.replace(old, com).as_bytes()).unwrap();
                let report = msg.validate_on_date(profile.valid_from().unwrap()).unwrap();
                assert_eq!(report.is_sendable(), sendable, "{kind} {com}: {report:?}");
            }
        }
    }
}

#[cfg(feature = "utilmd")]
#[test]
fn the_completed_period_uses_the_supplied_message_date_across_the_clock_change() {
    let profile = edi_energy::ReleaseRegistry::global()
        .all_profiles()
        .iter()
        .find(|p| p.anwendungsfall(55613).is_some())
        .unwrap();
    let af = profile.anwendungsfall(55613).unwrap();
    let parties = SkeletonParties::default();
    for (sent, expected) in [
        ("202610242130+00", "202610242200+00"),
        ("202610251230+00", "202610252300+00"),
    ] {
        let mut seed = profile.skeleton(af, &parties);
        seed.iter_mut()
            .find(|s| s.tag == "DTM" && s.component_str(0, 0) == Some("137"))
            .unwrap()
            .elements[0] = edifact::Element::of(&["137", sent, "303"]).into_owned();
        seed.retain(|s| s.tag != "DTM" || s.component_str(0, 0) != Some("Z25"));
        let completed = profile.complete(&seed, af, &parties);
        assert!(completed.iter().any(|s| s.tag == "DTM"
            && s.component_str(0, 0) == Some("Z25")
            && s.component_str(0, 1) == Some(expected)));
    }
}
