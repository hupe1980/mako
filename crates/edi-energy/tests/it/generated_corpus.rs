//! Pair a sendable skeleton with one changed wire component and pin the finding to its AHB place.

use std::collections::{BTreeMap, BTreeSet};

use edi_energy::profile::conditions::{ConditionKind, Expr, Status, StatusKind, Truth};
use edi_energy::profile::structure::{Assigned, Kind, Resolution};
use edi_energy::profile::validate::bars_sending;
use edi_energy::profile::{SkeletonParties, formatbedingung};
use edi_energy::{Platform, Profile, Pruefidentifikator};

#[test]
fn sampled_binding_columns() {
    check_columns(false);
}

#[test]
#[ignore = "the weekly audit covers every binding column"]
fn all_binding_columns() {
    check_columns(true);
}

// UTILMD AHB Strom 2.2 ch. 8.3 p. 81 requires the 55077 start date in SG4 DTM 00020.
#[cfg(feature = "utilmd")]
#[test]
fn the_start_date_mutation_depends_on_its_own_segment_rule() {
    require_segment_rule(55077, "00020", "DTM", "Muss", "AHB-55077-00020-DTM-MISSING");
}

// UTILMD AHB Strom 2.2 ch. 8.1 p. 61, SG4 STS [2061].
#[cfg(feature = "utilmd")]
#[test]
fn the_transaction_status_mutation_depends_on_its_own_segment_rule() {
    require_segment_rule(
        55017,
        "00034",
        "STS",
        "Muss [2061]",
        "AHB-55017-00034-STS-MISSING",
    );
}

#[cfg(feature = "utilmd")]
fn require_segment_rule(number: u32, nr: &str, tag: &str, status: &str, expected: &str) {
    let platform = Platform::with_all_profiles();
    let profile = platform
        .registry()
        .all_profiles()
        .iter()
        .copied()
        .find(|p| p.release().as_str() == "S2.2")
        .unwrap();
    let case = profile.anwendungsfall(number).unwrap();
    let pid = Pruefidentifikator::new(number).unwrap();
    let mut wire = profile.skeleton(case, &SkeletonParties::default());
    let resolution = profile.structure.resolve(&wire);
    let target = resolution
        .assigned
        .iter()
        .position(|a| a.is_some_and(|p| profile.structure.nr(p.node) == Some(nr)))
        .unwrap();
    assert_eq!(wire.remove(target).tag, tag);
    if tag == "DTM" {
        assert!(wire.iter().any(|segment| segment.tag == tag));
    }
    let reports_missing_segment = |p: &edi_energy::profile::Profile| {
        p.validate(&wire, Some(pid))
            .iter()
            .any(|issue| issue.rule_id() == Some(expected) && bars_sending(issue))
    };
    assert!(reports_missing_segment(profile));

    let mut ahb = profile.ahb.clone();
    let column = ahb
        .anwendungsfaelle
        .iter_mut()
        .find(|case| case.pid == Some(number))
        .unwrap();
    let row = column
        .rows
        .iter_mut()
        .find(|row| row.nr.as_deref() == Some(nr))
        .unwrap();
    assert_eq!(row.status, [status]);
    row.status = vec!["Kann".into()];
    let relaxed = edi_energy::profile::Profile::new(profile.mig.clone(), ahb).unwrap();
    assert!(!reports_missing_segment(&relaxed));
}

#[cfg(feature = "utilmd")]
#[test]
fn the_group_mutation_depends_on_its_own_trigger_position() {
    let platform = Platform::with_all_profiles();
    let profile = platform
        .registry()
        .all_profiles()
        .iter()
        .copied()
        .find(|p| p.release().as_str() == "S2.2")
        .unwrap();
    let case = profile.anwendungsfall(55017).unwrap();
    let pid = Pruefidentifikator::new(55017).unwrap();
    let mut wire = profile.skeleton(case, &SkeletonParties::default());
    let resolved = profile.structure.resolve(&wire);
    let group = resolved
        .instances
        .iter()
        .find(|instance| {
            instance
                .node
                .and_then(|n| profile.structure.trigger(n))
                .and_then(|n| profile.structure.nr(n))
                == Some("00008")
        })
        .unwrap();
    wire.drain(group.first..group.last);
    assert!(wire.iter().any(|segment| segment.tag == "NAD"));
    let reports_missing_group = |p: &edi_energy::profile::Profile| {
        p.validate(&wire, Some(pid)).iter().any(|issue| {
            issue.rule_id() == Some("AHB-55017-SG2-00008-MISSING") && bars_sending(issue)
        })
    };
    assert!(reports_missing_group(profile));
    let mut ahb = profile.ahb.clone();
    let column = ahb
        .anwendungsfaelle
        .iter_mut()
        .find(|case| case.pid == Some(55017))
        .unwrap();
    let row = column
        .rows
        .iter_mut()
        .find(|row| row.group.as_deref() == Some("SG2") && row.before.as_deref() == Some("00008"))
        .unwrap();
    assert_eq!(row.status, ["Muss"]);
    row.status = vec!["Kann".into()];
    let relaxed = edi_energy::profile::Profile::new(profile.mig.clone(), ahb).unwrap();
    assert!(!reports_missing_group(&relaxed));
}

