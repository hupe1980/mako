//! Measure duplicated phrases, dangling clauses, split words, unbalanced parentheses and prose bleed.
//! Each exclusion names the printed AHB page. Codes, PIDs and data elements have independent checks.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use edi_energy::profile::conditions::Voraussetzung;
use edi_energy::profile::model::{AhbProfile, MigProfile};

#[test]
fn contrl_message_error_acknowledgement_accepts_each_printed_message_type() {
    // CONTRL AHB 1.0 ch. 3 p. 26, SG1 UCM 00003 DE0065.
    let ahb: AhbProfile = read_json(profiles_root().join("contrl/fv20260101/ahb.json"));
    let case = ahb
        .anwendungsfaelle
        .iter()
        .find(|c| {
            c.name.contains("in der Nachricht")
                && c.elements.iter().any(|e| e.nr == "00003" && e.de == "0065")
        })
        .unwrap();
    let element = case
        .elements
        .iter()
        .find(|e| e.nr == "00003" && e.de == "0065")
        .unwrap();
    let codes: Vec<_> = element
        .operands
        .iter()
        .map(|o| o.code.as_deref().unwrap())
        .collect();
    assert_eq!(
        codes,
        [
            "APERAK", "COMDIS", "IFTSTA", "INSRPT", "INVOIC", "MSCONS", "ORDCHG", "ORDERS",
            "ORDRSP", "PARTIN", "PRICAT", "QUOTES", "REMADV", "REQOTE", "UTILMD", "UTILTS"
        ]
    );
}

/// `(release, condition key)` — a condition is only unique within its profile.
type Site = (String, String);

fn profiles_root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/profiles"))
}

fn read_json<T: serde::de::DeserializeOwned>(path: PathBuf) -> T {
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn profiles() -> Vec<(String, serde_json::Value)> {
    let root = profiles_root();
    let sources: serde_json::Value = read_json(root.join("sources.json"));
    sources["profiles"]
        .as_object()
        .unwrap()
        .keys()
        .map(|name| (name.clone(), read_json(root.join(name).join("ahb.json"))))
        .collect()
}

/// UTILMD AHB Gas 1.2 ch. 6.4, p. 277 prints both code-list numbers across two lines.
#[test]
fn the_end_of_meter_operation_answers_keep_their_own_code_lists() {
    let profile: AhbProfile = read_json(profiles_root().join("utilmd/fv20261001_gas/ahb.json"));
    for (pid, code) in [(44_052, "G_0058"), (44_053, "G_0057")] {
        let case = profile
            .anwendungsfaelle
            .iter()
            .find(|c| c.pid == Some(pid))
            .unwrap();
        let actual: Vec<_> = case
            .element_rules("00027")
            .filter(|e| e.de == "1131")
            .flat_map(|e| &e.operands)
            .map(|op| (op.code.as_deref(), op.operand.as_str()))
            .collect();
        assert_eq!(actual, [(Some(code), "X")], "PID {pid}");
    }
}

/// ORDERS MIG 1.4c p. 128 and REQOTE MIG 1.3c p. 48 split the subject inside
/// its final word. IFTSTA MIG 2.1 p. 38 splits a repeated clause at a space.
#[test]
fn published_wrapped_examples_keep_their_text_boundaries() {
    for (dir, nr) in [
        ("orders/fv20260401", "00128"),
        ("orders/fv20261001", "00116"),
        ("reqote/fv20251001", "00042"),
        ("reqote/fv20261001", "00042"),
    ] {
        let mig: MigProfile = read_json(profiles_root().join(dir).join("mig.json"));
        let subject = mig.segment(nr).unwrap().example.as_deref().unwrap();
        assert!(subject.starts_with("FTX+Z23+++"), "{dir}: {subject}");
        assert!(
            subject.ends_with("CN = Firma.EMT.Erweiterung:X:X:X:X'"),
            "{dir}: {subject}"
        );
    }
    let mig: MigProfile = read_json(profiles_root().join("iftsta/fv20261001/mig.json"));
    let text = mig.segment("00030").unwrap().example.as_deref().unwrap();
    assert_eq!(text.matches(":Und hier der weitere Text.").count(), 4);
}

/// The `conditions` map of one profile, whitespace-normalised.
fn conditions(v: &serde_json::Value) -> BTreeMap<String, String> {
    v["conditions"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, val)| {
            let t = val.as_str()?;
            Some((
                k.clone(),
                t.split_whitespace().collect::<Vec<_>>().join(" "),
            ))
        })
        .collect()
}

