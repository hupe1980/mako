//! `cargo xtask validate-profiles` — the committed profiles are consistent.
//!
//! `import-profiles --check` proves a profile against its source PDF, but only
//! where the document mirror is. This runs everywhere: it holds the profile
//! files against `sources.json`, against each other and against the mirror's
//! tracked document manifest.
//!
//! - every `sources.json` entry has a directory with `mig.json` and `ahb.json`,
//!   and every profile directory is in `sources.json`;
//! - `message_type`, `release`, `valid_from`, `valid_until` and `ahb_version`
//!   agree between the files and the manifest entry;
//! - per message type and track the validity windows neither overlap nor leave
//!   a gap, and exactly one is open-ended;
//! - Prüfidentifikatoren are five digits, unique within a profile, and a code
//!   the previous release carried is still there unless [`RETIRED_PIDS`]
//!   explains its absence;
//! - every AHB row names a segment `Nr` the MIG structure has, and every column
//!   lists `UNH`;
//! - every `[n]` a status expression or an operand cites has its Bedingung text;
//! - every status and operand that cites a Bedingung reads as an expression,
//!   bar the truncations [`crate::profile_expressions::ALLOWLIST_FILE`] records;
//! - every Formatbedingung `[9xx]` and Zeitpunktangabe `[UBn]` a binding
//!   operand cites has an evaluator in `edi_energy::profile::formatbedingung`,
//!   except certificate names (`[967]`), which mako carries as free text;
//! - every profile on a regular Anwendungszeitpunkt states the
//!   `publikationsdatum` Allgemeine Festlegungen 6.1d Kap. 2.5 expects for it; a
//!   date off that timetable is admitted only with a `publikation_quelle` that
//!   names the BNetzA Mitteilung, and no publication falls on or after its
//!   `valid_from`;
//! - each source names the pinned extractor and the tracked PDF digest.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

const PROFILES_DIR: &str = "crates/edi-energy/profiles";
const MIRROR_MANIFEST: &str = "regulatories/bdew-mako/manifest.json";

/// Prüfidentifikatoren BDEW retired: (message type, track suffix, PID, the
/// first profile without it, why).
///
/// A PID that vanishes between two releases and is not listed here is an
/// import regression. The profile it names must be the one that drops it: the
/// release a PID leaves decides how long a process created under the previous
/// one can still receive it, so a wrong release in this list is a wrong
/// statement about which messages may still arrive.
const RETIRED_PIDS: &[(&str, &str, u32, &str, &str)] = &[
    (
        "ORDERS",
        "",
        17003,
        "fv20261001",
        "dropped by ORDERS AHB 1.1b (Anwendungszeitpunkt 01.10.2026); AHB 1.1a (fv20260401) still publishes it — Beauftragung zur Änderung der Technik (Messlokationsänderung Gas)",
    ),
    (
        "ORDERS",
        "",
        17114,
        "fv20261001",
        "dropped by ORDERS AHB 1.1b (Anwendungszeitpunkt 01.10.2026); AHB 1.1a (fv20260401) Kap. 4.2.2, S. 28 still publishes it, NB an ÜNB — Anforderung der bilanzierten Menge",
    ),
    (
        "IFTSTA",
        "",
        21015,
        "fv20261001",
        "withdrawn by IFTSTA AHB 2.1 Änd-ID 27061 (01.10.2026)",
    ),
    (
        "IFTSTA",
        "",
        21024,
        "fv20261001",
        "withdrawn by IFTSTA AHB 2.1 (01.10.2026) — Messstellenumbau, Änderungshistorie",
    ),
    (
        "IFTSTA",
        "",
        21026,
        "fv20261001",
        "withdrawn by IFTSTA AHB 2.1 (01.10.2026) — Messstellenumbau, Änderungshistorie",
    ),
    (
        "ORDRSP",
        "",
        19115,
        "fv20261001",
        "withdrawn by ORDRSP AHB 1.1b (01.10.2026) — Ablehnung Anforderung bilanzierte Menge",
    ),
];

/// The findings for the Prüfidentifikatoren `vanished` between the profiles
/// `a` and `b` (directory names, `<type>/fv<yyyymmdd>`) of one `ty`/`suffix`
/// chain: each must be listed in `retired` under `b`'s release.
fn vanished_pid_errors(
    ty: &str,
    suffix: &str,
    a: &str,
    b: &str,
    vanished: &BTreeSet<u32>,
    retired: &[(&str, &str, u32, &str, &str)],
) -> Vec<String> {
    let release_of = |dir: &str| dir.rsplit('/').next().unwrap_or(dir).to_owned();
    let mut errors = Vec::new();
    for pid in vanished {
        let entry = retired
            .iter()
            .find(|(t, s, p, _, _)| *t == ty && *s == suffix && p == pid);
        match entry {
            None => errors.push(format!(
                "{b}: Prüfidentifikator {pid} of {a} is gone — an import regression unless BDEW retired it (then list it in RETIRED_PIDS)"
            )),
            Some((_, _, _, gone_from, _)) if *gone_from != release_of(b) => errors.push(format!(
                "RETIRED_PIDS says {ty}{suffix} {pid} is gone from {gone_from}, but {b} is the first profile without it — {a} still publishes it"
            )),
            Some(_) => {}
        }
    }
    errors
}

#[derive(Deserialize)]
struct Sources {
    profiles: BTreeMap<String, Source>,
}

#[derive(Deserialize)]
struct Source {
    release: String,
    #[serde(default)]
    track: Option<String>,
    valid_from: String,
    #[serde(default)]
    valid_until: Option<String>,
    #[serde(default)]
    publikationsdatum: Option<String>,
    /// The BNetzA Mitteilung that published these documents, when the
    /// publication does not fall on the Kap. 2.5 timetable.
    ///
    /// Required exactly then: a date that matches the entailment needs no
    /// source because the Festlegung *is* the source, and a date that does not
    /// is either a deviation somebody can point at or a typo. Naming the
    /// Mitteilung is what separates the two.
    publikation_quelle: Option<String>,
    ahb_version: String,
    mig: String,
    ahb: String,
}

#[derive(Deserialize)]
struct Mig {
    schema_version: u32,
    message_type: String,
    release: String,
    #[serde(default)]
    track: Option<String>,
    valid_from: String,
    #[serde(default)]
    valid_until: Option<String>,
    #[serde(default)]
    publikationsdatum: Option<String>,
    ahb_version: String,
    source: FileSource,
    structure: Vec<serde_json::Value>,
    #[serde(default)]
    envelope: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Ahb {
    schema_version: u32,
    message_type: String,
    release: String,
    ahb_version: String,
    source: FileSource,
    anwendungsfaelle: Vec<Anwendungsfall>,
}

use edi_energy::profile::model::Source as FileSource;

#[derive(Deserialize)]
struct Anwendungsfall {
    #[serde(default)]
    pid: Option<u32>,
    name: String,
    rows: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(default)]
    nr: Option<String>,
    #[serde(default)]
    before: Option<String>,
}

#[derive(Deserialize)]
struct Manifest {
    files: BTreeMap<String, ManifestEntry>,
}

#[derive(Deserialize)]
struct ManifestEntry {
    #[serde(default)]
    sha256: Option<String>,
}