#[cfg(feature = "utilmd")]
#[test]
fn field_mutations_depend_on_their_own_requirement_code_and_format() {
    let platform = Platform::with_all_profiles();
    let profile = platform
        .registry()
        .all_profiles()
        .iter()
        .copied()
        .find(|p| p.release().as_str() == "S2.2")
        .unwrap();
    let case = profile.anwendungsfall(55077).unwrap();
    let pid = Pruefidentifikator::new(55077).unwrap();
    let original = profile.skeleton(case, &SkeletonParties::default());
    let resolved = profile.structure.resolve(&original);
    let (_, invalid_time) = super::format_boundaries::witnesses("UB1", 3, 2026, '.');
    for (nr, de, bad, expected) in [
        ("00003", "0051", "", "AHB-55077-00003-UNH-0051-MISSING"),
        ("00003", "0051", "INVALID", "AHB-55077-00003-UNH-0051-CODE"),
        (
            "00020",
            "2380",
            invalid_time.as_str(),
            "FMT-55077-00020-DTM-2380-UB1",
        ),
    ] {
        let (index, place) = resolved
            .assigned
            .iter()
            .enumerate()
            .find_map(|(i, a)| {
                a.filter(|p| profile.structure.nr(p.node) == Some(nr))
                    .map(|p| (i, p))
            })
            .unwrap();
        let Kind::Segment { layout, .. } = &profile.structure.nodes[place.node].kind else {
            unreachable!()
        };
        let (ei, ci, _) = profile.structure.layouts[*layout].locate(de, 0).unwrap();
        let mut wire = original.clone();
        wire[index].elements[ei].components[ci].0 = bad.to_owned().into();
        let mut ahb = profile.ahb.clone();
        let column = ahb
            .anwendungsfaelle
            .iter_mut()
            .find(|c| c.pid == Some(55077))
            .unwrap();
        let operand = &mut column
            .elements
            .iter_mut()
            .find(|el| el.nr == nr && el.de == de)
            .unwrap()
            .operands[0];
        // Relax just one constraint. A separate MIG finding cannot satisfy the control.
        if bad.is_empty() {
            operand.operand = "K".into();
        } else if operand.code.is_some() {
            // An uncoded operand inherits the MIG code list. Admit the
            // replacement explicitly to isolate the AHB membership check.
            operand.code = Some(bad.into());
        } else {
            operand.operand = "X".into();
        }
        let relaxed = edi_energy::profile::Profile::new(profile.mig.clone(), ahb).unwrap();
        for (candidate, should_block) in [(profile, true), (&relaxed, false)] {
            let findings = candidate.validate(&wire, Some(pid));
            assert_eq!(
                findings
                    .iter()
                    .any(|issue| issue.rule_id() == Some(expected) && bars_sending(issue)),
                should_block,
                "{expected}: {findings:?}"
            );
        }
    }
}

fn conjunction(expr: &Expr) -> bool {
    match expr {
        Expr::Cond(_) => true,
        Expr::And(terms) | Expr::Then(terms) => terms.iter().all(conjunction),
        Expr::Or(_) | Expr::Xor(_) => false,
    }
}

fn mutations(
    rule: &edi_energy::profile::model::ElementRule,
    prefix: &str,
    conditions: &BTreeMap<String, String>,
    bgm: Option<&str>,
    transaction: bool,
) -> Vec<(usize, String, String)> {
    let mut cases = Vec::new();
    // A code outside a closed column is forbidden even when none of its
    // alternatives is unconditional. The code survives no choice of predicate.
    if !rule.operands.is_empty() && rule.operands.iter().all(|op| op.code.is_some()) {
        cases.push((1, "INVALID".to_owned(), format!("AHB-{prefix}-CODE")));
    }
    for operand in &rule.operands {
        let Some(status) = Status::parse(&operand.operand) else {
            continue;
        };
        if !matches!(
            status.kind,
            StatusKind::X | StatusKind::M | StatusKind::Muss
        ) {
            continue;
        }
        // A coded Paket limits repetitions and does not by itself demand the field.
        if status.expr.as_ref().is_none_or(|expr| {
            (operand.code.is_none() || expr.pakete().is_empty())
                && requirement_class(conditions, expr, bgm, transaction).is_some()
        }) {
            cases.push((0, String::new(), format!("AHB-{prefix}-MISSING")));
        }
        let Some(expr) = &status.expr else { continue };
        let formats: Vec<_> = expr
            .cited()
            .into_iter()
            .filter(|id| {
                matches!(
                    ConditionKind::of(id),
                    ConditionKind::Format | ConditionKind::Zeitpunkt
                )
            })
            .collect();
        if operand.code.is_some()
            || !conjunction(expr)
            || requirement_class(conditions, expr, bgm, transaction).is_none()
        {
            continue;
        }
        for id in formats {
            if !formatbedingung::is_registered(id) || id == "941" {
                continue;
            }
            // The first wire occurrence has ordinal one, so zero never
            // matches, including when a previous occurrence is missing.
            let bad = if id == "911" {
                "0".to_owned()
            } else {
                super::format_boundaries::witnesses(id, 3, 2026, '.').1
            };
            cases.push((2, bad, format!("FMT-{prefix}-{id}")));
        }
    }
    cases
}