/// Every `[n]` cited by any status expression in the profile.
fn cited(v: &serde_json::Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    collect_citations(&v["anwendungsfaelle"], &mut out);
    out
}

fn collect_citations(v: &serde_json::Value, out: &mut BTreeSet<String>) {
    match v {
        serde_json::Value::String(s) => {
            let b = s.as_bytes();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'[' {
                    let start = i + 1;
                    let mut j = start;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j > start && j < b.len() && b[j] == b']' {
                        out.insert(s[start..j].to_owned());
                    }
                }
                i += 1;
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_citations(x, out)),
        serde_json::Value::Object(o) => o.values().for_each(|x| collect_citations(x, out)),
        _ => {}
    }
}

// ---------------------------------------------------------------- detectors

/// An adjacent repeat of a 3–7 word phrase — the wrap repair firing twice.
fn has_duplicated_phrase(t: &str) -> bool {
    let w: Vec<&str> = t.split(' ').collect();
    for n in 3..=7 {
        if w.len() < 2 * n {
            continue;
        }
        for i in 0..=w.len() - 2 * n {
            if w[i..i + n] == w[i + n..i + 2 * n] {
                return true;
            }
        }
    }
    false
}

/// Words a German clause never ends on — so the column ended first.
const DANGLING: &[&str] = &[
    "und", "oder", "der", "die", "das", "mit", "im", "in", "nach", "bei",
];

fn ends_on_conjunction(t: &str) -> bool {
    t.rsplit(' ')
        .next()
        .is_some_and(|w| DANGLING.contains(&w.to_lowercase().as_str()))
}

fn unbalanced_parens(t: &str) -> bool {
    t.matches('(').count() != t.matches(')').count()
}

/// German abbreviations that legitimately put a period mid-sentence.
const ABBR: &[&str] = &[
    "ggf", "ggfs", "bzw", "max", "min", "mind", "gem", "inkl", "exkl", "ca", "evtl", "vgl", "zzgl",
    "abzgl", "sog", "insb", "entspr", "jew", "lt", "usw", "etc", "bspw", "ff", "dgl",
];

/// Narrative body text spliced into a condition.
///
/// The marker is a sentence-final period followed by a lowercase word. German
/// capitalises both nouns and sentence openings, so `„… dar. der einzelnen …"`
/// can only be two fragments joined by the extractor. Multi-token
/// abbreviations („d. h.", „z. B.") are removed first, single-token ones are
/// excluded by name.
///
/// A splice into a capitalised word is invisible to this detector.
fn prose_bleed(t: &str) -> bool {
    let mut s = t.to_owned();
    for multi in ["d. h.", "z. B.", "u. a.", "i. d. R.", "o. g.", "s. o."] {
        s = s.replace(multi, " ");
    }
    let w: Vec<&str> = s.split(' ').collect();
    w.windows(2).any(|p| {
        let (a, b) = (p[0], p[1]);
        let Some(stem) = a.strip_suffix('.') else {
            return false;
        };
        stem.len() >= 2
            && stem.chars().all(|c| c.is_alphabetic())
            && stem.chars().next().is_some_and(char::is_lowercase)
            && !ABBR.contains(&stem.to_lowercase().as_str())
            && b.chars().next().is_some_and(char::is_lowercase)
            && b.chars().filter(|c| c.is_alphabetic()).count() >= 2
    })
}

/// The alphabetic core of a token, with the AHB's punctuation peeled off.
fn core_of(w: &str) -> &str {
    w.trim_matches(|c: char| !c.is_alphabetic())
}