pub(super) fn check_source_stamp(
    version: Option<&str>,
    sha: Option<&str>,
    expected: Option<&str>,
) -> Result<(), String> {
    let pin = crate::import_profiles::PDFTOTEXT_VERSION;
    if version != Some(pin) {
        return Err(format!(
            "recorded pdftotext {}; workspace requires {pin}",
            version.unwrap_or("<missing>")
        ));
    }
    let digest = sha.ok_or("missing PDF SHA-256")?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("invalid PDF SHA-256".into());
    }
    if digest != expected.ok_or("missing expected PDF digest")? {
        return Err("PDF SHA-256 differs from the registered digest".into());
    }
    Ok(())
}

/// Each X/M operand counts once, even if its expression cites several conditions.
#[derive(Default)]
struct FormatCoverage {
    operands: usize,
    incomplete: usize,
    free_text: usize,
    by_id: BTreeMap<String, usize>,
    unchecked: BTreeMap<String, usize>,
}

impl FormatCoverage {
    fn record(
        &mut self,
        dir: &str,
        ahb: &serde_json::Value,
        tags: &BTreeMap<String, String>,
    ) -> BTreeSet<String> {
        use edi_energy::profile::formatbedingung::{
            is_message_sequence, is_registered, supports_pricat_article,
        };
        let kind = ahb["message_type"].as_str().unwrap_or_default();
        let release = ahb["release"].as_str().unwrap_or_default();
        let ahb_version = ahb["ahb_version"].as_str().unwrap_or_default();
        let mut errors = BTreeSet::new();
        for af in ahb["anwendungsfaelle"].as_array().into_iter().flatten() {
            let pid = af["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
            for el in af["elements"].as_array().into_iter().flatten() {
                let nr = el["nr"].as_str().unwrap_or("?");
                let de = el["de"].as_str().unwrap_or("?");
                let tag = tags.get(nr).map_or("?", String::as_str);
                for op in el["operands"].as_array().into_iter().flatten() {
                    let text = op["operand"].as_str().unwrap_or_default();
                    if !matches!(text.split_whitespace().next(), Some("X" | "M")) {
                        continue;
                    }
                    let ids = format_ids(text);
                    if ids.is_empty() {
                        continue;
                    }
                    self.operands += 1;
                    let mut complete = true;
                    for id in ids {
                        *self.by_id.entry(id.clone()).or_default() += 1;
                        let supported = match id.as_str() {
                            "911" => is_message_sequence(kind, release, ahb_version, tag, de),
                            "941" => {
                                supports_pricat_article(kind, release, ahb_version, pid, tag, de)
                            }
                            _ => is_registered(&id),
                        };
                        if supported {
                            continue;
                        }
                        complete = false;
                        if id == "967"
                            && tag == "FTX"
                            && de == "4440"
                            && matches!(kind, "ORDERS" | "REQOTE" | "UTILMD")
                        {
                            self.free_text += 1;
                        } else {
                            *self.unchecked.entry(id.clone()).or_default() += 1;
                            errors.insert(format!(
                                "{dir}: PID {} Nr {nr} {tag} DE {de} has no evaluator for Formatbedingung [{id}]",
                                af["pid"]
                            ));
                        }
                    }
                    self.incomplete += usize::from(!complete);
                }
            }
        }
        errors
    }

    fn report(&self) {
        eprintln!(
            "Formatbedingungen: {}/{} binding operands fully evaluated; {} certificate-name operands carried as free text [967]",
            self.operands - self.incomplete,
            self.operands,
            self.free_text,
        );
        for (id, count) in &self.unchecked {
            eprintln!("  [{id}] {count} binding operands without an evaluator");
        }
    }
}

/// The Formatbedingungen and Zeitpunktangaben an operand expression cites.
///
/// `[UB1]`–`[UB3]` are in because Allgemeine Festlegungen 6.1d Kap. 3.8 defines
/// them as expressions over `[931]`–`[935]`: they constrain a value exactly as
/// a `[9xx]` does, and leaving them out of the ratchet would leave 1 220
/// binding places outside it.
fn format_ids(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find(']') else { break };
        let id = &rest[..close];
        rest = &rest[close + 1..];
        let numbered =
            id.len() == 3 && id.starts_with('9') && id.bytes().all(|b| b.is_ascii_digit());
        let zeitpunkt =
            id.len() == 3 && id.starts_with("UB") && id.ends_with(|c: char| c.is_ascii_digit());
        if numbered || zeitpunkt {
            out.insert(id.to_owned());
        }
    }
    out
}

/// Every segment `Nr` in a MIG structure.
/// Every code a Bedingung names is a code the profile itself admits.
///
/// A Bedingung reads „Wenn SG4 ERC+Z29 vorhanden." — it *conditions* something
/// on a code, so that code has to appear in some Anwendungsfall's operand list
/// for that segment. The two are printed in different columns of the same AHB
/// table, so a parse that loses one keeps the other and the profile stays
/// internally inconsistent in a way nothing else notices: the condition text is
/// never evaluated against a message, while the operand list *is* — a dropped
/// code turns into „the Prüfschablone admits no such code" at validation time.
///
/// APERAK AHB 1.0 breaks `SG4 ERC` DE 9321 across a page and lost eleven codes
/// that way, `Z29` among them, while conditions `[5]` and `[9]`–`[13]` went on
/// citing six of them.
///
/// Two shapes are out of scope and skipped rather than reported:
///
/// - a `Hinweis:` naming a value carried by *another* message type
///   („Wert aus BGM+Z33 DE1004 der IFTSTA"), which this profile cannot hold;
/// - a segment whose qualifier the AHB leaves free — COMDIS `SG3 AJT` DE 4465
///   takes its codes from the EBD named beside it, so the AHB prints a bare
///   `X` and the profile admits no code list to check against.
fn codes_cited_by_conditions_exist(dir: &str, ahb: &serde_json::Value, mig: &Mig) -> Vec<String> {
    let mut out = Vec::new();
    let Some(conditions) = ahb.get("conditions").and_then(|v| v.as_object()) else {
        return out;
    };

    // Segment `Nr` → tag, from the MIG's Nachrichtenstruktur.
    let mut tag_of: BTreeMap<String, String> = BTreeMap::new();
    collect_tags(&mig.structure, &mut tag_of);

    // Tag → (codes admitted anywhere, whether any operand is free-form).
    let mut per_tag: BTreeMap<String, (BTreeSet<String>, bool)> = BTreeMap::new();
    for af in ahb
        .get("anwendungsfaelle")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        for el in af
            .get("elements")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let Some(tag) = el
                .get("nr")
                .and_then(|v| v.as_str())
                .and_then(|nr| tag_of.get(nr))
            else {
                continue;
            };
            let entry = per_tag.entry(tag.clone()).or_default();
            for op in el
                .get("operands")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                match op.get("code").and_then(|v| v.as_str()) {
                    Some(c) => {
                        entry.0.insert(c.to_owned());
                    }
                    None => entry.1 = true,
                }
            }
        }
    }

    for (id, text) in conditions {
        let Some(text) = text.as_str() else { continue };
        if text.trim_start().starts_with("Hinweis") {
            continue;
        }
        for (tag, code) in cited_codes(text) {
            let Some((admitted, free_form)) = per_tag.get(&tag) else {
                continue;
            };
            if *free_form || admitted.is_empty() || admitted.contains(&code) {
                continue;
            }
            out.push(format!(
                "{dir}: Bedingung [{id}] cites {tag}+{code}, which no Anwendungsfall admits — {text}"
            ));
        }
    }
    out
}