fn record_field_exclusions(
    rule: &edi_energy::profile::ElementRule,
    prefix: &str,
    candidates: &[(usize, String, String)],
    exclusions: &mut BTreeMap<&'static str, BTreeSet<String>>,
) {
    // A code mutation cannot stand in for the missing-value or
    // format check on the same field.
    let statuses = rule
        .operands
        .iter()
        .filter_map(|op| Status::parse(&op.operand))
        .filter(|status| status.kind.is_receiver_checkable())
        .collect::<Vec<_>>();
    if !candidates.iter().any(|(kind, _, _)| *kind == 0) {
        let reason = if statuses.is_empty() {
            "no receiver obligation"
        } else {
            "missing value depends on an unproven predicate or package"
        };
        exclusions
            .entry(reason)
            .or_default()
            .insert(format!("AHB-{prefix}-MISSING#{}", rule.occurrence));
    }
    for status in statuses {
        let Some(expr) = status.expr else { continue };
        for id in expr.cited().into_iter().filter(|id| {
            matches!(
                ConditionKind::of(id),
                ConditionKind::Format | ConditionKind::Zeitpunkt
            )
        }) {
            let expected = format!("FMT-{prefix}-{id}");
            if !candidates.iter().any(|(_, _, rule)| rule == &expected) {
                let reason = if !formatbedingung::is_registered(id) {
                    "format lacks a registered evaluator"
                } else if rule.de == "3148"
                    && matches!(id, "939" | "940")
                    && candidates.iter().any(|(kind, _, _)| *kind == 2)
                {
                    "other contact channel in this COM"
                } else if rule.operands.iter().all(|op| op.code.is_some()) {
                    "changing the value also changes the code selecting its format"
                } else {
                    "format branch has no independent witness"
                };
                exclusions
                    .entry(reason)
                    .or_default()
                    .insert(format!("{expected}#{}", rule.occurrence));
            }
        }
    }
}

fn check_columns(all: bool) {
    let platform = Platform::with_all_profiles();
    let minimum: BTreeMap<String, [usize; 14]> =
        serde_json::from_str(include_str!("mutation_coverage.json")).unwrap();
    let mut totals = [0; 14];
    for &published in platform.registry().all_profiles() {
        let before = totals;
        let mut control = Profile::new(published.mig.clone(), published.ahb.clone()).unwrap();
        for (column, case) in published.anwendungsfaelle().iter().enumerate() {
            if !all
                && case.pid.is_some_and(|number| {
                    number % 23 != 1 && !matches!(number, 19102 | 55002 | 55017 | 55018)
                })
            {
                continue;
            }
            // A mutation can make a neighbouring named column fit better. Exercise each
            // published column in isolation; the skeleton suite also validates them together.
            let counts = if case.pid.is_none() {
                let mut ahb = published.ahb.clone();
                ahb.anwendungsfaelle = vec![case.clone()];
                let profile = Profile::new(published.mig.clone(), ahb.clone()).unwrap();
                let mut named = Profile::new(published.mig.clone(), ahb).unwrap();
                check_case(&profile, &mut named, 0, all)
            } else {
                check_case(published, &mut control, column, all)
            };
            for (total, count) in totals.iter_mut().zip(counts) {
                *total += count;
            }
        }
        let edition = std::array::from_fn::<_, 14, _>(|i| totals[i] - before[i]);
        let key = format!(
            "{} {} AHB {}",
            published.message_type(),
            published.release(),
            published.ahb_version()
        );
        eprintln!("Edition {key} by mutation class {edition:?}");
        if all {
            let floor = minimum
                .get(&key)
                .unwrap_or_else(|| panic!("missing mutation coverage for {key}"));
            // A new code case must not hide a lost format witness. Index 9
            // counts rejected deletions and can only decrease.
            for (class, (&actual, &previous)) in edition.iter().zip(floor).enumerate() {
                let holds = if class == 9 {
                    actual <= previous
                } else {
                    actual >= previous
                };
                assert!(
                    holds,
                    "{key} class {class}: expected {previous}, got {actual}"
                );
            }
        }
    }
    #[cfg(all(feature = "utilmd", feature = "invoic"))]
    assert!(totals[..5].iter().all(|count| *count > 0), "{totals:?}");
    #[cfg(feature = "ordrsp")]
    assert!(totals[5] > 0, "missing a BGM-dependent segment mutation");
    #[cfg(feature = "utilmd")]
    assert!(totals[6] > 0, "missing a BGM-dependent group mutation");
    #[cfg(feature = "utilmd")]
    assert!(
        totals[7] > 0 && totals[8] > 0,
        "missing per-transaction coverage: {totals:?}"
    );
    #[cfg(all(feature = "mscons", feature = "partin"))]
    if all {
        assert!(
            totals[10..].iter().all(|count| *count > 0),
            "missing compound or annotation-only coverage: {totals:?}"
        );
    }
    eprintln!(
        "Mutations by class (required field, code, format, required segment, required group, BGM-dependent segment, BGM-dependent group, per-transaction segment, per-transaction group, rejected segment candidates, compound segment, compound group, annotation-only segment, annotation-only group): {totals:?}"
    );
}