/// A word the column split across a line break, confirmed by the corpus.
///
/// `Nachrichtenempfänge r`, `Verwendungszeitra um`. No dictionary is needed: the
/// profiles are their own evidence, and the correct spelling appears in them
/// many times over while the fragment appears only where the wrap put it. The
/// joined form must be common *and* clearly beat the left fragment, which no
/// ordinary word sequence does — `Wirkarbeit und` would need the corpus to hold
/// `Wirkarbeitund`.
///
/// `xtask`'s importer repairs these against the whole AHB, which is the larger
/// corpus; what survives here is what even that could not confirm.
fn split_word(t: &str, vocab: &BTreeMap<String, usize>) -> bool {
    let w: Vec<&str> = t.split_whitespace().collect();
    w.windows(2).any(|p| {
        let (a, b) = (core_of(p[0]), core_of(p[1]));
        if a.chars().count() < 5 || b.chars().count() > 5 || b.is_empty() {
            return false;
        }
        if !a.ends_with(char::is_lowercase) || !b.starts_with(char::is_lowercase) {
            return false;
        }
        if !a.chars().all(char::is_alphabetic) || !b.chars().all(char::is_alphabetic) {
            return false;
        }
        let seen = vocab.get(&format!("{a}{b}")).copied().unwrap_or(0);
        seen >= 3 && seen > 2 * vocab.get(a).copied().unwrap_or(0)
    })
}

/// Every alphabetic word in every shipped condition, with how often it occurs.
fn condition_vocabulary() -> BTreeMap<String, usize> {
    let mut vocab: BTreeMap<String, usize> = BTreeMap::new();
    for (_, v) in profiles() {
        for text in conditions(&v).values() {
            for w in text.split_whitespace() {
                let w = w.trim_matches(|c: char| !c.is_alphabetic());
                if !w.is_empty() && w.chars().all(char::is_alphabetic) {
                    *vocab.entry(w.to_owned()).or_default() += 1;
                }
            }
        }
    }
    vocab
}

/// Which damage signals a condition text carries.
fn signals(t: &str, vocab: &BTreeMap<String, usize>) -> Vec<&'static str> {
    let mut out = Vec::new();
    if split_word(t, vocab) {
        out.push("split word");
    }
    if has_duplicated_phrase(t) {
        out.push("duplicated phrase");
    }
    if ends_on_conjunction(t) {
        out.push("ends on a conjunction");
    }
    if unbalanced_parens(t) {
        out.push("unbalanced parentheses");
    }
    if prose_bleed(t) {
        out.push("prose bleed");
    }
    out
}

/// Every damaged condition across all profiles.
fn damaged(reviewed: &str) -> BTreeMap<Site, Vec<&'static str>> {
    let mut accepted = BTreeMap::new();
    for row in reviewed.lines().skip(1) {
        let fields: [&str; 7] = row
            .split('\t')
            .collect::<Vec<_>>()
            .try_into()
            .expect("reviewed columns");
        let [profile, id, signal, digest, page, reason, text] = fields;
        assert!(page.parse::<usize>().is_ok_and(|p| p > 0) && !reason.is_empty());
        assert!(
            accepted
                .insert(
                    (profile.to_owned(), id.to_owned()),
                    (signal, digest, page, text)
                )
                .is_none()
        );
    }
    let mut out = BTreeMap::new();
    let vocab = condition_vocabulary();
    for (label, v) in profiles() {
        for (key, text) in conditions(&v) {
            let site = (label.clone(), key);
            let signals = signals(&text, &vocab);
            if let Some((signal, digest, page, expected)) = accepted.remove(&site) {
                assert_eq!(
                    v["source"]["sha256"].as_str(),
                    Some(digest),
                    "{site:?} AHB p. {page}"
                );
                assert_eq!(text, expected, "{site:?} AHB p. {page}");
                assert_eq!(
                    signals,
                    signal.split_terminator('|').collect::<Vec<_>>(),
                    "{site:?} AHB p. {page}"
                );
            } else if !signals.is_empty() {
                out.insert(site, signals);
            }
        }
    }
    assert!(
        accepted.is_empty(),
        "missing reviewed conditions: {:?}",
        accepted.keys()
    );
    out
}

const REVIEWED: &str = include_str!("../fixtures/condition-readings.tsv");