/// Every element rule names a data element its segment's MIG layout has, at
/// that occurrence.
///
/// The AHB parser reads a row as a data-element row by its shape — three
/// capitals and four digits. A description that wraps onto a line opening the
/// same way (`EEG 2014 §38`, the text of `ZG6`) once opened a phantom DE
/// `2014` in UTILMD Strom `SG4 STS+7`, and every code row after it — `ZG9`,
/// `ZH0`, `ZH1` on 55038 and 55611 — landed there without a code. Such a rule
/// is unrepresentable in the message, so the profile refuses what the AHB
/// admits.
fn elements_sit_in_their_segment<'a>(
    dir: &str,
    ahb: &serde_json::Value,
    mig: impl Iterator<Item = &'a serde_json::Value>,
) -> Vec<String> {
    fn layouts(node: &serde_json::Value, out: &mut BTreeMap<String, Vec<String>>) {
        if let (Some(nr), Some(elements)) = (
            node.get("nr").and_then(|v| v.as_str()),
            node.get("elements").and_then(|v| v.as_array()),
        ) {
            let mut ids = Vec::new();
            for el in elements {
                match el.get("components").and_then(|v| v.as_array()) {
                    Some(c) if !c.is_empty() => ids.extend(
                        c.iter()
                            .filter_map(|c| c.get("id").and_then(|v| v.as_str()))
                            .map(ToOwned::to_owned),
                    ),
                    _ => ids.extend(el.get("id").and_then(|v| v.as_str()).map(ToOwned::to_owned)),
                }
            }
            out.insert(nr.to_owned(), ids);
        }
        for key in ["children", "segments"] {
            for child in node
                .get(key)
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                layouts(child, out);
            }
        }
    }
    let mut by_nr = BTreeMap::new();
    for node in mig {
        layouts(node, &mut by_nr);
    }
    let mut out = BTreeSet::new();
    for af in ahb
        .get("anwendungsfaelle")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        for el in af
            .get("elements")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let (Some(nr), Some(de)) = (
                el.get("nr").and_then(|v| v.as_str()),
                el.get("de").and_then(|v| v.as_str()),
            ) else {
                continue;
            };
            let Some(layout) = by_nr.get(nr) else {
                continue;
            };
            let occ = el.get("occurrence").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            if layout.iter().filter(|id| *id == de).count() <= occ {
                out.insert(format!(
                    "{dir}: segment {nr} has no DE {de} (occurrence {occ}) in its MIG layout, \
                     yet an AHB element rule sits under it — a misread row"
                ));
            }
        }
    }
    out.into_iter().collect()
}

/// Walk the MIG structure, recording each segment node's `nr` → `tag`.
fn collect_tags(nodes: &[serde_json::Value], out: &mut BTreeMap<String, String>) {
    for n in nodes {
        if let (Some(nr), Some(tag)) = (
            n.get("nr").and_then(|v| v.as_str()),
            n.get("tag").and_then(|v| v.as_str()),
        ) {
            out.insert(nr.to_owned(), tag.to_owned());
        }
        if let Some(children) = n.get("children").and_then(|v| v.as_array()) {
            collect_tags(children, out);
        }
        if let Some(children) = n.get("segments").and_then(|v| v.as_array()) {
            collect_tags(children, out);
        }
    }
}

/// The `TAG+CODE` pairs a Bedingung text names.
///
/// A trailing `/` list (`AJT+A01/A04/A06`) names several under one tag.
fn cited_codes(text: &str) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c != '+' || i < 3 {
            continue;
        }
        // A three-letter uppercase segment tag directly before the `+`, and
        // nothing alphanumeric before it.
        if !chars[i - 3..i].iter().all(|c| c.is_ascii_uppercase()) {
            continue;
        }
        if i >= 4 && chars[i - 4].is_ascii_alphanumeric() {
            continue;
        }
        let tag: String = chars[i - 3..i].iter().collect();
        let mut j = i + 1;
        let mut cur = String::new();
        while j < chars.len() {
            let ch = chars[j];
            if ch.is_ascii_alphanumeric() {
                cur.push(ch);
            } else if (ch == '/' || ch == ' ') && !cur.is_empty() {
                out.insert((tag.clone(), std::mem::take(&mut cur)));
                // A space ends the list unless a `/` continues it.
                if ch == ' ' && chars.get(j + 1) != Some(&'/') {
                    break;
                }
            } else {
                break;
            }
            j += 1;
        }
        if !cur.is_empty() {
            out.insert((tag.clone(), cur));
        }
    }
    out
}

fn nrs(nodes: &[serde_json::Value], out: &mut BTreeSet<String>) {
    for n in nodes {
        if let Some(nr) = n.get("nr").and_then(|v| v.as_str()) {
            out.insert(nr.to_owned());
        }
        if let Some(children) = n.get("children").and_then(|v| v.as_array()) {
            nrs(children, out);
        }
    }
}

/// One profile's window and Prüfidentifikatoren: (dir, valid_from, valid_until, pids).
type Span = (String, time::Date, Option<time::Date>, BTreeSet<u32>);

/// The `publikationsdatum` Allgemeine Festlegungen 6.1d Kap. 2.5 *expects* for a
/// profile applying on `valid_from`, or `None` where neither timetable covers it.
///
/// Kap. 2.5.1 and Kap. 2.5.2 set one timetable each and there are only two: a release
/// applying **01.10.** has its consulted documents published **01.04.**, and one
/// applying **01.04.** publishes **01.10.** Six months is the Festlegung's own
/// schedule, so for a regular Anwendungszeitpunkt the date is not observed — it
/// is *entailed*, and a stored value that disagrees is a typo in one of the two
/// fields.
///
/// **The schedule is the expectation, not the definition.** A release may be
/// given a different Umsetzungszeitraum by the BNetzA Mitteilung that publishes
/// it. Read as a definition, this function would call such a release a typo and
/// refuse the import it exists to protect. So a stated date that deviates is
/// admitted when the entry names that Mitteilung in `publikation_quelle` —
/// „Mitteilung Nr. `<n>`“ or its bundesnetzagentur.de page, see
/// [`names_a_mitteilung`] — and only then.
///
/// An ausserordentliche release — mako carries 01.01.2026 and 06.06.2025 — sits
/// outside both timetables for the same reason and is admitted on the same
/// terms: state the date the documents actually carry, and cite it.
///
/// This is also what makes a release lead time computable. While the field was
/// *derived*, a metric over it measured the Festlegung's schedule against
/// itself; observed and sourced, it is one half of the figure — the other half
/// is when a profile entered this repository, which is git's to answer.
fn entailed_publikationsdatum(valid_from: &str) -> Option<String> {
    let d = date(valid_from)?;
    match (d.month() as u8, d.day()) {
        (10, 1) => Some(format!("{}-04-01", d.year())),
        (4, 1) => Some(format!("{}-10-01", d.year() - 1)),
        _ => None,
    }
}

/// Whether `quelle` names a BNetzA Mitteilung: „Mitteilung Nr. `<n>`“ (the
/// form the Beschlusskammern title them with), or the Mitteilung's page on
/// bundesnetzagentur.de.
fn names_a_mitteilung(quelle: &str) -> bool {
    let q = quelle.trim();
    if q.starts_with("https://www.bundesnetzagentur.de/") && q.contains("Mitteilung") {
        return true;
    }
    q.match_indices("Mitteilung Nr.").any(|(i, m)| {
        q[i + m.len()..]
            .trim_start()
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })
}

