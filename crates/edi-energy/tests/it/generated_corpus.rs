//! Pair a sendable skeleton with one changed wire component and pin the finding to its AHB place.

use std::collections::BTreeSet;

use edi_energy::profile::structure::Kind;
use edi_energy::profile::validate::bars_sending;
use edi_energy::profile::{SkeletonParties, formatbedingung};
use edi_energy::{Platform, Pruefidentifikator};

#[test]
fn sampled_binding_columns() {
    check_columns(false);
}

#[test]
#[ignore = "the weekly audit covers every binding column"]
fn all_binding_columns() {
    check_columns(true);
}

fn mutations(
    rule: &edi_energy::profile::model::ElementRule,
    prefix: &str,
) -> Vec<(usize, String, String)> {
    let mut cases = Vec::new();
    if rule.operands.iter().any(|op| op.operand == "X") {
        cases.push((0, String::new(), format!("AHB-{prefix}-MISSING")));
        if rule.operands.iter().all(|op| op.code.is_some()) {
            cases.push((1, "INVALID".to_owned(), format!("AHB-{prefix}-CODE")));
        }
    }
    for operand in rule.operands.iter().filter(|op| op.code.is_none()) {
        let Some(id) = operand
            .operand
            .strip_prefix("X [")
            .and_then(|s| s.strip_suffix(']'))
        else {
            continue;
        };
        if formatbedingung::is_registered(id) && !matches!(id, "911" | "941") {
            // A format constraint limits the admitted value. The X still requires a value.
            cases.push((0, String::new(), format!("AHB-{prefix}-MISSING")));
            let (_, bad) = super::format_boundaries::witnesses(id, 3, 2026, '.');
            cases.push((2, bad, format!("FMT-{prefix}-{id}")));
        }
    }
    cases
}

fn check_columns(all: bool) {
    let platform = Platform::with_all_profiles();
    let mut totals = [0; 6];
    for &published in platform.registry().all_profiles() {
        for case in published.anwendungsfaelle() {
            if !all
                && case
                    .pid
                    .is_some_and(|number| number % 23 != 1 && number != 19102)
            {
                continue;
            }
            // A mutation can make a neighbouring named column fit better. Exercise each
            // published column in isolation; the skeleton suite also validates them together.
            let isolated = case.pid.is_none().then(|| {
                let mut ahb = published.ahb.clone();
                ahb.anwendungsfaelle = vec![case.clone()];
                edi_energy::profile::Profile::new(published.mig.clone(), ahb).unwrap()
            });
            let profile = isolated.as_ref().unwrap_or(published);
            let case = isolated.as_ref().map_or(case, |p| &p.anwendungsfaelle()[0]);
            let counts = check_case(profile, case, all);
            for (total, count) in totals.iter_mut().zip(counts) {
                *total += count;
            }
        }
    }
    #[cfg(all(feature = "utilmd", feature = "invoic"))]
    assert!(totals[..5].iter().all(|count| *count > 0), "{totals:?}");
    #[cfg(feature = "ordrsp")]
    assert!(totals[5] > 0, "missing a BGM-dependent segment mutation");
    eprintln!(
        "Mutations by class (required field, code, format, required segment, required group, BGM-dependent segment): {totals:?}"
    );
}

fn check_case(
    profile: &edi_energy::profile::Profile,
    case: &edi_energy::profile::Anwendungsfall,
    all: bool,
) -> [usize; 6] {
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
    let mut counts = [0; 6];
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
        if !statuses.is_some_and(|s| s.iter().any(|status| status == "Muss"))
            || resolved.group_count(parent, node) != 1
            || wire
                .iter()
                .filter(|s| s.tag == wire[instance.first].tag)
                .count()
                != 1
        {
            continue;
        }
        let mut changed = wire.clone();
        changed.drain(instance.first..instance.last);
        let expected = format!("AHB-{number}-{group}-{nr}-MISSING");
        let issues = profile.validate(&changed, pid);
        assert!(
            issues
                .iter()
                .any(|issue| issue.rule_id() == Some(&expected) && bars_sending(issue)),
            "{} {} expected {expected}: {issues:?}",
            profile.message_type(),
            profile.release()
        );
        counts[4] += 1;
        if !all {
            break;
        }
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
        // A group leader also selects its group; dropping it changes both places.
        // A repeated tag could instead be assigned here when this occurrence disappears.
        let segment_class = case.segment_status(nr).and_then(|statuses| {
            if statuses.iter().any(|status| status == "Muss") {
                return Some(3);
            }
            // Read the published predicate independently of the validator under test.
            let [status] = statuses else { return None };
            let condition = status.strip_prefix("Muss [")?.strip_suffix(']')?;
            let printed = profile.ahb.conditions.get(condition)?;
            let code = printed
                .strip_prefix("Wenn BGM+")?
                .strip_suffix(" vorhanden")?;
            (document_code.as_deref() == Some(code) && tag != "BGM").then_some(5)
        });
        if let Some(kind) = segment_class
            && (all || counts[kind] == 0)
            && wire
                .iter()
                .filter(|segment| segment.tag == tag.as_str())
                .count()
                == 1
            && (place.instance == 0 || resolved.instances[place.instance].first != index)
        {
            let before = wire.remove(index);
            let expected = format!("AHB-{number}-{nr}-{tag}-MISSING");
            let issues = profile.validate(&wire, pid);
            assert!(
                issues
                    .iter()
                    .any(|issue| issue.rule_id() == Some(&expected) && bars_sending(issue)),
                "{} {} expected {expected}: {issues:?}",
                profile.message_type(),
                profile.release()
            );
            wire.insert(index, before);
            counts[kind] += 1;
        }
        for rule in case.element_rules(nr) {
            let Some((ei, ci, _)) =
                profile.structure.layouts[*layout].locate(&rule.de, rule.occurrence)
            else {
                continue;
            };
            if discriminators
                .iter()
                .any(|d| (d.element, d.component) == (ei, ci))
                || wire[index].component_str(ei, ci).is_none_or(str::is_empty)
            {
                continue;
            }
            let de = &rule.de;
            let prefix = format!("{number}-{nr}-{tag}-{de}");
            for (kind, replacement, expected) in mutations(rule, &prefix) {
                if (!all && counts[kind] != 0) || !tested.insert((index, ei, ci, expected.clone()))
                {
                    continue;
                }
                let before = std::mem::replace(
                    &mut wire[index].elements[ei].components[ci].0,
                    replacement.into(),
                );
                let issues = profile.validate(&wire, pid);
                assert!(
                    issues.iter().any(|issue| issue.rule_id() == Some(&expected)
                        && issue.segment_position().map(|n| n as usize) == Some(index + 1)
                        && issue.element_index().map(usize::from) == Some(ei)
                        && issue.component_index().map(usize::from) == Some(ci)
                        && bars_sending(issue)),
                    "{} {} segment {} expected {expected}: {issues:?}",
                    profile.message_type(),
                    profile.release(),
                    index + 1
                );
                wire[index].elements[ei].components[ci].0 = before;
                counts[kind] += 1;
            }
        }
    }
    assert!(
        counts[0] > 0 && counts[1] > 0,
        "{} {number}",
        profile.release()
    );
    counts
}