/// A predecessor may carry a retired PID in its own MIG's Z13 reference list.
fn field_findings(
    profile: &str,
    mig: &MigProfile,
    ahb: &AhbProfile,
    overview: &BTreeMap<String, Vec<String>>,
    source: &serde_json::Value,
) -> Vec<String> {
    let segments: BTreeMap<_, _> = mig
        .segments()
        .into_iter()
        .chain(&mig.envelope)
        .map(|seg| (seg.nr.as_str(), seg))
        .collect();
    let handbook = match &mig.track {
        Some(track) => format!("{} AHB {track}", mig.message_type),
        None => format!("{} AHB", mig.message_type),
    };
    let mut pids: BTreeSet<_> = overview
        .get(&handbook)
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    if mig.valid_until.is_some() {
        for seg in segments.values().filter(|s| s.tag == "RFF") {
            if seg
                .locate("1153", 0)
                .is_some_and(|(_, _, q)| q.codes.iter().any(|c| c.code == "Z13"))
                && let Some((_, _, reference)) = seg.locate("1154", 0)
            {
                pids.extend(reference.codes.iter().map(|c| c.code.clone()));
            }
        }
    }
    let mut findings = Vec::new();
    for af in &ahb.anwendungsfaelle {
        // APERAK's named columns use local selectors registered in sources.json.
        let pid_ok = if let Some(named) = source.get("pids") {
            af.pid.is_some() && af.pid.map(u64::from) == named[&af.name].as_u64()
        } else {
            match af.pid {
                Some(pid) => pids.contains(&pid.to_string()),
                None => mig.pid_exempt,
            }
        };
        let column = af.pid.map_or_else(|| af.name.clone(), |p| p.to_string());
        if !pid_ok {
            findings.push(format!("{profile} PID {column}"));
        }
        for el in &af.elements {
            let place = || {
                format!(
                    "{profile} {column} Nr {} DE {} occurrence {}",
                    el.nr, el.de, el.occurrence
                )
            };
            let Some((_, _, layout)) = segments
                .get(el.nr.as_str())
                .and_then(|s| s.locate(&el.de, el.occurrence))
            else {
                findings.push(format!("{}: data element absent from MIG", place()));
                continue;
            };
            if layout.is_closed_code_list() {
                for code in el.operands.iter().filter_map(|op| op.code.as_deref()) {
                    if !layout.codes.iter().any(|c| c.code == code) {
                        findings.push(format!("{}: code {code} absent from MIG", place()));
                    }
                }
            }
        }
    }
    findings
}

#[test]
fn every_structured_field_matches_its_published_inventory() {
    let root = profiles_root();
    let overview: serde_json::Value = read_json(root.join("pid-overview.json"));
    let handbooks = serde_json::from_value(overview["ahbs"].clone()).unwrap();
    let sources: serde_json::Value = read_json(root.join("sources.json"));
    let mut findings = Vec::new();
    for (dir, source) in sources["profiles"].as_object().unwrap() {
        let mig = read_json(root.join(dir).join("mig.json"));
        let ahb = read_json(root.join(dir).join("ahb.json"));
        findings.extend(field_findings(dir, &mig, &ahb, &handbooks, source));
    }
    assert!(findings.is_empty(), "{}", findings.join("\n"));
}

#[test]
fn a_corrupt_pid_code_or_de_fails_independently_of_the_prose_budget() {
    let dir = "quotes/fv20261001";
    let root = profiles_root().join(dir);
    let mig = read_json(root.join("mig.json"));
    let mut ahb: AhbProfile = read_json(root.join("ahb.json"));
    ahb.anwendungsfaelle.truncate(1);
    let af = &mut ahb.anwendungsfaelle[0];
    af.pid = Some(10000);
    af.elements
        .iter_mut()
        .find(|e| e.de == "0062")
        .unwrap()
        .de
        .remove(0);
    af.elements
        .iter_mut()
        .find(|e| e.de == "0065")
        .unwrap()
        .operands[0]
        .code = Some("QUOT".into());
    let overview: serde_json::Value = read_json(profiles_root().join("pid-overview.json"));
    let handbooks = serde_json::from_value(overview["ahbs"].clone()).unwrap();
    let errors = field_findings(dir, &mig, &ahb, &handbooks, &serde_json::Value::Null);
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert!(errors.iter().any(|e| e.contains("PID 10000")));
    assert!(errors.iter().any(|e| e.contains("DE 062 ")));
    assert!(errors.iter().any(|e| e.contains("code QUOT ")));
}

// ------------------------------------------------------------------- tests