/// The publication-date rule of Allgemeine Festlegungen 6.1d Kap. 2.5 for one
/// `sources.json` entry — see [`entailed_publikationsdatum`].
fn publication_errors(
    dir: &str,
    valid_from: &str,
    publikationsdatum: Option<&str>,
    quelle: Option<&str>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if let Some(q) = quelle
        && !names_a_mitteilung(q)
    {
        errors.push(format!(
            "{dir}: publikation_quelle {q:?} names no BNetzA Mitteilung. State it as \
             „Mitteilung Nr. <n>“ or by its bundesnetzagentur.de URL — a free string \
             separates a deviation from a typo no better than no source at all"
        ));
    }
    if quelle.is_some() && publikationsdatum.is_none() {
        errors.push(format!(
            "{dir}: publikation_quelle is set but publikationsdatum is not — the source \
             has no date to stand behind"
        ));
    }
    match (
        entailed_publikationsdatum(valid_from),
        publikationsdatum,
        quelle,
    ) {
        // On the Kap. 2.5 timetable: the Festlegung is the source.
        (Some(entailed), Some(stated), _) if stated == entailed => {}
        // Off it, and sourced: a deviation somebody can point at. Whether the
        // source names a Mitteilung is checked above.
        (_, Some(_), Some(_)) => {}
        // Off it, unsourced: indistinguishable from a typo, so refused.
        (Some(entailed), Some(stated), None) => errors.push(format!(
            "{dir}: publikationsdatum {stated} is not the {entailed} that Allgemeine \
             Festlegungen 6.1d Kap. 2.5 expects for a release applying {}. If the release \
             was given a different Umsetzungszeitraum, name the BNetzA Mitteilung that \
             published it in `publikation_quelle`; otherwise one of the two dates is a typo",
            valid_from,
        )),
        (None, Some(stated), None) => errors.push(format!(
            "{dir}: valid_from {} falls on neither Kap. 2.5 timetable, so publikationsdatum \
             {stated} is not entailed by anything. State the Mitteilung that published it \
             in `publikation_quelle`, or remove the date",
            valid_from,
        )),
        // Expected by the timetable and simply missing.
        (Some(entailed), None, _) => errors.push(format!(
            "{dir}: valid_from {} is a regular Anwendungszeitpunkt, so Allgemeine \
             Festlegungen 6.1d Kap. 2.5 expects its publikationsdatum on {entailed} — state it",
            valid_from,
        )),
        (None, None, _) => {}
    }

    // A release cannot bind before it is published, whatever the timetable.
    if let (Some(stated), Some(pub_d), Some(from_d)) = (
        publikationsdatum,
        publikationsdatum.and_then(date),
        date(valid_from),
    ) && pub_d >= from_d
    {
        errors.push(format!(
            "{dir}: publikationsdatum {stated} is not before valid_from {} — a release \
             cannot take effect before the documents describing it exist",
            valid_from,
        ));
    }
    errors
}

fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))
}

fn date(s: &str) -> Option<time::Date> {
    let f = time::macros::format_description!("[year]-[month]-[day]");
    time::Date::parse(s, &f).ok()
}

