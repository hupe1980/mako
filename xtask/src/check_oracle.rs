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
    let mut billing_paths = 0;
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
            if pid == 21047 {
                billing_paths += check_billing_status(&profile.conditions, &case)?;
            }
            scoped.insert(pid);
            for operand in case.elements.into_iter().flat_map(|el| el.operands) {
                if let Some(tree) = operand.code.filter(|code| code.starts_with("E_")) {
                    published.insert((pid, tree));
                }
            }
        }
    }
    if billing_paths != 5 {
        return Err(format!(
            "{edition}: expected five Abrechnungsdaten paths on 21047, got {billing_paths}"
        )
        .into());
    }
    if published.is_empty() {
        return Err(format!("{edition}: no published decision tree in the active profiles").into());
    }
    let mut names: BTreeSet<_> = published.iter().map(|(pid, _)| pid.to_string()).collect();
    let mut runtime_pids = BTreeSet::new();
    for (answer, trees) in mako_pruefung::answer_trees()
        .chain(zp_answer_trees()?)
        .chain(mabis_order_trees()?)
        .chain(configuration_answer_trees())
    {
        names.insert(answer.to_string());
        check_runtime_answer(edition, answer, &trees, &scoped, &published)?;
        if scoped.contains(&answer) && !runtime_pids.insert(answer) {
            return Err(format!("{edition}: duplicate runtime answer {answer}").into());
        }
    }
    check_required_answers(edition, &runtime_pids)?;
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
    let trees = if edition == CATALOGUE_EDITION {
        check_catalogue(directory)?
    } else {
        0
    };
    println!(
        "{edition}: {trees} decision trees match the Antwortcode catalogue, {} AHB PID/tree pairs checked, {} runtime answer PIDs verified, {billing_paths} Abrechnungsdaten paths on 21047, {} documented oracle omissions, {outside} oracle pairs outside binding profile coverage",
        published.len(),
        runtime_pids.len(),
        published.difference(&indexed).count()
    );
    Ok(())
}

// The AHB also carries invoice relationships outside the implemented
// families. Pin the exact subset independently of the three runtime walks.
fn invoice_scope(pid: u32) -> Option<&'static [&'static str]> {
    match pid {
        29001 => Some(&["E_0265", "E_0271", "E_0274"]),
        33002 => Some(&["E_0267", "E_0272", "E_0275"]),
        33003 | 33004 => Some(&["E_0264", "E_0266", "E_0270", "E_0273", "E_0276", "E_0277"]),
        _ => None,
    }
}

// Other workflows use the same IFTSTA column. Its full union cannot prove
// that the NB sends the correct tree to the LF or ÜNB for each request.
// IFTSTA AHB 2.0h ch. 7.7 p. 96 and 2.1 ch. 7.7 p. 62.
fn check_billing_status(
    conditions: &BTreeMap<String, String>,
    case: &edi_energy::profile::Anwendungsfall,
) -> Result<usize> {
    use mako_gpke::abrechnungsdaten::{
        ABRECHNUNGSDATEN_PIDS, BEARBEITUNGSSTAND_PID, bearbeitungsstand_baeume,
    };
    if case.pid != Some(BEARBEITUNGSSTAND_PID) {
        return Err("wrong IFTSTA PID for the Bearbeitungsstand".into());
    }
    for (id, role) in [
        ("115", "MS in der Rolle NB"),
        ("20", "MR in der Rolle LF"),
        ("29", "MR in der Rolle ÜNB"),
    ] {
        if conditions.get(id) != Some(&format!("Wenn MP-ID in SG1 NAD+{role}")) {
            return Err(format!("21047: review the sender or recipient condition [{id}]").into());
        }
    }
    for &request in ABRECHNUNGSDATEN_PIDS {
        let (expected, predicate): (&[&str], _) = match request {
            55156 | 55220 | 55673 => (&["E_0595"], "X [115] ∧ [20]"),
            55614 | 55675 => (&["E_0613", "E_0618"], "X [115] ∧ [29]"),
            _ => return Err(format!("21047: unreviewed request {request}").into()),
        };
        let trees = bearbeitungsstand_baeume(request);
        if trees.len() != expected.len() || !expected.iter().all(|tree| trees.contains(tree)) {
            return Err(format!("{request} → 21047: expected {expected:?}, got {trees:?}").into());
        }
        for tree in trees {
            let mut rows = case
                .elements
                .iter()
                .flat_map(|el| &el.operands)
                .filter(|op| op.code.as_deref() == Some(*tree));
            if rows.next().is_none_or(|op| op.operand != predicate) || rows.next().is_some() {
                return Err(
                    format!("{request} → 21047: {tree} needs exactly one {predicate}").into(),
                );
            }
        }
    }
    Ok(ABRECHNUNGSDATEN_PIDS.len())
}