/// The one unconditional failure: a rule nobody can read.
#[test]
fn no_rule_cites_a_condition_whose_text_was_lost() {
    let mut missing: Vec<String> = Vec::new();
    let mut captured = 0usize;
    let mut citations = 0usize;
    for (label, v) in profiles() {
        let have = conditions(&v);
        captured += have.len();
        let want = cited(&v);
        citations += want.len();
        for key in want {
            if !have.contains_key(&key) {
                missing.push(format!("{label} [{key}]"));
            }
        }
    }
    println!("condition citations: {citations}, conditions captured: {captured}");
    assert!(
        missing.is_empty(),
        "{} rule(s) cite a Bedingung whose text the extraction lost, so the rule \
         cannot be read at all: {missing:?}",
        missing.len()
    );
}

/// Distinct conditions with unadjudicated extraction signals.
const DAMAGE_BUDGET: usize = 0;

#[test]
fn condition_damage_stays_within_budget() {
    let dmg = damaged(REVIEWED);
    for ((profile, id), signals) in &dmg {
        println!("{profile} condition [{id}]: {}", signals.join(", "));
    }
    println!("distinct conditions     : {}", dmg.len());
    assert_eq!(dmg.len(), DAMAGE_BUDGET, "{dmg:?}");
}

#[test]
fn a_printed_anomaly_requires_its_exact_review() {
    let mut rows: Vec<_> = REVIEWED.lines().collect();
    let index = rows
        .iter()
        .skip(1)
        .position(|row| {
            row.split('\t')
                .nth(2)
                .is_some_and(|signal| !signal.is_empty())
        })
        .unwrap()
        + 1;
    rows.remove(index);
    assert_eq!(damaged(&rows.join("\n")).len(), DAMAGE_BUDGET + 1);
}

#[test]
fn no_muss_or_soll_rests_on_unread_damaged_text() {
    let dmg = damaged(REVIEWED);
    let mut gated: BTreeSet<Site> = BTreeSet::new();
    for (label, v) in profiles() {
        let mine: BTreeSet<&String> = dmg
            .keys()
            .filter(|(r, _)| r == &label)
            .map(|(_, k)| k)
            .collect();
        if mine.is_empty() {
            continue;
        }
        let mut exprs = BTreeSet::new();
        collect_status_expressions(&v["anwendungsfaelle"], &mut exprs);
        for e in exprs {
            let head = e.trim_start();
            if !(head.starts_with("Muss")
                || head.starts_with("Soll")
                || head.starts_with("M ")
                || head.starts_with("S ")
                || head == "M"
                || head == "S")
            {
                continue;
            }
            let mut refs = BTreeSet::new();
            collect_citations(&serde_json::Value::String(e.clone()), &mut refs);
            for r in refs {
                if mine.contains(&r) {
                    gated.insert((label.clone(), r));
                }
            }
        }
    }

    assert!(
        gated.is_empty(),
        "binding rules depend on unread text: {gated:?}"
    );
}

fn collect_status_expressions(v: &serde_json::Value, out: &mut BTreeSet<String>) {
    match v {
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_status_expressions(x, out)),
        serde_json::Value::Object(o) => {
            for (k, val) in o {
                if matches!(k.as_str(), "operand" | "status")
                    && let Some(s) = val.as_str()
                {
                    out.insert(s.to_owned());
                }
                collect_status_expressions(val, out);
            }
        }
        _ => {}
    }
}