/// The candidates tree against the binding profiles.
///
/// A Konsultationsfassung is never binding (constitution II): under
/// `profiles/` `build.rs` would embed it as a selectable Release of the
/// published crate. So no `candidate.json` and no candidate-marked entry
/// (`status`, `against`) may sit there; every `candidates/` entry names a
/// `<type>/<fv>` the binding profiles do not, loads as a candidate
/// (`Konsultationsfassung`, a SHA-256 per consultation PDF), and every
/// candidate directory is in `candidates/sources.json`. Candidates are exempt
/// from the binding checks above by being named here and nowhere else.
fn candidate_errors(
    profiles: &Path,
    candidates: &Path,
    mirror: &BTreeMap<String, ManifestEntry>,
) -> Vec<String> {
    let mut errors = Vec::new();
    let mut binding: BTreeSet<String> = BTreeSet::new();
    match load::<serde_json::Value>(&profiles.join("sources.json")) {
        Ok(v) => {
            for (dir, entry) in v["profiles"].as_object().into_iter().flatten() {
                binding.insert(dir.clone());
                for key in ["status", "against", "candidate"] {
                    if entry.get(key).is_some() {
                        errors.push(format!(
                            "profiles/sources.json {dir}: `{key}` marks a candidate — a \
                             Konsultationsfassung belongs in candidates/, never among the binding profiles"
                        ));
                    }
                }
            }
        }
        Err(e) => errors.push(e),
    }
    for ty in std::fs::read_dir(profiles).into_iter().flatten().flatten() {
        for fv in std::fs::read_dir(ty.path()).into_iter().flatten().flatten() {
            if fv.path().join("candidate.json").exists() {
                errors.push(format!(
                    "{}: a candidate.json under the embedded profiles would ship a \
                     Konsultationsfassung as a selectable Release — move it to candidates/",
                    fv.path().display()
                ));
            }
        }
    }
    if !candidates.exists() {
        return errors;
    }
    let listed =
        match load::<crate::import_profiles::CandidateSources>(&candidates.join("sources.json")) {
            Ok(sources) => sources.candidates,
            Err(error) => {
                errors.push(error);
                BTreeMap::new()
            }
        };
    for (dir, entry) in &listed {
        let (message, fv) = match crate::import_profiles::profile_directory(dir) {
            Ok(parts) => parts,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        if binding.contains(dir) {
            errors.push(format!(
                "candidates/{dir}: is also a binding profile — a Formatversion is a candidate or binding, never both"
            ));
        }
        if entry.status != edi_energy::candidate::KONSULTATIONSFASSUNG {
            errors.push(format!(
                "candidates/sources.json {dir}: status {} — a candidate is a Konsultationsfassung",
                entry.status
            ));
        }
        match edi_energy::candidate::Candidate::load_dir(&candidates.join(dir)) {
            Err(error) => errors.push(format!("candidates/{dir}: {error}")),
            Ok(candidate) => {
                let manifest = candidate.manifest();
                if manifest.fv != fv
                    || manifest.message_type != message.to_ascii_uppercase()
                    || manifest.against != entry.against
                    || !binding.contains(&format!("{message}/{}", manifest.against))
                {
                    errors.push(format!("candidates/{dir}: candidate.json must identify the listed consultation and binding comparison target"));
                }
                let profile = candidate.profile();
                for (kind, source, filename, digest) in [
                    (
                        "mig",
                        &profile.mig.source,
                        &entry.source.mig,
                        &entry.mig_sha256,
                    ),
                    (
                        "ahb",
                        &profile.ahb.source,
                        &entry.source.ahb,
                        &entry.ahb_sha256,
                    ),
                ] {
                    if let Some(entry) = mirror.get(filename)
                        && entry.sha256.as_deref() != Some(digest.as_str())
                    {
                        errors.push(format!("candidates/{dir}/{kind}.json: {filename} has a different digest in the mirror manifest"));
                    }
                    if &source.file != filename {
                        errors.push(format!("candidates/{dir}: {kind} source filename differs from candidates/sources.json"));
                    }
                    if let Err(error) = check_source_stamp(
                        source.pdftotext.as_deref(),
                        source.sha256.as_deref(),
                        Some(digest),
                    ) {
                        errors.push(format!("candidates/{dir}/{kind}.json: {error}"));
                    }
                }
            }
        }
    }
    for ty in std::fs::read_dir(candidates)
        .into_iter()
        .flatten()
        .flatten()
    {
        for fv in std::fs::read_dir(ty.path()).into_iter().flatten().flatten() {
            let dir = format!(
                "{}/{}",
                ty.file_name().to_string_lossy(),
                fv.file_name().to_string_lossy()
            );
            if fv.path().join("candidate.json").exists() && !listed.contains_key(&dir) {
                errors.push(format!("candidates/{dir}: not in candidates/sources.json"));
            }
        }
    }
    errors
}

pub fn run(workspace_root: &str) -> bool {
    let root = Path::new(workspace_root);
    let profiles = root.join(PROFILES_DIR);
    let mut errors: Vec<String> = Vec::new();

    let sources: Sources = match load(&profiles.join("sources.json")) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return false;
        }
    };
    let manifest = match load::<Manifest>(&root.join(MIRROR_MANIFEST)) {
        Ok(manifest) => manifest.files,
        Err(error) => {
            eprintln!("error: {error}");
            return false;
        }
    };
    let allowed = crate::profile_expressions::allowlist(root);
    let bless = std::env::var_os("BLESS_PROFILE_EXPRESSIONS").is_some();
    let mut found_expressions = crate::profile_expressions::Ledger::new();
    let mut coverage = FormatCoverage::default();

    errors.extend(candidate_errors(
        &profiles,
        &root.join(crate::import_profiles::CANDIDATES_DIR),
        &manifest,
    ));

    // Directories ↔ sources.json.
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    for ty in std::fs::read_dir(&profiles).into_iter().flatten().flatten() {
        if !ty.path().is_dir() {
            continue;
        }
        for fv in std::fs::read_dir(ty.path()).into_iter().flatten().flatten() {
            if fv.path().join("mig.json").is_file() || fv.path().join("ahb.json").is_file() {
                dirs.insert(format!(
                    "{}/{}",
                    ty.file_name().to_string_lossy(),
                    fv.file_name().to_string_lossy()
                ));
            }
        }
    }
    for dir in &dirs {
        if !sources.profiles.contains_key(dir) {
            errors.push(format!("{dir}: profile directory is not in sources.json"));
        }
    }

    // (message type, track) → [(dir, from, until, pids)]
    let mut chains: BTreeMap<(String, String), Vec<Span>> = BTreeMap::new();

    for (dir, src) in &sources.profiles {
        let (ty, fv) = match crate::import_profiles::profile_directory(dir) {
            Ok(p) => p,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };

        errors.extend(publication_errors(
            dir,
            &src.valid_from,
            src.publikationsdatum.as_deref(),
            src.publikation_quelle.as_deref(),
        ));
        let message_type = ty.to_ascii_uppercase();
        let mig: Mig = match load(&profiles.join(dir).join("mig.json")) {
            Ok(m) => m,
            Err(e) => {
                errors.push(format!("{dir}: {e}"));
                continue;
            }
        };
        let ahb_path = profiles.join(dir).join("ahb.json");
        let ahb: Ahb = match load(&ahb_path) {
            Ok(a) => a,
            Err(e) => {
                errors.push(format!("{dir}: {e}"));
                continue;
            }
        };
        // Every `[n]` a status or an operand cites has its Bedingung text. The
        // importer refuses to write a profile that fails this, but only where
        // the document mirror is; the committed file is what ships.
        match load::<serde_json::Value>(&ahb_path) {
            Ok(raw) => {
                let missing = crate::import_profiles::unresolved_conditions(&raw);
                if !missing.is_empty() {
                    errors.push(format!(
                        "{dir}: {} Bedingungen are cited but have no text: {:?}",
                        missing.len(),
                        missing.iter().take(20).collect::<Vec<_>>()
                    ));
                }
                let malformed = crate::profile_expressions::malformed(&raw);
                if !malformed.is_empty() {
                    found_expressions.insert(dir.clone(), malformed.clone());
                }
                if !bless {
                    errors.extend(crate::profile_expressions::compare(
                        dir, &malformed, &allowed,
                    ));
                }
                errors.extend(codes_cited_by_conditions_exist(dir, &raw, &mig));
                errors.extend(elements_sit_in_their_segment(
                    dir,
                    &raw,
                    mig.structure.iter().chain(&mig.envelope),
                ));
                let mut tags = BTreeMap::new();
                collect_tags(&mig.structure, &mut tags);
                collect_tags(&mig.envelope, &mut tags);
                errors.extend(coverage.record(dir, &raw, &tags));
            }
            Err(e) => errors.push(format!("{dir}: {e}")),
        }
        let mut e = |msg: String| errors.push(format!("{dir}: {msg}"));
        if mig.schema_version != 2 || ahb.schema_version != 2 {
            e("schema_version must be 2".into());
        }
        if mig.message_type != message_type || ahb.message_type != message_type {
            e(format!(
                "message_type {:?}/{:?} does not match the directory",
                mig.message_type, ahb.message_type
            ));
        }
        if mig.release != src.release || ahb.release != src.release {
            e(format!(
                "release {:?}/{:?} does not match sources.json {:?}",
                mig.release, ahb.release, src.release
            ));
        }
        if mig.track != src.track {
            e(format!(
                "track {:?} does not match sources.json {:?}",
                mig.track, src.track
            ));
        }
        if mig.valid_from != src.valid_from || mig.valid_until != src.valid_until {
            e("valid_from/valid_until do not match sources.json".into());
        }
        // `import-profiles` copies this across, but it only proves the copy
        // where the document mirror is — and the mirror is gitignored, so on a
        // CI checkout that comparison skips. Here it runs everywhere.
        if mig.publikationsdatum != src.publikationsdatum {
            e(format!(
                "publikationsdatum {:?} does not match sources.json {:?}",
                mig.publikationsdatum, src.publikationsdatum
            ));
        }
        if mig.ahb_version != src.ahb_version || ahb.ahb_version != src.ahb_version {
            e(format!(
                "ahb_version {:?}/{:?} does not match sources.json {:?}",
                mig.ahb_version, ahb.ahb_version, src.ahb_version
            ));
        }
        if mig.source.file != src.mig || ahb.source.file != src.ahb {
            e("source.file does not name the sources.json document".into());
        }
        let expected_fv = format!("fv{}", src.valid_from.replace('-', ""));
        if !fv.starts_with(&expected_fv) {
            e(format!(
                "directory {fv:?} does not start with {expected_fv:?} (valid_from {})",
                src.valid_from
            ));
        }
        for (what, file, stamp) in [
            ("mig", &src.mig, &mig.source),
            ("ahb", &src.ahb, &ahb.source),
        ] {
            if let Err(error) = check_source_stamp(
                stamp.pdftotext.as_deref(),
                stamp.sha256.as_deref(),
                manifest.get(file).and_then(|entry| entry.sha256.as_deref()),
            ) {
                e(format!("{what}.json source {file}: {error}"));
            }
        }

        // PIDs and rows.
        let mut all_nrs = BTreeSet::new();
        nrs(&mig.structure, &mut all_nrs);
        let unh = all_nrs.iter().next().cloned().unwrap_or_default();
        // The AHB tables list the interchange envelope too.
        nrs(&mig.envelope, &mut all_nrs);
        let mut pids: BTreeSet<u32> = BTreeSet::new();
        for af in &ahb.anwendungsfaelle {
            if let Some(pid) = af.pid {
                if !(10_000..=99_999).contains(&pid) {
                    e(format!(
                        "Anwendungsfall {:?}: Prüfidentifikator {pid} is not five digits",
                        af.name
                    ));
                }
                if !pids.insert(pid) {
                    e(format!("Prüfidentifikator {pid} appears twice"));
                }
            }
            let mut has_unh = false;
            for row in &af.rows {
                if let Some(nr) = row.nr.as_deref().or(row.before.as_deref()) {
                    if !all_nrs.contains(nr) {
                        e(format!(
                            "Anwendungsfall {:?}: row Nr {nr} is not in the MIG structure",
                            af.name
                        ));
                    }
                    if nr == unh {
                        has_unh = true;
                    }
                }
            }
            if !has_unh {
                e(format!("Anwendungsfall {:?} lists no UNH row", af.name));
            }
        }
        let Some(from) = date(&src.valid_from) else {
            e(format!("valid_from {:?} is not a date", src.valid_from));
            continue;
        };
        let until = src.valid_until.as_deref().and_then(date);
        if src.valid_until.is_some() && until.is_none() {
            e(format!("valid_until {:?} is not a date", src.valid_until));
        }
        chains
            .entry((message_type.clone(), src.track.clone().unwrap_or_default()))
            .or_default()
            .push((dir.clone(), from, until, pids));
    }

    // Continuity per chain.
    for ((ty, track), chain) in &mut chains {
        chain.sort_by_key(|(_, from, _, _)| *from);
        let suffix = if track.is_empty() { "" } else { "_gas" };
        for pair in chain.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            match a.2 {
                None => errors.push(format!("{}: is open-ended but {} follows it", a.0, b.0)),
                Some(until) => {
                    if until.next_day() != Some(b.1) {
                        errors.push(format!(
                            "{}: ends {} but {} starts {}",
                            a.0, until, b.0, b.1
                        ));
                    }
                }
            }
            let vanished: BTreeSet<u32> = a.3.difference(&b.3).copied().collect();
            errors.extend(vanished_pid_errors(
                ty,
                suffix,
                &a.0,
                &b.0,
                &vanished,
                RETIRED_PIDS,
            ));
        }
        if let Some(last) = chain.last()
            && last.2.is_some()
        {
            errors.push(format!(
                "{}: the newest {ty}{suffix} profile is not open-ended",
                last.0
            ));
        }
    }

    if bless {
        if let Err(e) = crate::profile_expressions::bless(root, found_expressions.clone()) {
            errors.push(format!("cannot write the expression ledger: {e}"));
        }
    }

    coverage.report();
    for e in &errors {
        eprintln!("error   {e}");
    }
    let (kinds, occurrences) = found_expressions.values().fold((0, 0), |(k, o), m| {
        (k + m.len(), o + m.values().sum::<usize>())
    });
    let mut worst: Vec<(&String, usize)> = found_expressions
        .iter()
        .map(|(dir, m)| (dir, m.values().sum::<usize>()))
        .collect();
    worst.sort_by_key(|(dir, n)| (std::cmp::Reverse(*n), dir.as_str()));
    eprintln!(
        "validate-profiles: {} profiles, {occurrences} truncated status expression(s) in {kinds} distinct shapes; worst {:?}; {} error(s)",
        sources.profiles.len(),
        worst.iter().take(5).collect::<Vec<_>>(),
        errors.len()
    );
    errors.is_empty()
}