/// A profile complaint uses ORDERS. Refusals of aggregation orders use ORDRSP.
fn mabis_order_trees() -> Result<BTreeMap<u32, Vec<&'static str>>> {
    use mako_mabis::anforderung::{AbonnementVorgang, AnforderungKind};
    use mako_mabis::profile::{REKLAMATION_EBD, REKLAMATION_PID};

    let mut answers = BTreeMap::from([(REKLAMATION_PID, vec![REKLAMATION_EBD])]);
    for direction in [
        AbonnementVorgang::Bestellung,
        AbonnementVorgang::Abbestellung,
    ] {
        let (pid, tree) = AnforderungKind::BkSzrAggregationsebene
            .ablehnung(direction)
            .ok_or_else(|| format!("missing aggregation refusal for {direction:?}"))?;
        answers.entry(pid).or_default().push(tree);
    }
    Ok(answers)
}

/// A shared reply PID selects its tree by series and activation or deactivation.
fn zp_answer_trees() -> Result<BTreeMap<u32, Vec<&'static str>>> {
    let mut answers = BTreeMap::<_, Vec<_>>::new();
    for family in mako_mabis::zp_lifecycle::ZP_FAMILIEN {
        match (family.antwort, family.antwort_ebd) {
            (Some(pid), Some(tree)) => answers.entry(pid).or_default().push(tree),
            (None, None) => {}
            _ => {
                return Err(format!(
                    "MaBiS request {} has an incomplete answer rule",
                    family.anfrage
                )
                .into());
            }
        }
    }
    Ok(answers)
}

/// Several configuration orders can select the same reply column.
fn configuration_answer_trees() -> BTreeMap<u32, Vec<&'static str>> {
    use mako_gpke::konfiguration_aenderung::{ORDERS_ANFRAGE_PIDS, configuration_reply};
    let mut answers = BTreeMap::new();
    for (pid, _, trees) in ORDERS_ANFRAGE_PIDS
        .iter()
        .filter_map(|&request| configuration_reply(request))
    {
        let entry = answers.entry(pid).or_insert_with(Vec::new);
        for &tree in trees {
            if !entry.contains(&tree) {
                entry.push(tree);
            }
        }
    }
    answers
}

// Pin the audited inventory independently of the runtime iterators. A dropped
// family otherwise never reaches the comparison with the binding AHB.
fn check_required_answers(edition: &str, covered: &BTreeSet<u32>) -> Result<()> {
    for request in [
        55_001, 55_077, 55_004, 55_007, 55_010, 55_013, 55_016, 55_600, 55_601,
    ] {
        let obligation = mako_fristen::antwort::antwort_obligation(request)
            .ok_or_else(|| format!("{edition}: missing GPKE reply pair for request {request}"))?;
        let (confirmed, refused) = obligation.antwort_pids;
        for answer in [confirmed, refused] {
            if !covered.contains(&answer) {
                return Err(
                    format!("{edition}: request {request} lacks runtime answer {answer}").into(),
                );
            }
        }
    }
    let shared = [
        21000, 21001, 21005, 21025, 21027, 21030, 21031, 21033, 55064, 55066, 55196, 55202, 55204,
        55207, 55210, 55213, 55224, 55237, 55239, 55241, 55243, 55608, 55609,
    ];
    // FV2510 has no ORDERS, ORDRSP, COMDIS or REMADV profile in the audited corpus.
    let since_fv2604 = [
        17211, 19005, 19006, 19009, 19010, 19011, 19012, 19013, 19014, 19101, 19102, 19118, 19119,
        19120, 19121, 19124, 19127, 19130, 19131, 19132, 19204, 29001, 33002, 33003, 33004,
    ];
    for answer in shared
        .into_iter()
        .chain(since_fv2604.into_iter().filter(|_| edition != "FV2510"))
    {
        if !covered.contains(&answer) {
            return Err(format!("{edition}: inventory lacks runtime answer {answer}").into());
        }
    }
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
    let expected = invoice_scope(answer)
        .map(|scope| scope.iter().copied().collect())
        .unwrap_or_else(|| from_wire.clone());
    if from_runtime != expected || !from_runtime.is_subset(&from_wire) {
        return Err(format!(
            "{edition}: answer {answer} permits {from_wire:?}, expected {expected:?}, its runtime selects {from_runtime:?}"
        )
        .into());
    }
    Ok(())
}

