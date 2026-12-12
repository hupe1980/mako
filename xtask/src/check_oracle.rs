//! Compare binding AHB answer columns to the independent decision-tree index.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use edi_energy::profile::model::AhbProfile;
use serde::Deserialize;

type Pair = (u32, String);
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct IndexRow {
    ebd_code: String,
    #[serde(default)]
    pruefidentifikatoren: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Sources {
    profiles: BTreeMap<String, crate::import_profiles::Source>,
}

pub fn run(workspace: &Path, directory: &Path) -> Result<()> {
    let edition = directory
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let on = match edition {
        "FV2510" => "2025-10-01",
        "FV2604" => "2026-04-01",
        "FV2610" => "2026-10-01",
        _ => return Err("select an indexed edition directory (FV2510, FV2604 or FV2610)".into()),
    };
    let profiles = workspace.join("crates/edi-energy/profiles");
    let sources: Sources = serde_json::from_slice(&std::fs::read(profiles.join("sources.json"))?)?;
    let mut scoped = BTreeSet::new();
    let mut published = BTreeSet::new();
    for (name, source) in sources.profiles {
        if source.valid_from.as_str() > on
            || source
                .valid_until
                .as_deref()
                .is_some_and(|until| until < on)
        {
            continue;
        }
        let profile: AhbProfile =
            serde_json::from_slice(&std::fs::read(profiles.join(name).join("ahb.json"))?)?;
        for case in profile.anwendungsfaelle {
            let Some(pid) = case.pid else { continue };
            scoped.insert(pid);
            for operand in case.elements.into_iter().flat_map(|el| el.operands) {
                if let Some(tree) = operand.code.filter(|code| code.starts_with("E_")) {
                    published.insert((pid, tree));
                }
            }
        }
    }
    if published.is_empty() {
        return Err(format!("{edition}: no published decision tree in the active profiles").into());
    }
    let mut names: BTreeSet<_> = published.iter().map(|(pid, _)| pid.to_string()).collect();
    for (answer, trees) in mako_pruefung::answer_trees() {
        names.insert(answer.to_string());
        check_runtime_answer(edition, answer, &trees, &scoped, &published)?;
    }
    let absent = crate::pid_overview::published_pids_absent_from_reference(
        workspace,
        &names.iter().collect(),
    )
    .ok_or("cannot read the PID reference")?;
    if !absent.is_empty() {
        return Err(format!(
            "decision PIDs absent from the PID reference: {}",
            absent.join(", ")
        )
        .into());
    }
    let rows: Vec<IndexRow> =
        serde_json::from_slice(&std::fs::read(directory.join("index.json"))?)?;
    let scalar: BTreeMap<u32, String> =
        serde_json::from_slice(&std::fs::read(directory.join("pruefi_to_key.json"))?)?;
    let mut indexed = BTreeSet::new();
    for row in rows {
        for pid in row.pruefidentifikatoren.into_iter().flatten() {
            indexed.insert((pid.parse::<u32>()?, row.ebd_code.clone()));
        }
    }
    if indexed.is_empty() || scalar.is_empty() {
        return Err("empty oracle index".into());
    }
    for pid in indexed.iter().map(|(pid, _)| pid) {
        if !scalar.contains_key(pid) {
            return Err(format!("{edition}: {pid} absent from pruefi_to_key.json").into());
        }
    }
    for (pid, tree) in scalar {
        if !indexed.contains(&(pid, tree.clone())) {
            return Err(
                format!("{edition}: scalar mapping {pid} → {tree} absent from index.json").into(),
            );
        }
    }
    let outside = indexed
        .iter()
        .filter(|(pid, _)| !scoped.contains(pid))
        .count();
    indexed.retain(|(pid, _)| scoped.contains(pid));
    let differences = differences(edition, &published, &indexed);
    if !differences.is_empty() {
        return Err(differences.join("\n").into());
    }
    println!(
        "{edition}: {} AHB PID/tree pairs checked, {} documented oracle omissions, {outside} oracle pairs outside binding profile coverage",
        published.len(),
        published.difference(&indexed).count()
    );
    Ok(())
}

fn check_runtime_answer(
    edition: &str,
    answer: u32,
    trees: &[&str],
    scoped: &BTreeSet<u32>,
    published: &BTreeSet<Pair>,
) -> Result<()> {
    if !scoped.contains(&answer) {
        // Historical profiles can predate an answer that the runtime supports today.
        if edition == "FV2610" {
            return Err(
                format!("{edition}: runtime answer {answer} has no binding AHB column").into(),
            );
        }
        return Ok(());
    }
    let from_wire: BTreeSet<_> = published
        .iter()
        .filter_map(|(pid, tree)| (*pid == answer).then_some(tree.as_str()))
        .collect();
    let from_runtime: BTreeSet<_> = trees.iter().copied().collect();
    if from_runtime != from_wire {
        return Err(format!(
            "{edition}: answer {answer} permits {from_wire:?}, its runtime selects {from_runtime:?}"
        )
        .into());
    }
    Ok(())
}

fn differences(edition: &str, published: &BTreeSet<Pair>, indexed: &BTreeSet<Pair>) -> Vec<String> {
    let mut errors = Vec::new();
    for (pid, tree) in published.difference(indexed) {
        // IFTSTA AHB 2.0h ch. 5.3 p. 18 and 2.1 ch. 5.3 p. 13 print E_0060 in both columns.
        // Edition 2.0h ch. 6.5 p. 42 also permits E_0286 on both meter conversion statuses.
        let documented = matches!((*pid, tree.as_str()), (21003 | 21004, "E_0060"))
            || matches!(
                (edition, *pid, tree.as_str()),
                ("FV2510" | "FV2604", 21025 | 21027, "E_0286")
            );
        if !documented {
            errors.push(format!("{edition}: {pid} → {tree} only in AHB"));
        }
    }
    for (pid, tree) in indexed.difference(published) {
        errors.push(format!(
            "{edition}: {pid} → {tree} only in independent index"
        ));
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_runtime_answer_requires_a_binding_column_in_the_current_edition() {
        let scoped = BTreeSet::from([55_608]);
        let published = BTreeSet::from([(55_608, "E_0603".to_owned())]);
        let check =
            |edition, pid, tree| check_runtime_answer(edition, pid, &[tree], &scoped, &published);
        assert!(check("FV2610", 55_608, "E_0603").is_ok());
        assert!(check("FV2610", 55_608, "E_0604").is_err());
        assert!(check("FV2610", 55_609, "E_0603").is_err());
        assert!(check("FV2510", 55_609, "E_0603").is_ok());
    }

    #[test]
    fn one_wrong_answer_tree_reports_both_sides() {
        let local = BTreeSet::from([(55003, "E_0622".to_owned()), (55003, "E_0623".to_owned())]);
        let remote = BTreeSet::from([(55003, "E_0622".to_owned()), (55003, "E_0000".to_owned())]);
        assert_eq!(
            differences("FV2610", &local, &remote),
            [
                "FV2610: 55003 → E_0623 only in AHB",
                "FV2610: 55003 → E_0000 only in independent index",
            ]
        );
    }
}