#[cfg(test)]
mod tests {
    #[test]
    fn offline_provenance_requires_the_pin_and_a_matching_lowercase_digest() {
        let pin = crate::import_profiles::PDFTOTEXT_VERSION;
        let sha = "a".repeat(64);
        assert!(super::check_source_stamp(Some(pin), Some(&sha), Some(&sha)).is_ok());
        for (version, digest, manifest) in [
            (None, Some(sha.as_str()), Some(sha.as_str())),
            (Some("older"), Some(&sha), Some(&sha)),
            (Some(pin), None, Some(&sha)),
            (Some(pin), Some(&sha), None),
            (Some(pin), Some(&sha), Some("stale")),
            (Some(pin), Some(""), Some("")),
            (
                Some(pin),
                Some(&sha.to_uppercase()),
                Some(&sha.to_uppercase()),
            ),
        ] {
            assert!(super::check_source_stamp(version, digest, manifest).is_err());
        }
    }
    use super::{
        RETIRED_PIDS, elements_sit_in_their_segment, entailed_publikationsdatum, format_ids,
        publication_errors, vanished_pid_errors,
    };

    /// An element rule under a data element its segment does not have is a
    /// misread AHB row (UTILMD Strom `SG4 STS+7`: a phantom DE `2014` holding
    /// `ZG9`/`ZH0`/`ZH1`), and is refused; the layout's own DE passes.
    #[test]
    fn an_element_rule_outside_its_segment_layout_is_refused() {
        let mig = serde_json::json!({
            "nr": "00033", "tag": "STS",
            "elements": [
                { "id": "C601", "components": [{ "id": "9015" }] },
                { "id": "C556", "components": [{ "id": "9013" }] },
            ],
        });
        let ahb = |de: &str| {
            serde_json::json!({ "anwendungsfaelle": [{ "elements": [
                { "nr": "00033", "de": de, "operands": [{ "operand": "X" }] },
            ]}]})
        };
        let errors = elements_sit_in_their_segment("utilmd/x", &ahb("2014"), [&mig].into_iter());
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("no DE 2014"));
        assert!(
            elements_sit_in_their_segment("utilmd/x", &ahb("9013"), [&mig].into_iter()).is_empty()
        );
    }

    /// A retired PID must name the release that drops it. ORDERS 17114 is
    /// published by AHB 1.1a (fv20260401, Kap. 4.2.2) and gone from AHB 1.1b
    /// (fv20261001); naming fv20260401 would tell every reader that a process
    /// created under that release can no longer receive it.
    #[test]
    fn a_retired_pid_that_names_the_wrong_release_is_refused() {
        let vanished: std::collections::BTreeSet<u32> = [17_114].into();
        let wrong = [("ORDERS", "", 17_114, "fv20260401", "wrong release")];
        let errors = vanished_pid_errors(
            "ORDERS",
            "",
            "orders/fv20260401",
            "orders/fv20261001",
            &vanished,
            &wrong,
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("orders/fv20261001 is the first profile without it"));

        assert!(
            vanished_pid_errors(
                "ORDERS",
                "",
                "orders/fv20260401",
                "orders/fv20261001",
                &vanished,
                RETIRED_PIDS,
            )
            .is_empty()
        );
        let unlisted = vanished_pid_errors(
            "ORDERS",
            "",
            "orders/fv20260401",
            "orders/fv20261001",
            &[17_999].into(),
            RETIRED_PIDS,
        );
        assert!(unlisted[0].contains("import regression"), "{unlisted:?}");
    }

    #[test]
    fn every_binding_operand_counts_once_and_every_unchecked_rule_is_visible() {
        let profiles = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join(super::PROFILES_DIR);
        let sources: super::Sources = super::load(&profiles.join("sources.json")).unwrap();
        let mut coverage = super::FormatCoverage::default();
        for dir in sources.profiles.keys() {
            let raw = super::load(&profiles.join(dir).join("ahb.json")).unwrap();
            let mig: super::Mig = super::load(&profiles.join(dir).join("mig.json")).unwrap();
            let mut tags = std::collections::BTreeMap::new();
            super::collect_tags(&mig.structure, &mut tags);
            super::collect_tags(&mig.envelope, &mut tags);
            assert!(coverage.record(dir, &raw, &tags).is_empty(), "{dir}");
        }
        assert_eq!(coverage.by_id.len(), 53);
        assert_eq!(coverage.operands, 6966);
        for (id, expected) in [("911", 140), ("941", 4), ("952", 86), ("967", 24)] {
            assert_eq!(coverage.by_id[id], expected, "[{id}]");
        }
        assert_eq!(coverage.incomplete, 24);
        assert_eq!(coverage.free_text, 24);
        assert!(coverage.unchecked.is_empty());
    }

    #[test]
    fn coverage_distinguishes_fully_evaluated_operands_from_partial_ones() {
        let mut coverage = super::FormatCoverage::default();
        let ahb = serde_json::json!({"anwendungsfaelle":[{"pid":1,"elements":[{
            "nr":"00001","de":"7140","operands":[
                {"operand":"X [950] ∧ [950] ∧ [952] ∨ [967]"},
                {"operand":"M [950]"}, {"operand":"Soll [952]"}, {"operand":"X [1]"}
            ]
        }]}]});
        assert_eq!(coverage.record("test", &ahb, &Default::default()).len(), 1);
        assert_eq!(coverage.free_text, 0);
        assert_eq!(coverage.operands, 2);
        assert_eq!(coverage.incomplete, 1);
        assert_eq!(coverage.by_id["950"], 2);
        assert_eq!(coverage.by_id["952"], 1);
        assert!(!coverage.unchecked.contains_key("952"));
        assert_eq!(coverage.unchecked["967"], 1);
    }

    #[test]
    fn a_registered_context_rule_at_an_unsupported_place_fails_the_import() {
        let mut coverage = super::FormatCoverage::default();
        let ahb = serde_json::json!({
            "message_type": "PRICAT", "release": "unknown", "ahb_version": "2.1",
            "anwendungsfaelle": [{"pid": 27001, "elements": [{
                "nr": "00001", "de": "7140", "operands": [{"operand": "X [941] ∧ [911]"}]
            }]}]
        });
        let tags = [("00001".to_owned(), "LIN".to_owned())].into();
        assert_eq!(coverage.record("pricat/unknown", &ahb, &tags).len(), 2);
        assert_eq!(coverage.incomplete, 1);
        let mut new_edition = ahb;
        new_edition["anwendungsfaelle"][0]["elements"][0]["de"] = "1082".into();
        new_edition["anwendungsfaelle"][0]["elements"][0]["operands"][0]["operand"] =
            "X [911]".into();
        assert_eq!(
            coverage.record("pricat/unknown", &new_edition, &tags).len(),
            1
        );
    }

    #[test]
    fn only_a_nine_hundred_number_or_a_ub_constrains_a_value() {
        let ids = format_ids("X [914] ∧ [937] [22] ∨ [2000] ∧ [1P0..1] [UB1]");
        assert_eq!(
            ids.into_iter().collect::<Vec<_>>(),
            vec!["914".to_owned(), "937".to_owned(), "UB1".to_owned()]
        );
    }

    /// Allgemeine Festlegungen 6.1d Kap. 2.5.1 — a release applying **01.10.** has
    /// its consulted documents published **01.04.** of the same year.
    #[test]
    fn an_october_release_publishes_in_april_of_the_same_year() {
        assert_eq!(
            entailed_publikationsdatum("2026-10-01").as_deref(),
            Some("2026-04-01")
        );
    }

    /// Kap. 2.5.2 — a release applying **01.04.** publishes **01.10.** of the year
    /// before. The year decrement is the half a six-month subtraction written by
    /// hand gets wrong.
    #[test]
    fn an_april_release_publishes_in_october_of_the_year_before() {
        assert_eq!(
            entailed_publikationsdatum("2026-04-01").as_deref(),
            Some("2025-10-01")
        );
    }

    /// An ausserordentliche release sits outside both timetables, so nothing is
    /// entailed and the profile states no `publikationsdatum` rather than a
    /// guessed one. mako carries two: 01.01.2026 and 06.06.2025.
    #[test]
    fn an_ausserordentliche_release_entails_no_publication_date() {
        assert_eq!(entailed_publikationsdatum("2026-01-01"), None);
        assert_eq!(entailed_publikationsdatum("2025-06-06"), None);
    }

    /// The input a passing run would never show: a date six months off in the
    /// wrong direction still reads as plausible, and only the timetable says
    /// which of the pair is wrong.
    #[test]
    fn a_plausible_wrong_date_is_not_what_the_timetable_entails() {
        // Naively "valid_from minus six months" with the year left alone.
        assert_ne!(
            entailed_publikationsdatum("2026-04-01").as_deref(),
            Some("2026-10-01")
        );
        // An unparseable date entails nothing rather than defaulting.
        assert_eq!(entailed_publikationsdatum("not-a-date"), None);
    }

    /// Every arm of the publication rule, by the entry that reaches it.
    mod publication {
        use super::publication_errors;

        const NR_58: &str = "BNetzA Mitteilung Nr. 58 (01.10.2026)";

        fn refused(valid_from: &str, stated: Option<&str>, quelle: Option<&str>) -> bool {
            !publication_errors("utilmd/fvX", valid_from, stated, quelle).is_empty()
        }

        #[test]
        fn a_date_on_the_timetable_needs_no_source() {
            assert!(!refused("2026-10-01", Some("2026-04-01"), None));
            assert!(!refused("2027-04-01", Some("2026-10-01"), None));
        }

        #[test]
        fn a_date_off_the_timetable_is_admitted_when_a_mitteilung_published_it() {
            assert!(!refused("2027-10-01", Some("2026-10-01"), Some(NR_58)));
            assert!(!refused(
                "2027-10-01",
                Some("2026-10-01"),
                Some(
                    "https://www.bundesnetzagentur.de/DE/Beschlusskammern/BK06/BK6_83_Zug_Mess/\
                     835_mitteilungen_datenformate/Mitteilung_58/Mitteilung_Nr_58.html"
                ),
            ));
            // An ausserordentliche Veröffentlichung, off both timetables.
            assert!(!refused("2026-01-01", Some("2025-12-11"), Some(NR_58)));
        }

        #[test]
        fn a_date_off_the_timetable_without_a_source_is_refused() {
            assert!(refused("2027-10-01", Some("2026-10-01"), None));
            assert!(refused("2026-01-01", Some("2025-12-11"), None));
        }

        /// The source is what separates a deviation from a typo, so a string
        /// that names no Mitteilung separates nothing.
        #[test]
        fn a_source_that_names_no_mitteilung_is_refused() {
            for quelle in [
                "x",
                "",
                "  ",
                "BDEW",
                "Mitteilung",
                "Nr. 58",
                "https://example.org/58",
            ] {
                assert!(
                    refused("2027-10-01", Some("2026-10-01"), Some(quelle)),
                    "publikation_quelle {quelle:?} names no BNetzA Mitteilung"
                );
            }
        }

        #[test]
        fn a_regular_anwendungszeitpunkt_without_its_date_is_refused() {
            assert!(refused("2026-10-01", None, None));
            assert!(refused("2026-10-01", None, Some(NR_58)));
        }

        #[test]
        fn an_extraordinary_release_may_state_no_date() {
            assert!(!refused("2026-01-01", None, None));
        }

        /// A source with no date to source is a field nothing reads.
        #[test]
        fn a_source_without_a_date_is_refused() {
            assert!(refused("2026-01-01", None, Some(NR_58)));
        }

        #[test]
        fn a_publication_on_or_after_its_anwendungszeitpunkt_is_refused() {
            assert!(refused("2027-10-01", Some("2027-10-01"), Some(NR_58)));
            assert!(refused("2027-10-01", Some("2027-11-01"), Some(NR_58)));
        }
    }

    /// A Konsultationsfassung is a candidate and never binding: under
    /// `profiles/` it would be embedded as a selectable Release, so it lives in
    /// `candidates/`, named as such, with its consultation PDFs' SHA-256.
    mod candidates {
        use super::super::candidate_errors;
        use std::path::{Path, PathBuf};

        const MIG: &str =
            include_str!("../../crates/edi-energy/profiles/utilmd/fv20261001/mig.json");
        const AHB: &str =
            include_str!("../../crates/edi-energy/profiles/utilmd/fv20261001/ahb.json");

        fn tree(name: &str) -> PathBuf {
            let root = std::env::temp_dir()
                .join(format!("xtask-candidates-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("profiles")).expect("tempdir");
            std::fs::write(
                root.join("profiles/sources.json"),
                r#"{"profiles":{"utilmd/fv20261001":{"release":"S2.2","valid_from":"2026-10-01","ahb_version":"2.2","mig":"m.pdf","ahb":"a.pdf"}}}"#,
            )
            .expect("write");
            root
        }

        fn candidate(root: &Path, dir: &str, status: &str, sha: &str) {
            let out = root.join("candidates").join(dir);
            std::fs::create_dir_all(&out).expect("dir");
            for (kind, filename, document) in [("mig", "km.pdf", MIG), ("ahb", "ka.pdf", AHB)] {
                let mut doc: serde_json::Value = serde_json::from_str(document).unwrap();
                doc["source"]["file"] = filename.into();
                doc["source"]["sha256"] = sha.into();
                std::fs::write(out.join(format!("{kind}.json")), doc.to_string()).unwrap();
            }
            std::fs::write(
                out.join("candidate.json"),
                serde_json::json!({
                    "message_type": "UTILMD", "fv": dir.split('/').nth(1),
                    "status": status, "against": "fv20261001",
                    "sources": [{ "file": "km.pdf", "sha256": sha }, { "file": "ka.pdf", "sha256": sha }],
                    "changed_pids": [55001], "added_pids": [], "removed_pids": [],
                })
                .to_string(),
            )
            .expect("write");
            std::fs::write(
                root.join("candidates/sources.json"),
                serde_json::json!({ "candidates": { dir: {
                    "status": status, "against": "fv20261001", "release": "S2.2",
                    "valid_from": "2027-04-01", "ahb_version": "2.3",
                    "mig": "km.pdf", "ahb": "ka.pdf", "mig_sha256": sha, "ahb_sha256": sha,
                }}})
                .to_string(),
            )
            .expect("write");
        }

        fn errors(root: &Path) -> Vec<String> {
            candidate_errors(
                &root.join("profiles"),
                &root.join("candidates"),
                &Default::default(),
            )
        }

        #[test]
        fn a_well_formed_candidate_outside_the_profiles_passes() {
            let root = tree("ok");
            candidate(
                &root,
                "utilmd/fv20270401",
                "Konsultationsfassung",
                &"a".repeat(64),
            );
            assert_eq!(errors(&root), Vec::<String>::new());
        }

        #[test]
        fn a_candidate_requires_the_reviewed_hashes_and_target() {
            let root = tree("registered-digests");
            candidate(
                &root,
                "utilmd/fv20270401",
                "Konsultationsfassung",
                &"a".repeat(64),
            );
            let mirror = std::collections::BTreeMap::from([(
                "ka.pdf".into(),
                super::super::ManifestEntry {
                    sha256: Some("b".repeat(64)),
                },
            )]);
            let conflicts =
                candidate_errors(&root.join("profiles"), &root.join("candidates"), &mirror);
            assert!(
                conflicts
                    .iter()
                    .any(|error| error.contains("ka.pdf") && error.contains("mirror manifest"))
            );
            let registry = root.join("candidates/sources.json");
            let original = std::fs::read(&registry).unwrap();
            for field in ["mig_sha256", "ahb_sha256", "against"] {
                let mut doc: serde_json::Value = serde_json::from_slice(&original).unwrap();
                doc["candidates"]["utilmd/fv20270401"][field] = "other".into();
                std::fs::write(&registry, doc.to_string()).unwrap();
                assert!(!errors(&root).is_empty(), "{field}");
            }
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn a_candidate_under_the_embedded_profiles_is_refused() {
            let root = tree("embedded");
            let dir = root.join("profiles/utilmd/fv20270401");
            std::fs::create_dir_all(&dir).expect("dir");
            std::fs::write(dir.join("candidate.json"), "{}").expect("write");
            assert!(
                errors(&root).iter().any(|e| e.contains("candidate.json")),
                "{:?}",
                errors(&root)
            );
        }

        #[test]
        fn a_binding_entry_marked_as_a_candidate_is_refused() {
            let root = tree("marked");
            std::fs::write(
                root.join("profiles/sources.json"),
                r#"{"profiles":{"utilmd/fv20270401":{"status":"Konsultationsfassung","release":"S2.3","valid_from":"2027-04-01","ahb_version":"2.3","mig":"m.pdf","ahb":"a.pdf"}}}"#,
            )
            .expect("write");
            assert!(
                errors(&root)
                    .iter()
                    .any(|e| e.contains("utilmd/fv20270401")),
                "{:?}",
                errors(&root)
            );
        }

        #[test]
        fn a_candidate_that_is_also_binding_is_refused() {
            let root = tree("both");
            candidate(
                &root,
                "utilmd/fv20261001",
                "Konsultationsfassung",
                &"a".repeat(64),
            );
            assert!(
                errors(&root).iter().any(|e| e.contains("binding")),
                "{:?}",
                errors(&root)
            );
        }

        #[test]
        fn a_candidate_without_its_status_or_digest_is_refused() {
            let root = tree("status");
            candidate(&root, "utilmd/fv20270401", "binding", &"a".repeat(64));
            assert!(!errors(&root).is_empty());
            let root = tree("digest");
            candidate(&root, "utilmd/fv20270401", "Konsultationsfassung", "abc");
            assert!(!errors(&root).is_empty());
        }

        #[test]
        fn a_candidate_directory_not_in_its_sources_is_refused() {
            let root = tree("orphan");
            candidate(
                &root,
                "utilmd/fv20270401",
                "Konsultationsfassung",
                &"a".repeat(64),
            );
            std::fs::write(root.join("candidates/sources.json"), r#"{"candidates":{}}"#)
                .expect("write");
            assert!(
                errors(&root)
                    .iter()
                    .any(|e| e.contains("not in candidates/sources.json")),
                "{:?}",
                errors(&root)
            );
        }
    }
}