// Read the printed predicate independently of the validator. A parenthesised
// German label describes the BGM code and does not change its value.
fn printed_bgm(text: &str) -> Option<&str> {
    let value = text.strip_prefix("Wenn BGM+")?;
    let value = value
        .strip_suffix('.')
        .unwrap_or(value)
        .strip_suffix(" vorhanden")?;
    let code = match value.split_once(" (") {
        Some((code, label)) if label.ends_with(')') && !label[..label.len() - 1].contains(')') => {
            code
        }
        _ => value,
    };
    (!code.is_empty() && code.bytes().all(|c| c.is_ascii_alphanumeric())).then_some(code)
}

// Exercise a complete predicate only when the independent witness decides it.
// In particular an unresolved conjunct cannot be discarded as an annotation.
fn additional_requirement(
    conditions: &BTreeMap<String, String>,
    statuses: &[String],
    bgm: Option<&str>,
    transaction: bool,
) -> Option<usize> {
    statuses.iter().find_map(|value| {
        let status = Status::parse(value)?;
        if status.kind != StatusKind::Muss {
            return None;
        }
        requirement_class(conditions, &status.expr?, bgm, transaction)
    })
}

fn requirement_class(
    conditions: &BTreeMap<String, String>,
    expr: &Expr,
    bgm: Option<&str>,
    transaction: bool,
) -> Option<usize> {
    // UTILMD AHB Strom 2.2 ch. 8.1 pp. 61–62.
    const PER_TRANSACTION: &str =
        "Segment bzw. Segmentgruppe ist genau einmal je SG4 IDE (Vorgang) anzugeben";
    let mut document = false;
    let mut per_transaction = false;
    let result = expr
        .eval(&mut |id| {
            let text = conditions.get(id).map(String::as_str);
            Ok(match ConditionKind::of(id) {
                ConditionKind::Hinweis | ConditionKind::Zeitpunkt | ConditionKind::Format => {
                    Truth::Neutral
                }
                // PARTIN AHB 1.1 ch. 5.1 p. 11. [494] constrains the
                // timestamp itself and leaves [931] independently testable.
                ConditionKind::Voraussetzung if id == "494" && text.is_some_and(|s|
                    s.trim_end_matches('.') == "Das hier genannte Datum muss der Zeitpunkt sein, zu dem das Dokument erstellt wurde, oder ein Zeitpunkt, der davor liegt"
                ) => Truth::Neutral,
                ConditionKind::Voraussetzung => match (text.and_then(printed_bgm), bgm) {
                    (Some(code), Some(actual)) => {
                        document = true;
                        if code == actual {
                            Truth::True
                        } else {
                            Truth::False
                        }
                    }
                    _ => Truth::Unknown,
                },
                ConditionKind::Wiederholbarkeit if transaction && text == Some(PER_TRANSACTION) => {
                    per_transaction = true;
                    Truth::Neutral
                }
                _ => Truth::Unknown,
            })
        })
        .ok()?;
    if !matches!(result, Truth::True | Truth::Neutral) {
        return None;
    }
    Some(if expr.cited().len() > 1 {
        10
    } else if document {
        5
    } else if per_transaction {
        7
    } else {
        12
    })
}

#[test]
fn compound_requirements_preserve_unknown_prerequisites_and_annotations() {
    let conditions = BTreeMap::from([
        ("10".into(), "Wenn BGM+Z01 (Anfrage) vorhanden.".into()),
        ("11".into(), "Wenn BGM+Z02 vorhanden".into()),
        (
            "12".into(),
            "Wenn BGM+Z01 vorhanden und weiteres Merkmal vorhanden".into(),
        ),
    ]);
    let classify =
        |value: &str| additional_requirement(&conditions, &[value.into()], Some("Z01"), false);
    assert_eq!(classify("Muss [10] ∧ [11]"), None);
    assert_eq!(classify("Muss [10] ∧ [12]"), None);
    assert_eq!(classify("Muss [10] ∧ [13]"), None);
    assert_eq!(classify("Muss [10] ∨ [11]"), Some(10));
    assert_eq!(classify("Muss [10] ⊻ [11]"), Some(10));
    assert_eq!(classify("Muss [10] ∧ [501]"), Some(10));
    assert_eq!(classify("Muss [501]"), Some(12));
    assert_eq!(classify("Soll [10]"), None);
}

