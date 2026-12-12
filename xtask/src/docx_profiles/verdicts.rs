use edi_energy::profile::{Anwendungsfall, Profile, SkeletonParties, validate::bars_sending};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;

pub(super) struct Comparison {
    pub cases: Vec<Value>,
    pub differences: Vec<Value>,
    pub incomplete: Vec<Value>,
}

fn column_name(case: &Anwendungsfall) -> String {
    case.name
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect()
}

#[must_use = "report case isolation errors"]
fn isolate(profile: &Profile, case: &Anwendungsfall) -> Result<Profile, String> {
    let mut ahb = profile.ahb.clone();
    ahb.anwendungsfaelle = vec![case.clone()];
    Profile::new(profile.mig.clone(), ahb).map_err(|e| e.to_string())
}

/// Compare each binding message under its own column in both profiles.
#[must_use = "report every divergent or incomplete case"]
pub(super) fn compare_verdicts(published: &Profile, word: &Profile) -> Comparison {
    let mut result = Comparison {
        cases: Vec::new(),
        differences: Vec::new(),
        incomplete: Vec::new(),
    };
    for (index, case) in published.anwendungsfaelle().iter().enumerate() {
        let identity =
            json!({"case_index":index, "pid":case.pid, "case":case.name, "chapter":case.chapter});
        let mut candidates: Vec<_> = word
            .anwendungsfaelle()
            .iter()
            .enumerate()
            .filter(|(_, c)| c.pid == case.pid)
            .collect();
        let scoped = case.pid.is_none()
            || candidates.len() > 1
            || published
                .anwendungsfaelle()
                .iter()
                .filter(|c| c.pid == case.pid)
                .count()
                > 1;
        if scoped {
            let name = column_name(case);
            candidates.retain(|(_, c)| column_name(c) == name);
            if published
                .anwendungsfaelle()
                .iter()
                .filter(|c| c.pid == case.pid && column_name(c) == name)
                .count()
                != 1
            {
                result
                    .incomplete
                    .push(json!({"case":identity, "reason":"ambiguous_binding_column"}));
                continue;
            }
        }
        let [(word_index, counterpart)] = candidates.as_slice() else {
            result
                .incomplete
                .push(json!({"case":identity, "reason":"missing_or_ambiguous_word_column"}));
            continue;
        };
        let comparison = evaluate_case(published, word, case, counterpart, scoped);
        let CaseVerdicts {
            pdf_blockers,
            word_blockers,
            bytes,
        } = match comparison {
            Ok(verdicts) => verdicts,
            Err(error) => {
                result
                    .incomplete
                    .push(json!({"case":identity, "reason":"evaluation_failed", "detail":error}));
                continue;
            }
        };
        let mut row = identity;
        row["applied_columns"] = json!({
            "pdf": case.name,
            "word": counterpart.name,
            "scoped": scoped,
        });
        row["word_case_index"] = json!(word_index);
        row["message_sha256"] = json!(hex::encode(Sha256::digest(&bytes)));
        row["pdf_allows_send"] = json!(pdf_blockers.is_empty());
        row["word_allows_send"] = json!(word_blockers.is_empty());
        let diverges = pdf_blockers.is_empty() != word_blockers.is_empty();
        row["pdf_blockers"] = json!(pdf_blockers);
        row["word_blockers"] = json!(word_blockers);
        if diverges {
            result.differences.push(row.clone());
        }
        row["message_hex"] = json!(hex::encode(bytes));
        result.cases.push(row);
    }
    result
}

struct CaseVerdicts {
    pdf_blockers: Vec<Value>,
    word_blockers: Vec<Value>,
    bytes: Vec<u8>,
}

#[must_use = "retain incomplete case evidence"]
fn evaluate_case(
    published: &Profile,
    word: &Profile,
    case: &Anwendungsfall,
    counterpart: &Anwendungsfall,
    scoped: bool,
) -> Result<CaseVerdicts, String> {
    let isolated = scoped
        .then(|| Ok::<_, String>((isolate(published, case)?, isolate(word, counterpart)?)))
        .transpose()?;
    let (pdf, other) = isolated.as_ref().map_or((published, word), |(a, b)| (a, b));
    let wire = pdf.skeleton(case, &SkeletonParties::default());
    let pid = case
        .pid
        .map(edi_energy::Pruefidentifikator::new)
        .transpose()
        .map_err(|e| e.to_string())?;
    let applied = |profile: &Profile, expected: &Anwendungsfall| {
        let intended = if scoped {
            &profile.anwendungsfaelle()[0]
        } else {
            expected
        };
        profile
            .identified_column(&wire, case.pid)
            .is_some_and(|actual| std::ptr::eq(actual, intended))
    };
    if !applied(pdf, case) || !applied(other, counterpart) {
        return Err("message does not select the matched column on both readings".into());
    }
    let blockers = |profile: &Profile| {
        profile.validate(&wire, pid).into_iter().filter(bars_sending).map(|issue| {
                json!({"rule":issue.rule_id(), "segment":issue.segment_tag(), "position":issue.segment_position(),
                    "element_index":issue.element_index(), "component_index":issue.component_index()})
            }).collect::<Vec<_>>()
    };
    let bytes = edifact::segments_to_bytes(&wire).map_err(|e| e.to_string())?;
    let pdf_blockers = blockers(pdf);
    let word_blockers = blockers(other);
    Ok(CaseVerdicts {
        pdf_blockers,
        word_blockers,
        bytes,
    })
}

/// Cite pages where the binding AHB prints both the case header and the segment row.
pub(super) fn locate_verdicts(verdicts: &mut [Value], text: &str) {
    let segment = regex::Regex::new(r"^\s*(?:SG[0-9]+\s+)*[A-Z]{3}\s+([0-9]{5})\b").unwrap();
    let mut places = BTreeMap::<(&str, &str), Vec<usize>>::new();
    for (index, page) in text.split('\x0c').enumerate() {
        let mut pids = Vec::new();
        for line in page.lines() {
            if line.trim_start().starts_with("EDIFACT Struktur") {
                pids.clear();
            }
            if let Some(header) = line.trim_start().strip_prefix("Prüfidentifikator") {
                pids = header
                    .split_whitespace()
                    .filter(|s| s.len() == 5 && s.bytes().all(|c| c.is_ascii_digit()))
                    .collect();
                continue;
            }
            let Some(row) = segment.captures(line) else {
                continue;
            };
            let nr = row.get(1).unwrap().as_str();
            for pid in &pids {
                let pages = places.entry((pid, nr)).or_default();
                if pages.last() != Some(&(index + 1)) {
                    pages.push(index + 1);
                }
            }
        }
    }
    for verdict in verdicts {
        let pid = verdict["pid"].to_string();
        let prefix = format!("AHB-{pid}-");
        for side in ["pdf_blockers", "word_blockers"] {
            for finding in verdict[side].as_array_mut().unwrap() {
                let nr = finding["rule"]
                    .as_str()
                    .and_then(|r| r.strip_prefix(&prefix))
                    .and_then(|s| {
                        s.split('-')
                            .find(|s| s.len() == 5 && s.bytes().all(|c| c.is_ascii_digit()))
                    });
                let pages = nr
                    .and_then(|nr| places.get(&(pid.as_str(), nr)))
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let status = if pages.is_empty() {
                    "unlocated"
                } else {
                    "candidate"
                };
                finding["ahb_segment_pages"] = json!(pages);
                finding["page_status"] = json!(status);
            }
        }
    }
}