/// The edition whose decision trees `mako_pruefung::codes::CODELISTEN` holds
/// (Entscheidungsbaum-Diagramme und Codelisten 4.3).
const CATALOGUE_EDITION: &str = "FV2610";

/// Codes the independent transcription and the PDF print differently; the PDF
/// is binding. An entry no difference needs fails.
const DOCUMENTED_CODE_DIFFERENCES: &[(&str, &str)] = &[];

#[derive(Deserialize)]
struct Tree {
    #[serde(default)]
    rows: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    sub_rows: Vec<Exit>,
}

#[derive(Deserialize)]
struct Exit {
    result_code: Option<String>,
    note: Option<String>,
}

/// Hold every catalogued tree against its published steps: the same codes, on
/// the same cluster. A code that is missing is an answer mako can neither give
/// nor read; one on the wrong cluster rides the wrong Prüfidentifikator.
fn check_catalogue(directory: &Path) -> Result<usize> {
    let mut checked = 0;
    let mut errors = Vec::new();
    let mut unused: BTreeSet<_> = DOCUMENTED_CODE_DIFFERENCES.iter().copied().collect();
    for (name, codes) in mako_pruefung::codes::CODELISTEN {
        let path = directory.join(format!("{name}.json"));
        if !path.exists() {
            continue;
        }
        let tree: Tree = serde_json::from_slice(&std::fs::read(path)?)?;
        let published = published_codes(&tree);
        // Trees that only refer to a Codeliste are published without steps.
        if published.is_empty() {
            continue;
        }
        checked += 1;
        let catalogued: BTreeMap<_, _> =
            codes.iter().map(|c| (c.code, c.cluster.label())).collect();
        for (code, difference) in code_differences(&published, &catalogued) {
            if DOCUMENTED_CODE_DIFFERENCES.contains(&(*name, code.as_str())) {
                unused.retain(|entry| *entry != (*name, code.as_str()));
            } else {
                errors.push(format!("{name} {code}: {difference}"));
            }
        }
    }
    errors.extend(
        unused
            .iter()
            .map(|(tree, code)| format!("{tree} {code}: documented difference no longer exists")),
    );
    if checked == 0 {
        return Err("no catalogued tree in the independent edition".into());
    }
    if !errors.is_empty() {
        return Err(errors.join("\n").into());
    }
    Ok(checked)
}

/// Each code of a tree with the clusters printed beside it, in lower case.
fn published_codes(tree: &Tree) -> BTreeMap<String, BTreeSet<String>> {
    let mut codes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for exit in tree.rows.iter().flat_map(|step| &step.sub_rows) {
        let Some(code) = &exit.result_code else {
            continue;
        };
        let clusters = codes.entry(code.clone()).or_default();
        clusters.extend(
            exit.note
                .iter()
                .flat_map(|note| note.lines())
                .filter_map(|line| line.trim().strip_prefix("Cluster:"))
                .map(|cluster| {
                    let cluster = cluster.trim().to_lowercase();
                    // The invoice trees also name the level (Kopf, Position,
                    // Summe) the refusal is stated on; it is a refusal on each.
                    match cluster.split_once(" auf ") {
                        Some(("ablehnung", _)) => "ablehnung".to_owned(),
                        _ => cluster,
                    }
                }),
        );
    }
    codes
}