// The original wire index distinguishes equal values. Group leaders anchor each
// ancestor to the original wire even when the resolver reuses instance numbers.
fn preserves_survivors<T: Eq>(
    original: &[T],
    before: &Resolution,
    target: Assigned,
    retained: &[usize],
    changed: &[T],
    after: &Resolution,
) -> bool {
    if original.len() != before.assigned.len()
        || retained.len() >= original.len()
        || retained.len() != changed.len()
        || changed.len() != after.assigned.len()
        || before.instances.len() != after.instances.len()
        || !before.unresolved.is_empty()
        || !after.unresolved.is_empty()
    {
        return false;
    }
    // Instances are in wire order. Equal nodes, parent links and original
    // leader indices establish the entire ancestry and repetition by induction.
    for (old, new) in before.instances.iter().zip(&after.instances) {
        if old.node != new.node
            || old.parent != new.parent
            || (old.node.is_some() && retained.get(new.first) != Some(&old.first))
        {
            return false;
        }
    }
    let mut next = 0;
    for (i, assignment) in before.assigned.iter().enumerate() {
        let Some(old) = assignment else { return false };
        if (old.node, old.instance) == (target.node, target.instance) {
            continue;
        }
        if retained.get(next) != Some(&i)
            || original[i] != changed[next]
            || !after.assigned[next].is_some_and(|new| {
                (new.node, new.instance, new.occurrence) == (old.node, old.instance, old.occurrence)
            })
        {
            return false;
        }
        next += 1;
    }
    next == changed.len()
}

#[test]
fn repeated_values_keep_their_original_positions_and_ancestors() {
    use edi_energy::profile::structure::Instance;
    let group = |node, parent, first, last| Instance {
        node,
        parent,
        first,
        last,
        children: vec![],
        segments: vec![],
    };
    let segment = |node, instance, occurrence| {
        Some(Assigned {
            node,
            instance,
            occurrence,
        })
    };
    for nested in [false, true] {
        let (p, q) = if nested { (2, 4) } else { (1, 2) };
        let groups = |split, end| {
            let mut list = vec![group(None, None, 0, end)];
            for (start, stop) in [(0, split), (split, end)] {
                if nested {
                    list.push(group(Some(8), Some(0), start, stop));
                }
                let parent = if nested { list.len() - 1 } else { 0 };
                list.push(group(Some(9), Some(parent), start, stop));
            }
            list
        };
        let original = ["P", "x", "x", "x", "Q", "x", "x"];
        let before = Resolution {
            instances: groups(4, 7),
            unresolved: vec![],
            assigned: vec![
                segment(0, p, 0),
                segment(1, p, 0),
                segment(2, p, 0),
                segment(1, p, 1),
                segment(0, q, 0),
                segment(1, q, 0),
                segment(2, q, 0),
            ],
        };
        let mut after = Resolution {
            instances: groups(2, 5),
            unresolved: vec![],
            assigned: vec![
                segment(0, p, 0),
                segment(2, p, 0),
                segment(0, q, 0),
                segment(1, q, 0),
                segment(2, q, 0),
            ],
        };
        let check = |indices: &[usize], result: &Resolution| {
            let changed: Vec<_> = indices.iter().map(|&i| original[i]).collect();
            preserves_survivors(
                &original,
                &before,
                before.assigned[1].unwrap(),
                indices,
                &changed,
                result,
            )
        };
        let survivors = [0, 2, 4, 5, 6];
        assert!(check(&survivors, &after));
        assert!(!preserves_survivors(
            &original,
            &before,
            before.assigned[1].unwrap(),
            &survivors,
            &["P", "changed", "Q", "x", "x"],
            &after,
        ));
        assert!(!check(&[0, 2, 3, 4, 5, 6], &after));
        assert!(!check(&[0, 4, 5, 6], &after));
        assert!(!check(&[0, 1, 2, 3, 4, 6], &after));
        assert!(!check(&[0, 5, 4, 2, 6], &after));
        assert!(!check(&[0, 1, 4, 5, 6], &after));
        after.assigned[1] = segment(2, q, 0);
        assert!(!check(&survivors, &after));
        after.assigned[1] = segment(2, p, 0);
        after.instances[q].parent = Some(p);
        assert!(!check(&survivors, &after));
    }
}

fn same_owners(before: &Resolution, after: &Resolution) -> bool {
    let owner = |a: &Option<Assigned>| a.map(|p| (p.node, p.instance, p.occurrence));
    let group = |i: &edi_energy::profile::structure::Instance| (i.node, i.parent, i.first, i.last);
    before.unresolved.is_empty()
        && after.unresolved.is_empty()
        && before
            .assigned
            .iter()
            .map(owner)
            .eq(after.assigned.iter().map(owner))
        && before
            .instances
            .iter()
            .map(group)
            .eq(after.instances.iter().map(group))
}