/// The gap that is *downstream* of extraction: a condition whose text survived
/// intact but which the evaluator cannot read as what it says.
///
/// A `Wenn … DExxxx … vorhanden` Bedingung is a statement about an element's
/// **value**. When [`Voraussetzung::parse`] falls back to the segment's mere
/// presence, the rule fires for messages the element does not select; when it
/// does not parse at all, the rule is not evaluated. Both directions are wrong,
/// and neither announces itself.
#[test]
fn element_value_conditions_are_read_as_values() {
    let mut total = 0usize;
    let mut as_value = 0usize;
    let mut as_presence = 0usize;
    let mut unparsed: Vec<String> = Vec::new();

    for (label, v) in profiles() {
        for (key, text) in conditions(&v) {
            if !mentions_de(&text) || !text.to_lowercase().starts_with("wenn ") {
                continue;
            }
            total += 1;
            match Voraussetzung::parse(&text) {
                // Each of these inspects the named element, including a product in a code list.
                Some(
                    Voraussetzung::ElementValue { .. }
                    | Voraussetzung::ElementShape { .. }
                    | Voraussetzung::InCodeList(_)
                    | Voraussetzung::Z32ArticleShape { .. }
                    | Voraussetzung::PriceRange(_)
                    | Voraussetzung::PeriodStart(_)
                    | Voraussetzung::MatchingBundleObject { .. }
                    | Voraussetzung::PeriodArticlePair { .. }
                    | Voraussetzung::ProductValueRequired,
                ) => {
                    as_value += 1;
                }
                Some(_) => as_presence += 1,
                None => unparsed.push(format!("{label} [{key}]")),
            }
        }
    }
    println!(
        "DE-referencing Wenn-conditions: {total} — as element value: {as_value}, \
         as segment presence: {as_presence}, unparsed: {}",
        unparsed.len()
    );
    assert!(
        total >= 200,
        "found only {total} DE-referencing conditions — the corpus or the shape \
         changed and this measurement is looking at nothing"
    );
    // A clause that names a data element is about that element. Reading it as
    // the segment around it answers a different question and fires the rule
    // for messages the element never selected — „Wenn im selben SG12 NAD
    // DE3124 nicht vorhanden" becomes „no NAD at all", which is false in
    // almost every message and so inverts the rule. `Voraussetzung::parse`
    // returns `None` where it cannot read the element, and `None` permits.
    assert_eq!(
        as_presence, 0,
        "{as_presence} DE-referencing conditions are read as the mere presence \
         of their segment; that is the wrong question and it fires for messages \
         the element does not select. Read the element, or return `None` and let \
         it permit"
    );
    assert!(
        as_value >= ELEMENT_VALUE_FLOOR,
        "only {as_value} of {total} DE-referencing conditions parse as an element \
         value (floor {ELEMENT_VALUE_FLOOR}); {as_presence} fall back to segment \
         presence and {} do not parse. A rule read as segment presence fires for \
         messages the element does not select, and one that does not parse is \
         never evaluated — both are silent.",
        unparsed.len()
    );
    assert!(
        as_value <= ELEMENT_VALUE_FLOOR + 15,
        "element-value coverage rose to {as_value} — good; raise \
         ELEMENT_VALUE_FLOOR to match so the guard keeps its grip"
    );
}

/// Profile-and-condition pairs where the parser reads the named data element.
const ELEMENT_VALUE_FLOOR: usize = 459;