fn code_differences(
    published: &BTreeMap<String, BTreeSet<String>>,
    catalogued: &BTreeMap<&str, &str>,
) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for (code, clusters) in published {
        match catalogued.get(code.as_str()) {
            None => found.push((code.clone(), "published, not catalogued".to_owned())),
            Some(cluster) if clusters.iter().any(|c| *c != cluster.to_lowercase()) => {
                found.push((
                    code.clone(),
                    format!("published on {clusters:?}, catalogued on {cluster:?}"),
                ));
            }
            Some(_) => {}
        }
    }
    for code in catalogued.keys().filter(|c| !published.contains_key(**c)) {
        found.push(((*code).to_owned(), "catalogued, not published".to_owned()));
    }
    found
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
    fn a_code_missing_moved_or_invented_is_a_difference() {
        let tree: Tree = serde_json::from_value(serde_json::json!({ "rows": [{ "sub_rows": [
            { "result_code": "A01", "note": "Cluster: Ablehnung\nFrist" },
            { "result_code": "A02", "note": "Cluster: Zustimmung" },
            { "result_code": "A03", "note": "Cluster: Ablehnung" },
            { "result_code": null, "note": null },
        ]}]}))
        .unwrap();
        let published = published_codes(&tree);
        let differs = |catalogued: &[(&'static str, &'static str)]| -> Vec<String> {
            code_differences(&published, &catalogued.iter().copied().collect())
                .into_iter()
                .map(|(code, _)| code)
                .collect()
        };
        let sound = [
            ("A01", "Ablehnung"),
            ("A02", "Zustimmung"),
            ("A03", "Ablehnung"),
        ];
        assert!(differs(&sound).is_empty());
        assert_eq!(
            differs(&[
                ("A01", "Ablehnung"),
                ("A02", "Ablehnung"),
                ("A09", "Ablehnung")
            ]),
            ["A02", "A03", "A09"]
        );
    }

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
    fn zp_inventory_keeps_shared_and_direction_specific_answers() {
        let answers = zp_answer_trees().unwrap();
        assert_eq!(
            answers.keys().copied().collect::<Vec<_>>(),
            [55064, 55204, 55207, 55210, 55213, 55237]
        );
        assert_eq!(answers[&55064].iter().collect::<BTreeSet<_>>().len(), 12);
        assert_eq!(answers[&55237], ["E_0102", "E_0103"]);
        for (pid, tree) in [
            (55204, "E_0071"),
            (55207, "E_0072"),
            (55210, "E_0078"),
            (55213, "E_0079"),
        ] {
            assert_eq!(answers[&pid], [tree]);
        }
    }

    #[test]
    fn each_invoice_tree_is_required_on_its_own_reply() {
        let scoped = BTreeSet::from([29001, 33002, 33003, 33004]);
        let inventory: BTreeMap<_, _> = mako_pruefung::answer_trees().collect();
        for &pid in &scoped {
            let trees = &inventory[&pid];
            let mut published: BTreeSet<_> = invoice_scope(pid)
                .unwrap()
                .iter()
                .map(|t| (pid, (*t).to_string()))
                .collect();
            published.insert((pid, "OTHER".to_owned()));
            let check = |selected: &[&str], wire: &BTreeSet<Pair>| {
                check_runtime_answer("FV2604", pid, selected, &scoped, wire)
            };
            check(trees, &published).unwrap();
            for tree in trees {
                let mut altered = published.clone();
                altered.remove(&(pid, (*tree).to_string()));
                assert!(check(trees, &altered).is_err());
            }
            assert!(check(&trees[1..], &published).is_err());
            let mut altered = trees.clone();
            altered[0] = "OTHER";
            assert!(check(&altered, &published).is_err());
        }
    }

    #[test]
    fn a_recipient_swap_cannot_pass_on_the_same_set_of_trees() {
        let profile: AhbProfile = serde_json::from_str(include_str!(
            "../../crates/edi-energy/profiles/iftsta/fv20261001/ahb.json"
        ))
        .unwrap();
        let mut case = profile
            .anwendungsfaelle
            .into_iter()
            .find(|c| c.pid == Some(21047))
            .unwrap();
        assert_eq!(check_billing_status(&profile.conditions, &case).unwrap(), 5);
        let operand = case
            .elements
            .iter_mut()
            .flat_map(|el| &mut el.operands)
            .find(|op| op.code.as_deref() == Some("E_0595"))
            .unwrap();
        operand.operand = "X [115] ∧ [29]".into();
        assert!(check_billing_status(&profile.conditions, &case).is_err());
    }

    #[test]
    fn profile_complaints_and_both_aggregation_directions_have_a_tree() {
        let answers = mabis_order_trees().unwrap();
        assert_eq!(answers[&17211], ["E_0100"]);
        assert_eq!(answers[&19204], ["E_0003", "E_0022"]);
    }

    #[test]
    fn both_suspension_replies_cover_both_sectors() {
        let answers: BTreeMap<_, _> = mako_pruefung::answer_trees().collect();
        for pid in [19118, 19119] {
            assert_eq!(answers[&pid], ["E_0488", "E_1001"]);
        }
    }

    #[test]
    fn dropping_any_audited_answer_fails_its_edition() {
        let mut complete = BTreeSet::from([
            21000, 21001, 21005, 21025, 21027, 21030, 21031, 21033, 55002, 55003, 55005, 55006,
            55008, 55009, 55011, 55012, 55014, 55015, 55017, 55018, 55064, 55066, 55078, 55080,
            55196, 55202, 55204, 55207, 55210, 55213, 55224, 55237, 55239, 55241, 55243, 55602,
            55603, 55604, 55605, 55608, 55609,
        ]);
        for edition in ["FV2510", "FV2604", "FV2610"] {
            if edition == "FV2604" {
                complete.extend([
                    17211, 19005, 19006, 19009, 19010, 19011, 19012, 19013, 19014, 19101, 19102,
                    19118, 19119, 19120, 19121, 19124, 19127, 19130, 19131, 19132, 19204, 29001,
                    33002, 33003, 33004,
                ]);
            }
            check_required_answers(edition, &complete).unwrap();
            for omitted in &complete {
                let mut observed = complete.clone();
                observed.remove(omitted);
                let error = check_required_answers(edition, &observed).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .ends_with(&format!("lacks runtime answer {omitted}"))
                );
            }
        }
    }

    #[test]
    fn registration_refusal_and_confirmation_keep_distinct_tree_sets() {
        let scoped = BTreeSet::from([55_002, 55_003]);
        let published = [
            (55_002, "E_0623"),
            (55_003, "E_0622"),
            (55_003, "E_0623"),
            (55_003, "E_0624"),
        ]
        .map(|(pid, tree)| (pid, tree.to_owned()))
        .into();
        let check =
            |pid, trees: &[&str]| check_runtime_answer("FV2610", pid, trees, &scoped, &published);
        let mut covered = BTreeSet::new();
        for (pid, trees) in mako_pruefung::answer_trees().filter(|(pid, _)| scoped.contains(pid)) {
            check(pid, &trees).unwrap();
            assert!(covered.insert(pid));
        }
        assert_eq!(covered, scoped);
        assert!(check(55_003, &["E_0622", "E_0623", "E_0624"]).is_ok());
        assert!(check(55_003, &["E_0622", "E_0623"]).is_err());
        assert!(check(55_002, &["E_0623", "E_0624"]).is_err());
        assert!(check(55_003, &["E_0622", "E_0623", "E_0614"]).is_err());
    }

    #[test]
    fn assignment_and_eog_answers_require_their_exact_tree() {
        let expected = [
            (55_011, "E_0624"),
            (55_012, "E_0624"),
            (55_014, "E_0615"),
            (55_015, "E_0615"),
        ];
        let scoped = expected.iter().map(|(pid, _)| *pid).collect();
        let published = expected.map(|(pid, tree)| (pid, tree.to_owned())).into();
        for (pid, tree) in expected {
            let other = if tree == "E_0624" { "E_0615" } else { "E_0624" };
            let check =
                |trees: &[&str]| check_runtime_answer("FV2610", pid, trees, &scoped, &published);
            assert!(check(&[tree]).is_ok());
            assert!(check(&[]).is_err());
            assert!(check(&[tree, other]).is_err());
            assert!(check(&[other]).is_err());
        }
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