// Keep the MIG, PID index and all other AHB places intact. Reusing the
// compiled structure makes an independent control feasible for every mutant.
fn without_requirement(
    control: &mut Profile,
    wire: &[edifact::Segment<'_>],
    pid: Option<Pruefidentifikator>,
    nr: &str,
    group: Option<&str>,
) -> Vec<edifact::ValidationIssue> {
    let col = control
        .ahb
        .anwendungsfaelle
        .iter()
        .position(|c| c.pid == pid.map(Pruefidentifikator::as_u32))
        .unwrap();
    let rows = &mut control.ahb.anwendungsfaelle[col].rows;
    let row = group
        .and_then(|g| {
            rows.iter()
                .position(|r| r.group.as_deref() == Some(g) && r.before.as_deref() == Some(nr))
        })
        .or_else(|| rows.iter().position(|r| r.nr.as_deref() == Some(nr)))
        .unwrap();
    let original = std::mem::replace(&mut rows[row].status, vec!["Kann".into()]);
    let findings = control.validate(wire, pid);
    control.ahb.anwendungsfaelle[col].rows[row].status = original;
    findings
}

fn check_case(profile: &Profile, control: &mut Profile, col: usize, all: bool) -> [usize; 14] {
    let case = &profile.anwendungsfaelle()[col];
    let pid = case
        .pid
        .map(|number| Pruefidentifikator::new(number).unwrap());
    let number = case
        .pid
        .map_or_else(|| "col1".to_owned(), |p| p.to_string());
    let mut wire = profile.skeleton(case, &SkeletonParties::default());
    let issues = profile.validate(&wire, pid);
    assert!(
        !issues.iter().any(bars_sending),
        "{} {} {}: {issues:?}",
        profile.message_type(),
        profile.release(),
        case.name
    );
    let document_code = wire
        .iter()
        .find(|seg| seg.tag == "BGM")
        .and_then(|seg| seg.component_str(0, 0))
        .map(str::to_owned);
    let resolved = profile.structure.resolve(&wire);
    let mut counts = [0; 14];
    let mut covered_rules = BTreeSet::new();
    // Keep ownership changes separate from absent or undecided prerequisites.
    let mut exclusions = BTreeMap::<_, BTreeSet<String>>::new();
    let mut present = BTreeSet::new();
    let mut stable_discriminators = 0;
    let transaction = |parent| {
        resolved
            .enclosing(&profile.structure, parent, "SG4")
            .is_some_and(|i| wire[resolved.instances[i].first].tag == "IDE")
    };
    let in_transaction: Vec<_> = (0..resolved.instances.len()).map(transaction).collect();
    let mut tested_groups = BTreeSet::new();
    for instance in &resolved.instances {
        let (Some(node), Some(parent)) = (instance.node, instance.parent) else {
            continue;
        };
        let Some(group) = profile.structure.group(node) else {
            continue;
        };
        let Some(nr) = profile
            .structure
            .trigger(node)
            .and_then(|trigger| profile.structure.nr(trigger))
        else {
            continue;
        };
        let statuses = case
            .group_status(group, nr)
            .or_else(|| case.segment_status(nr));
        let Some(statuses) = statuses else { continue };
        let kind = if statuses.iter().any(|status| status == "Muss") {
            4
        } else if let Some(kind) = additional_requirement(
            &profile.ahb.conditions,
            statuses,
            document_code.as_deref(),
            in_transaction[parent],
        ) {
            kind + 1
        } else {
            exclusions
                .entry("no independently established group obligation")
                .or_default()
                .insert(format!("{group}-{nr}"));
            continue;
        };
        if (!all && counts[kind] != 0) || !tested_groups.insert((parent, node)) {
            continue;
        }
        let mut changed = wire.clone();
        // The requirement belongs to one parent. Remove all its occurrences of this
        // group while preserving other groups, including any with the same trigger tag.
        for sibling in resolved.instances[parent].children.iter().rev() {
            let sibling = &resolved.instances[*sibling];
            if sibling.node == Some(node) {
                changed.drain(sibling.first..sibling.last);
            }
        }
        let expected = format!("AHB-{number}-{group}-{nr}-MISSING");
        let parent_repetition = resolved.instances[..parent]
            .iter()
            .filter(|instance| instance.node == resolved.instances[parent].node)
            .count()
            .to_string();
        let matches = |issue: &edifact::ValidationIssue| {
            issue.rule_id() == Some(&expected)
                && bars_sending(issue)
                && issue.context_get("parent_repetition").unwrap_or("0") == parent_repetition
        };
        let issues = profile.validate(&changed, pid);
        assert!(
            issues.iter().any(matches),
            "{} {} expected {expected} in parent {parent_repetition}: {issues:?}",
            profile.message_type(),
            profile.release()
        );
        assert!(
            !without_requirement(control, &changed, pid, nr, Some(group))
                .iter()
                .any(matches),
            "{expected} survives disabling its requirement"
        );
        covered_rules.insert(expected);
        counts[kind] += 1;
    }
    let mut tested = BTreeSet::new();
    for (index, assigned) in resolved.assigned.iter().enumerate() {
        let Some(place) = assigned else { continue };
        let Kind::Segment {
            nr,
            tag,
            layout,
            discriminators,
        } = &profile.structure.nodes[place.node].kind
        else {
            continue;
        };
        present.insert(nr.as_str());
        // Removing the group leader measures a missing group instead of a missing segment.
        let segment_class = case.segment_status(nr).and_then(|statuses| {
            if statuses.iter().any(|status| status == "Muss") {
                return Some(3);
            }
            let bgm = if tag == "BGM" {
                None
            } else {
                document_code.as_deref()
            };
            additional_requirement(
                &profile.ahb.conditions,
                statuses,
                bgm,
                in_transaction[place.instance],
            )
        });
        let leader = place.instance != 0 && resolved.instances[place.instance].first == index;
        if leader && segment_class.is_some() {
            exclusions
                .entry("equivalent to group removal")
                .or_default()
                .insert(format!("{nr}-{tag}"));
        } else if segment_class.is_none() && case.segment_status(nr).is_some() {
            exclusions
                .entry("no independently established segment obligation")
                .or_default()
                .insert(format!("{nr}-{tag}"));
        }
        if let Some(kind) = segment_class
            && (all || counts[kind] == 0)
            && place.occurrence == 0
            && !leader
        {
            let location = |a: &Option<Assigned>| a.map(|p| (p.node, p.instance));
            let retained: Vec<_> = resolved
                .assigned
                .iter()
                .enumerate()
                .filter_map(|(i, a)| {
                    (location(a) != Some((place.node, place.instance))).then_some(i)
                })
                .collect();
            let changed: Vec<_> = retained.iter().map(|&i| wire[i].clone()).collect();
            let after = profile.structure.resolve(&changed);
            if preserves_survivors(&wire, &resolved, *place, &retained, &changed, &after) {
                let expected = format!("AHB-{number}-{nr}-{tag}-MISSING");
                let parent = &resolved.instances[place.instance];
                let repetition = resolved.instances[..place.instance]
                    .iter()
                    .filter(|instance| instance.node == parent.node)
                    .count()
                    .to_string();
                let matches = |issue: &edifact::ValidationIssue| {
                    issue.rule_id() == Some(&expected)
                        && bars_sending(issue)
                        && issue.context_get("parent_repetition").unwrap_or("0") == repetition
                };
                let issues = profile.validate(&changed, pid);
                assert!(
                    issues.iter().any(matches),
                    "{} {} expected {expected} in parent {repetition}: {issues:?}",
                    profile.message_type(),
                    profile.release()
                );
                assert!(
                    !without_requirement(control, &changed, pid, nr, None)
                        .iter()
                        .any(matches),
                    "{expected} survives disabling its requirement"
                );
                covered_rules.insert(expected);
                counts[kind] += 1;
            } else {
                counts[9] += 1;
                if all {
                    eprintln!(
                        "{} {} {number} {nr} {tag} in parent instance {}: deletion reassigns a surviving segment",
                        profile.message_type(),
                        profile.release(),
                        place.instance
                    );
                }
            }
        }
        for (field, rule) in case
            .elements
            .iter()
            .enumerate()
            .filter(|(_, r)| r.nr == *nr)
        {
            let name = || format!("{nr}-{tag}-{}#{}", rule.de, rule.occurrence);
            let Some((ei, ci, _)) =
                profile.structure.layouts[*layout].locate(&rule.de, rule.occurrence)
            else {
                exclusions
                    .entry("no MIG component")
                    .or_default()
                    .insert(name());
                continue;
            };
            let discriminator = discriminators
                .iter()
                .any(|d| (d.element, d.component) == (ei, ci));
            if wire[index].component_str(ei, ci).is_none_or(str::is_empty) {
                exclusions
                    .entry("empty component in witness")
                    .or_default()
                    .insert(name());
                continue;
            }
            let de = &rule.de;
            let prefix = format!("{number}-{nr}-{tag}-{de}");
            let mut candidates = mutations(
                rule,
                &prefix,
                &profile.ahb.conditions,
                document_code.as_deref(),
                in_transaction[place.instance],
            );
            if tag == "COM" && de == "3148" {
                let contact = match wire[index].component_str(0, 1) {
                    Some("EM") => Some("939"),
                    Some("TE" | "FX" | "AJ" | "AL") => Some("940"),
                    _ => None,
                };
                if let Some(id) = contact
                    && rule.operands.iter().any(|op| {
                        Status::parse(&op.operand).is_some_and(|status| {
                            status.kind.is_receiver_checkable()
                                && status.expr.is_some_and(|expr| expr.cited().contains(&id))
                        })
                    })
                {
                    let bad = super::format_boundaries::witnesses(id, 3, 2026, '.').1;
                    candidates.push((2, bad, format!("FMT-{prefix}-{id}")));
                    candidates.push((0, String::new(), format!("AHB-{prefix}-MISSING")));
                }
            }
            // PRICAT AHB 2.0f ch. 5.1 p. 11 and 2.1 ch. 4.1 p. 10.
            if tag == "LIN" && de == "7140" && matches!(case.pid, Some(27001 | 27002)) {
                let article = match (
                    case.pid,
                    document_code.as_deref(),
                    wire[index].component_str(ei, ci + 1),
                ) {
                    (Some(27001), _, Some("Z01")) | (Some(27002), Some("Z32"), Some("Z01")) => {
                        "941"
                    }
                    (Some(27002), Some("Z32"), Some("Z09")) => "942",
                    (Some(27002), Some("Z77" | "Z94"), Some("Z09")) => "959",
                    _ => panic!("unclassified PRICAT article for {prefix}"),
                };
                candidates.push((2, "INVALID".to_owned(), format!("FMT-{prefix}-{article}")));
                candidates.push((0, String::new(), format!("AHB-{prefix}-MISSING")));
            }
            if all {
                record_field_exclusions(rule, &prefix, &candidates, &mut exclusions);
            }
            for (kind, replacement, expected) in candidates {
                if (!all && counts[kind] != 0) || !tested.insert((index, ei, ci, expected.clone()))
                {
                    continue;
                }
                let before = std::mem::replace(
                    &mut wire[index].elements[ei].components[ci].0,
                    replacement.into(),
                );
                // Some qualifiers discriminate only between optional siblings.
                // Keep the mutation if every segment retains its original owner.
                if discriminator && !same_owners(&resolved, &profile.structure.resolve(&wire)) {
                    wire[index].elements[ei].components[ci].0 = before;
                    exclusions
                        .entry("discriminator mutation changes ownership")
                        .or_default()
                        .insert(format!("{expected}#{}", rule.occurrence));
                    continue;
                }
                let matches = |issue: &edifact::ValidationIssue| {
                    issue.rule_id() == Some(&expected)
                        && issue.segment_position().map(|n| n as usize) == Some(index + 1)
                        && issue.element_index().map(usize::from) == Some(ei)
                        && issue.component_index().map(usize::from) == Some(ci)
                        && bars_sending(issue)
                };
                let issues = profile.validate(&wire, pid);
                assert!(
                    issues.iter().any(matches),
                    "{} {} segment {} expected {expected}: {issues:?}",
                    profile.message_type(),
                    profile.release(),
                    index + 1
                );
                // PRICAT derives LIN 7140/7143 from the article format even
                // with a permissive operand. Disable the exact field occurrence
                // so its other sources of enforcement are disabled too.
                let original = control.ahb.anwendungsfaelle[col].elements.remove(field);
                assert!(
                    !control.validate(&wire, pid).iter().any(matches),
                    "{expected} survives disabling its field constraint"
                );
                control.ahb.anwendungsfaelle[col]
                    .elements
                    .insert(field, original);
                covered_rules.insert(format!("{expected}#{}", rule.occurrence));
                wire[index].elements[ei].components[ci].0 = before;
                stable_discriminators += usize::from(discriminator);
                counts[kind] += 1;
            }
        }
    }
    for row in &case.rows {
        if let Some(nr) = row.nr.as_ref().or(row.before.as_ref())
            && !present.contains(nr.as_str())
        {
            exclusions
                .entry("position absent from witness")
                .or_default()
                .insert(format!(
                    "{}-{nr}",
                    row.group.as_deref().unwrap_or("segment")
                ));
        }
    }
    for field in &case.elements {
        if !present.contains(field.nr.as_str()) {
            exclusions
                .entry("position absent from witness")
                .or_default()
                .insert(format!("{}-{}#{}", field.nr, field.de, field.occurrence));
        }
    }
    if all && profile.release().as_str() == "S2.2" && case.pid == Some(55017) {
        assert!(
            stable_discriminators >= 16,
            "lost ownership-preserving discriminator cases"
        );
    }
    let edition = format!(
        "{} {} AHB {}",
        profile.message_type(),
        profile.release(),
        profile.ahb_version()
    );
    if all && stable_discriminators > 0 {
        eprintln!(
            "{edition} {number} {} preserved ownership for {stable_discriminators} discriminator mutations",
            case.name
        );
    }
    for (reason, places) in exclusions {
        eprintln!(
            "{edition} {number} {} excluded ({reason}): {}",
            case.name,
            places.into_iter().collect::<Vec<_>>().join(" ")
        );
    }
    assert!(
        counts[0] > 0 && counts[1] > 0,
        "{} {number}",
        profile.release()
    );
    eprintln!(
        "{edition} {number} {}: {}",
        case.name,
        covered_rules.into_iter().collect::<Vec<_>>().join(" ")
    );
    counts
}

// PARTIN AHB 1.1 ch. 5.1 p. 16, [6] and [8] select the channel in this COM.
#[cfg(feature = "partin")]
#[test]
fn partin_checks_each_contact_against_its_own_channel() {
    let platform = Platform::with_all_profiles();
    let profile = platform
        .registry()
        .all_profiles()
        .iter()
        .copied()
        .find(|p| p.ahb_version() == "1.1" && p.anwendungsfall(37000).is_some())
        .unwrap();
    let case = profile.anwendungsfall(37000).unwrap();
    let pid = Pruefidentifikator::new(37000).unwrap();
    let original = profile.skeleton(case, &SkeletonParties::default());
    let resolved = profile.structure.resolve(&original);
    assert!(
        !profile
            .validate(&original, Some(pid))
            .iter()
            .any(bars_sending)
    );
    for (channel, wrong, format) in [("EM", "+49123", "939"), ("TE", "a@b.de", "940")] {
        let index = resolved
            .assigned
            .iter()
            .enumerate()
            .position(|(i, a)| {
                a.is_some_and(|p| profile.structure.nr(p.node) == Some("00023"))
                    && original[i].component_str(0, 1) == Some(channel)
            })
            .unwrap();
        for (replacement, expected) in [
            (wrong, format!("FMT-37000-00023-COM-3148-{format}")),
            ("", "AHB-37000-00023-COM-3148-MISSING".to_owned()),
        ] {
            let mut wire = original.clone();
            wire[index].elements[0].components[0].0 = replacement.to_owned().into();
            assert!(
                profile.validate(&wire, Some(pid)).iter().any(|issue| {
                    issue.rule_id() == Some(&expected)
                        && bars_sending(issue)
                        && issue.segment_position().map(|pos| pos as usize) == Some(index + 1)
                }),
                "missing {expected} for {channel}"
            );
        }
    }
}