/// Whether the text names a data element (`DE` followed by digits).
fn mentions_de(t: &str) -> bool {
    t.match_indices("DE").any(|(i, _)| {
        t[i + 2..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })
}

#[test]
#[ignore = "diagnostic: prints what the evaluator cannot read"]
fn sample_unparsed() {
    let mut seen = BTreeSet::new();
    let mut n = 0;
    for (label, v) in profiles() {
        for (key, text) in conditions(&v) {
            if !mentions_de(&text) || !text.to_lowercase().starts_with("wenn ") {
                continue;
            }
            if !seen.insert(text.clone()) {
                continue;
            }
            if Voraussetzung::parse(&text).is_none() && n < 25 {
                n += 1;
                println!(
                    "{label} [{key}] {}",
                    &text.chars().take(150).collect::<String>()
                );
            }
        }
    }
}

/// A binding place contributes once to the total and once to each distinct unread prerequisite it cites.
fn unread_prerequisites(status: &str, conditions: &BTreeMap<String, String>) -> BTreeSet<String> {
    use edi_energy::profile::conditions::{ConditionKind, Status, is_precondition};
    let Some(expression) = Status::parse(status).and_then(|status| status.expr) else {
        return BTreeSet::new();
    };
    expression
        .cited()
        .into_iter()
        .filter(|id| ConditionKind::of(id) == ConditionKind::Voraussetzung)
        .filter(|id| {
            conditions
                .get(*id)
                .is_none_or(|text| is_precondition(text) && Voraussetzung::parse(text).is_none())
        })
        .map(str::to_owned)
        .collect()
}

#[derive(Default)]
struct UnreadInventory {
    by_condition: BTreeMap<Site, usize>,
    by_pid: BTreeMap<String, usize>,
    places: usize,
}

impl UnreadInventory {
    fn record(&mut self, label: &str, profile: &serde_json::Value) {
        let conditions = conditions(profile);
        for case in profile["anwendungsfaelle"].as_array().unwrap() {
            let rows = case["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|row| row["status"].as_array().into_iter().flatten())
                .filter_map(serde_json::Value::as_str)
                .filter(|status| status.starts_with("Muss"));
            let operands = case["elements"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|element| element["operands"].as_array().into_iter().flatten())
                .filter_map(|operand| operand["operand"].as_str())
                .filter(|status| matches!(status.split_whitespace().next(), Some("X" | "M")));
            let mut gated = 0;
            for status in rows.chain(operands) {
                self.places += 1;
                let unread = unread_prerequisites(status, &conditions);
                gated += usize::from(!unread.is_empty());
                for id in unread {
                    *self.by_condition.entry((label.to_owned(), id)).or_default() += 1;
                }
            }
            if gated > 0 {
                let pid = case["pid"].as_u64().map_or_else(
                    || {
                        case["name"]
                            .as_str()
                            .expect("a column without a PID has a name")
                            .to_owned()
                    },
                    |pid| pid.to_string(),
                );
                *self.by_pid.entry(format!("{label} {pid}")).or_default() += gated;
            }
        }
    }

    fn rows(&self) -> BTreeSet<String> {
        self.by_condition
            .iter()
            .map(|((profile, id), count)| format!("{profile}\t{id}\t{count}"))
            .collect()
    }
}

#[test]
fn replacing_an_unread_gate_preserves_the_total_but_names_the_changed_condition() {
    let measure = |status| {
        let mut inventory = UnreadInventory::default();
        inventory.record(
            "example/fv",
            &serde_json::json!({"conditions": {},
            "anwendungsfaelle": [{"pid": 55001, "rows": [{"status": [status]}]}]}),
        );
        inventory
    };
    let before = measure("Muss [1] ∧ [1] ∧ [2]");
    let after = measure("Muss [1] ∧ [3]");
    assert_eq!(before.by_pid, after.by_pid);
    assert_eq!(before.by_pid["example/fv 55001"], 1);
    let old = before.rows();
    let new = after.rows();
    assert_eq!(
        new.difference(&old).collect::<Vec<_>>(),
        ["example/fv\t3\t1"]
    );
    assert_eq!(
        old.difference(&new).collect::<Vec<_>>(),
        ["example/fv\t2\t1"]
    );
}

#[test]
fn the_silent_permit_is_measured_per_pruefidentifikator() {
    let mut inventory = UnreadInventory::default();
    for (profile, value) in profiles() {
        inventory.record(&profile, &value);
    }
    let per_pid = &inventory.by_pid;
    let places = inventory.places;
    let total: usize = per_pid.values().sum();

    let mut worst: Vec<(&String, &usize)> = per_pid.iter().collect();
    worst.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    println!(
        "binding places gated by an unreadable Voraussetzung: {total} of {places}, \
         in {} of the shipped Anwendungsfälle. Worst:",
        per_pid.len()
    );
    for (key, n) in worst.iter().take(15) {
        println!("  {n:>4}  {key}");
    }

    assert!(
        places > 20_000,
        "found only {places} binding places — the corpus or the shape changed \
         and this measurement is looking at nothing"
    );
    let expected: BTreeSet<_> = include_str!("../fixtures/unread-prerequisites.tsv")
        .lines()
        .map(str::to_owned)
        .collect();
    let actual = inventory.rows();
    if actual != expected {
        for row in actual.difference(&expected) {
            println!("observed: {row}");
        }
        for row in expected.difference(&actual) {
            println!("recorded: {row}");
        }
        panic!("unread prerequisite inventory differs from the reviewed fixture");
    }
    assert_eq!(
        total, SILENT_PERMIT_BUDGET,
        "review the per-PID changes and pin the measured residual"
    );
}

/// Binding places gated by a Voraussetzung nothing can read.
///
/// The budget only falls. It is not the count of unreadable Bedingungen: one
/// of those can gate many places in one Anwendungsfall and none in the next,
/// which is why the figure that matters is per place and is reported per PID.
const SILENT_PERMIT_BUDGET: usize = 965;
