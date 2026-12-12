//! Generate binding MIG and AHB profiles from verified BDEW PDFs with the pinned Poppler.
//! `--profile <type>/<fv>` selects a registered profile. `--check` compares generated
//! files byte for byte. A full-set check with an empty mirror verifies recorded provenance.
//!
//! `--candidate <type>/<fv>` writes the consultation profile and its PID delta under
//! `candidates/`, outside the binding profiles embedded in the published crate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bdew::{self, ahb, mig};

const PROFILES_DIR: &str = "crates/edi-energy/profiles";
const MIRROR_DIR: &str = "regulatories/bdew-mako";
/// The candidates tree: Konsultationsfassungen, loaded at runtime only.
pub const CANDIDATES_DIR: &str = "candidates";

/// `candidates/sources.json`.
#[derive(Debug, Deserialize)]
pub struct CandidateSources {
    pub candidates: BTreeMap<String, CandidateEntry>,
}

/// One Konsultationsfassung: the binding profile's fields, its status and the
/// binding Formatversion it is compared with.
#[derive(Debug, Clone, Deserialize)]
pub struct CandidateEntry {
    /// Always `Konsultationsfassung`.
    pub status: String,
    /// The binding Formatversion directory it is compared with (`fv20261001`).
    pub against: String,
    /// Digests of the reviewed consultation PDFs in the candidate registry.
    pub mig_sha256: String,
    pub ahb_sha256: String,
    #[serde(flatten)]
    pub source: Source,
}

#[derive(Debug, Deserialize)]
struct Sources {
    profiles: BTreeMap<String, Source>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Source {
    pub release: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    pub valid_from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publikationsdatum: Option<String>,
    pub ahb_version: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pid_exempt: bool,

    pub mig: String,
    pub ahb: String,
}

#[derive(Debug, Deserialize)]
struct Manifest {
    files: BTreeMap<String, ManifestEntry>,
}

#[derive(Debug, Deserialize)]
struct ManifestEntry {
    title: String,
    #[serde(default)]
    sha256: String,
}

pub(super) const PDFTOTEXT_VERSION: &str = include_str!("../pdftotext-version").trim_ascii();

#[derive(Default)]
struct Selection<'a> {
    check: bool,
    profile: Option<&'a str>,
    candidate: Option<&'a str>,
}

impl<'a> Selection<'a> {
    fn parse(args: &'a [String]) -> Result<Self, String> {
        let mut selected = Self::default();
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                "--check" if !selected.check => selected.check = true,
                "--profile" | "--candidate"
                    if selected.profile.is_none() && selected.candidate.is_none() =>
                {
                    let dir = args
                        .next()
                        .filter(|s| !s.is_empty() && !s.starts_with('-'))
                        .ok_or_else(|| format!("{arg} needs a profile directory"))?;
                    profile_directory(dir)?;
                    if arg == "--candidate" {
                        selected.candidate = Some(dir);
                    } else {
                        selected.profile = Some(dir);
                    }
                }
                _ => {
                    return Err(format!(
                        "unexpected import-profiles argument {arg:?}; use [--check] [--profile DIR | --candidate DIR]"
                    ));
                }
            }
        }
        Ok(selected)
    }
}

pub(super) fn profile_directory(dir: &str) -> Result<(&str, &str), String> {
    let (ty, fv) = dir.split_once('/').unwrap_or_default();
    let date = fv.strip_suffix("_gas").unwrap_or(fv).strip_prefix("fv");
    let format = time::macros::format_description!("[year][month][day]");
    if ty.is_empty()
        || !ty.bytes().all(|b| b.is_ascii_lowercase())
        || !date.is_some_and(|s| {
            s.len() == 8
                && s.bytes().all(|b| b.is_ascii_digit())
                && time::Date::parse(s, format).is_ok()
        })
    {
        return Err(format!(
            "invalid profile directory {dir:?}; expected <message>/fvYYYYMMDD with an optional _gas suffix"
        ));
    }
    Ok((ty, fv))
}

fn mirror_has_pdfs(mirror: &Path) -> Result<bool, String> {
    let entries = std::fs::read_dir(mirror).map_err(|e| format!("{}: {e}", mirror.display()))?;
    for entry in entries {
        let path = entry
            .map_err(|e| format!("{}: {e}", mirror.display()))?
            .path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn check_version(tool: &str, banner: &str) -> Result<(), String> {
    let version = banner
        .lines()
        .next()
        .and_then(|line| line.strip_prefix(&format!("{tool} version ")))
        .ok_or_else(|| format!("unrecognised {tool} version; expected {PDFTOTEXT_VERSION}"))?;
    if version != PDFTOTEXT_VERSION {
        return Err(format!(
            "{tool} version {version}; the workspace requires {PDFTOTEXT_VERSION}"
        ));
    }
    Ok(())
}

fn check_extractor() -> Result<(), String> {
    for tool in ["pdftotext", "pdftohtml"] {
        let output = std::process::Command::new(tool)
            .arg("-v")
            .output()
            .map_err(|e| format!("cannot run {tool} {PDFTOTEXT_VERSION}: {e}"))?;
        if !output.status.success() {
            return Err(format!("{tool} -v failed with {}", output.status));
        }
        check_version(tool, &String::from_utf8_lossy(&output.stderr))?;
    }
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Regenerate or compare the selected publications.
pub fn run(workspace_root: &str, args: &[String]) -> bool {
    match import(Path::new(workspace_root), args) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("import-profiles: {e}");
            false
        }
    }
}

fn import(root: &Path, args: &[String]) -> Result<(), String> {
    if args.iter().any(|arg| arg == "--from-docx") {
        return crate::docx_profiles::run(root, args);
    }
    let selected = Selection::parse(args)?;
    let mirror = root.join(MIRROR_DIR);
    let manifest: Manifest = read_json(&mirror.join("manifest.json"))?;
    let sources: Sources = read_json(&root.join(PROFILES_DIR).join("sources.json"))?;
    if let Some(dir) = selected.candidate {
        if sources.profiles.contains_key(dir) {
            return Err(format!("{dir} is already a binding profile"));
        }
        return import_candidate(root, dir, &sources, &manifest.files, selected.check);
    }
    if let Some(dir) = selected.profile
        && !sources.profiles.contains_key(dir)
    {
        return Err(format!(
            "unknown binding profile {dir:?}; see profiles/sources.json"
        ));
    }
    if selected.check && selected.profile.is_none() && !mirror_has_pdfs(&mirror)? {
        #[derive(Deserialize)]
        struct Document {
            source: edi_energy::profile::model::Source,
        }
        for (dir, src) in &sources.profiles {
            profile_directory(dir)?;
            for (kind, pdf) in [("mig", &src.mig), ("ahb", &src.ahb)] {
                let path = root
                    .join(PROFILES_DIR)
                    .join(dir)
                    .join(format!("{kind}.json"));
                let stamp = read_json::<Document>(&path)?.source;
                if &stamp.file != pdf {
                    return Err(format!(
                        "{}: expected PDF {pdf}, recorded {}",
                        path.display(),
                        stamp.file
                    ));
                }
                crate::validate_profiles::check_source_stamp(
                    stamp.pdftotext.as_deref(),
                    stamp.sha256.as_deref(),
                    manifest.files.get(pdf).map(|entry| entry.sha256.as_str()),
                )
                .map_err(|e| format!("{}: {e}", path.display()))?;
            }
        }
        eprintln!(
            "import-profiles --check: SKIP — no PDFs in the mirror (run `cargo xtask sync-regulatories --download`)"
        );
        return Ok(());
    }
    let selected_sources = || {
        sources
            .profiles
            .iter()
            .filter(|(dir, _)| selected.profile.is_none_or(|name| name == dir.as_str()))
    };
    for (dir, src) in selected_sources() {
        profile_directory(dir)?;
        mirror_path(root, &src.mig)?;
        mirror_path(root, &src.ahb)?;
    }
    check_extractor()?;
    let recorded = crate::profile_expressions::allowlist(root);
    let mut generated = Vec::new();
    for (dir, src) in selected_sources() {
        let (mig, ahb) = import_one(root, &manifest.files, dir, src, [None, None])?;
        let malformed = crate::profile_expressions::malformed(&ahb);
        let issues = crate::profile_expressions::compare(dir, &malformed, &recorded);
        if !issues.is_empty() {
            return Err(issues.join("\n"));
        }
        generated.push((dir, mig, ahb));
    }
    if selected
        .profile
        .is_none_or(|dir| dir.starts_with("pricat/"))
    {
        import_article_numbers(root, selected.check)?;
    }
    for (dir, mig, ahb) in generated {
        let out = root.join(PROFILES_DIR).join(dir);
        profile_files(
            &out,
            &mut [("mig.json", mig), ("ahb.json", ahb)],
            selected.check,
        )?;
        eprintln!("ok      {dir}");
    }
    Ok(())
}

fn profile_files(out: &Path, files: &mut [(&str, Value)], check: bool) -> Result<(), String> {
    let mut drift = Vec::new();
    if !check {
        std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    }
    for (name, value) in files {
        let path = out.join(*name);
        // Workspace feature unification can enable serde_json's insertion-order maps.
        value.sort_all_objects();
        let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())? + "\n";
        if check {
            if let Err(error) = compare_profile_file(&path, &text, value) {
                drift.push(error);
            }
        } else {
            std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    if drift.is_empty() {
        Ok(())
    } else {
        Err(drift.join("\n"))
    }
}

fn compare_profile_file(path: &Path, generated: &str, doc: &Value) -> Result<(), String> {
    let current = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if current == generated {
        return Ok(());
    }
    if doc.pointer("/source/pdftotext").is_some() {
        let parsed = serde_json::from_str::<Value>(&current).ok();
        let recorded = parsed
            .as_ref()
            .and_then(|v| v.pointer("/source/pdftotext"))
            .and_then(Value::as_str);
        if recorded != Some(PDFTOTEXT_VERSION) {
            return Err(format!(
                "{}: recorded pdftotext {}; running {}",
                path.display(),
                recorded.unwrap_or("<missing>"),
                PDFTOTEXT_VERSION
            ));
        }
    }
    Err(format!(
        "DRIFT   {} differs from the verified import",
        path.display()
    ))
}

fn import_candidate(
    root: &Path,
    dir: &str,
    bindings: &Sources,
    manifest: &BTreeMap<String, ManifestEntry>,
    check: bool,
) -> Result<(), String> {
    let sources: CandidateSources = read_json(&root.join(CANDIDATES_DIR).join("sources.json"))?;
    let entry = sources
        .candidates
        .get(dir)
        .ok_or_else(|| format!("{dir} is not in candidates/sources.json"))?;
    if entry.status != edi_energy::candidate::KONSULTATIONSFASSUNG {
        return Err(format!("unexpected candidate status {:?}", entry.status));
    }
    let (ty, fv) = profile_directory(dir)?;
    let comparison = format!("{ty}/{}", entry.against);
    profile_directory(&comparison)?;
    if !bindings.profiles.contains_key(&comparison) {
        return Err(format!("{dir}: unknown binding comparison {comparison}"));
    }
    mirror_path(root, &entry.source.mig)?;
    mirror_path(root, &entry.source.ahb)?;
    check_extractor()?;
    let (mig, ahb) = import_one(
        root,
        manifest,
        dir,
        &entry.source,
        [Some(&entry.mig_sha256), Some(&entry.ahb_sha256)],
    )?;
    let out = root.join(CANDIDATES_DIR).join(dir);
    let against = crate::profile_diff::load(&root.join(PROFILES_DIR).join(comparison))?;
    let parsed = crate::profile_diff::from_documents(&out, &mig.to_string(), &ahb.to_string())?;
    let delta = crate::profile_diff::pid_delta(&against, &parsed);
    let docs = [&mig, &ahb]
        .map(|doc| json!({"file": doc["source"]["file"], "sha256": doc["source"]["sha256"]}));
    let candidate = json!({
        "message_type": ty.to_ascii_uppercase(), "fv": fv, "status": entry.status, "against": entry.against, "sources": docs,
        "changed_pids": delta.changed_pids, "added_pids": delta.added_pids, "removed_pids": delta.removed_pids,
    });
    profile_files(
        &out,
        &mut [
            ("mig.json", mig),
            ("ahb.json", ahb),
            ("candidate.json", candidate),
        ],
        check,
    )?;
    eprintln!("ok      candidates/{dir}");
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

fn read_source(
    root: &Path,
    manifest: &BTreeMap<String, ManifestEntry>,
    file: &str,
    consultation_sha: Option<&str>,
) -> Result<(Vec<u8>, Value), String> {
    let entry = manifest.get(file);
    if consultation_sha.is_none() && entry.is_none() {
        return Err(format!("{file}: missing from mirror manifest"));
    }
    let bytes = std::fs::read(mirror_path(root, file)?).map_err(|e| format!("{file}: {e}"))?;
    let sha = sha256_hex(&bytes);
    if let Some(expected) = consultation_sha
        && expected != sha
    {
        return Err(format!(
            "{file}: PDF SHA-256 {sha} differs from consultation registry {expected}"
        ));
    }
    if let Some(entry) = entry
        && entry.sha256 != sha
    {
        return Err(format!(
            "{file}: PDF SHA-256 {sha} differs from mirror manifest {}",
            entry.sha256
        ));
    }
    Ok((
        bytes,
        json!({"file": file, "title": entry.map(|e| &e.title),
        "sha256": sha, "pdftotext": PDFTOTEXT_VERSION}),
    ))
}

fn import_one(
    root: &Path,
    manifest: &BTreeMap<String, ManifestEntry>,
    dir: &str,
    src: &Source,
    consultation_sha: [Option<&str>; 2],
) -> Result<(Value, Value), String> {
    let message_type = profile_directory(dir)?.0.to_ascii_uppercase();
    let (bytes, mig_source) = read_source(root, manifest, &src.mig, consultation_sha[0])?;
    let lines = bdew::grid_lines(&bdew::pdf_text(&bytes, &["-bbox-layout"])?);
    let mig_doc =
        mig::parse(&lines, &message_type, &bytes).map_err(|e| format!("{}: {e}", src.mig))?;
    let (bytes, ahb_source) = read_source(root, manifest, &src.ahb, consultation_sha[1])?;
    let lines = bdew::grid_lines(&bdew::pdf_text(&bytes, &["-bbox-layout"])?);
    let ahb_doc = ahb::parse(&lines, &mig_doc).map_err(|e| format!("{}: {e}", src.ahb))?;

    sanity(&message_type, src, &mig_doc, &ahb_doc)?;

    let mut mig_json = json!({
        "schema_version": 2,
        "message_type": message_type,
        "release": src.release,
        "valid_from": src.valid_from,
        "ahb_version": src.ahb_version,
        "source": mig_source,
        "structure": mig_doc.structure,
        "envelope": mig_doc.envelope,
    });
    let obj = mig_json.as_object_mut().unwrap();
    if let Some(t) = &src.track {
        obj.insert("track".into(), json!(t));
    }
    if let Some(u) = &src.valid_until {
        obj.insert("valid_until".into(), json!(u));
    }
    if let Some(p) = &src.publikationsdatum {
        obj.insert("publikationsdatum".into(), json!(p));
    }
    if src.pid_exempt {
        obj.insert("pid_exempt".into(), json!(true));
    }

    let ahb_json = json!({
        "schema_version": 2,
        "message_type": message_type,
        "release": src.release,
        "ahb_version": src.ahb_version,
        "source": ahb_source,
        "conditions": ahb_doc.conditions,
        "packages": ahb_doc.packages,
        "anwendungsfaelle": ahb_doc.anwendungsfaelle,
    });

    let missing = unresolved_conditions(&ahb_json);
    if !missing.is_empty() {
        return Err(format!(
            "{message_type}: {} Bedingungen are cited but have no text: {:?}",
            missing.len(),
            missing.iter().take(20).collect::<Vec<_>>()
        ));
    }

    set_pid_source(&mut mig_json, &ahb_json).map_err(|e| format!("PDF: {e}"))?;
    Ok((mig_json, ahb_json))
}

/// COMDIS MIG 1.0g p. 7 and AHB 1.0h p. 6 put the qualifier and PID in one RFF.
#[must_use = "refuse an unproven PID source"]
pub(crate) fn set_pid_source(mig: &mut Value, ahb: &Value) -> Result<(), String> {
    use edi_energy::profile::model::{AhbProfile, MigProfile};
    let layout = MigProfile::deserialize(&*mig).map_err(|e| e.to_string())?;
    let rules = AhbProfile::deserialize(ahb).map_err(|e| e.to_string())?;
    let mut mig_positions: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for segment in layout.segments().into_iter().filter(|s| s.tag == "RFF") {
        for reference in segment.elements.iter().filter(|e| e.id == "C506") {
            if reference
                .components
                .iter()
                .any(|e| e.id == "1153" && e.codes.iter().any(|c| c.code == "Z13"))
            {
                for code in reference
                    .components
                    .iter()
                    .filter(|e| e.id == "1154")
                    .flat_map(|e| &e.codes)
                {
                    mig_positions
                        .entry(&code.code)
                        .or_default()
                        .insert(&segment.nr);
                }
            }
        }
    }
    if rules.anwendungsfaelle.is_empty() {
        return Err(format!("{}: no AHB cases to verify", layout.message_type));
    }
    for case in &rules.anwendungsfaelle {
        let Some(pid) = case.pid else {
            if layout.pid_exempt {
                continue;
            }
            return Err(format!(
                "{}: missing PID for {}",
                layout.message_type, case.name
            ));
        };
        if layout.pid_exempt {
            return Err(format!(
                "{}: PID-free edition contains PID {pid}",
                layout.message_type
            ));
        }
        let value = pid.to_string();
        let positions = |de: &str, code: &str| -> BTreeSet<&str> {
            case.elements
                .iter()
                .filter(|e| {
                    e.de == de
                        && e.operands
                            .iter()
                            .any(|o| o.code.as_deref() == Some(code) && o.operand == "X")
                })
                .map(|e| e.nr.as_str())
                .collect()
        };
        let qualifiers = positions("1153", "Z13");
        let pids = positions("1154", &value);
        let mig = mig_positions.get(value.as_str());
        if !qualifiers
            .intersection(&pids)
            .any(|nr| mig.is_some_and(|places| places.contains(nr)))
        {
            return Err(format!(
                "{} {} PID {pid}: no common RFF/C506. MIG Z13:{pid} positions {mig:?}, AHB DE 1153 Z13 {qualifiers:?}, AHB DE 1154 {pid} {pids:?}",
                layout.message_type, layout.release
            ));
        }
    }
    if layout.pid_exempt {
        mig.as_object_mut()
            .expect("typed MIG object")
            .remove("pid_source");
    } else {
        mig["pid_source"] = json!("rff_z13");
    }
    Ok(())
}

// BDEW Codeliste der Artikelnummern und Artikel-ID 5.6, consolidated
// 30.09.2025, Kap. 2 S. 5–9. The column positions vary by page.
fn import_article_numbers(root: &Path, check: bool) -> Result<(), String> {
    use std::fmt::Write as _;

    let name = "Codeliste_Artikelnummern_und_Artikel-ID_5.6_-_konsolidierte_Lesefassung_Stand_30.09.2025.pdf";
    let pdf = mirror_path(root, name)?;
    let bytes = std::fs::read(&pdf).map_err(|e| e.to_string())?;
    if sha256_hex(&bytes) != "65595b40fb6f31543b4be838b60e819bd98d983bddaf54376c85639e13b28948" {
        return Err(format!("unexpected digest for {name}"));
    }
    let text = bdew::pdf_text(&bytes, &["-layout", "-f", "5", "-l", "9"])?;
    let number = regex::Regex::new(r"\b9990001 [0-9]{5} [0-9]\b").unwrap();
    let h_header = regex::Regex::new(r"\bH\s+F, G").unwrap();
    let mut tsv = String::new();
    for page in text.trim_end().split('\u{c}') {
        // Glyph columns are character offsets, including umlauts before the number.
        let mabis = page
            .lines()
            .find_map(|l| l.find("MaBiS").map(|at| l[..at].chars().count()))
            .ok_or("missing MaBiS column")?;
        let h = page
            .lines()
            .find_map(|l| h_header.find(l).map(|m| l[..m.start()].chars().count()))
            .ok_or("missing H column")?;
        for line in page.lines() {
            let Some(code) = number.find(line) else {
                continue;
            };
            let marked = |start, width| line.chars().skip(start).take(width).any(|c| c == 'X');
            let column = if marked(mabis - 1, 7) {
                "MaBiS"
            } else if marked(h - 1, 3) {
                "H"
            } else {
                "-"
            };
            writeln!(tsv, "{}\t{column}", code.as_str().replace(' ', "")).unwrap();
        }
    }
    if tsv.lines().count() != 47
        || tsv.lines().filter(|l| l.ends_with("\tMaBiS")).count() != 2
        || tsv.lines().filter(|l| l.ends_with("\tH")).count() != 7
    {
        return Err("incomplete article-number table or column assignments".into());
    }
    let directory = root.join(PROFILES_DIR);
    article_table(
        &directory.join("article-numbers-5.6.tsv"),
        &tsv,
        name,
        check,
    )?;
    let chapter = bdew::pdf_text(&bytes, &["-layout", "-f", "53", "-l", "56"])?;
    article_table(
        &directory.join("pricat-metering-articles-5.6.tsv"),
        &metering_articles(&chapter)?,
        name,
        check,
    )?;
    import_configuration_products(root, check)
}

fn import_configuration_products(root: &Path, check: bool) -> Result<(), String> {
    use std::{collections::BTreeMap, fmt::Write as _};
    // Konfigurationen chapters 2, 3 and 4.4–4.6 cover measurement products,
    // 4.1–4.3 configuration products, and 7 changes of technology.
    let product = regex::Regex::new(r"^\s*(9991 00000 [0-9]{3})(?: ([0-9]))?").unwrap();
    for (
        edition,
        filename,
        digest,
        measurement_end,
        technology_start,
        technology_end,
        technology_count,
    ) in [
        (
            "1.3c",
            "Codeliste_Konfigurationen_1.3c_-_konsolidierte_Lesefassung_Stand_11.12.2025.pdf",
            "ac4b7ce10c1904eb5b3a4ddfc97c903db8612e28b75b668c7a2f032588b56490",
            32,
            55,
            56,
            13,
        ),
        (
            "1.4",
            "Codeliste_Konfigurationen_1.4.pdf",
            "2b20b9cb8c2e68ef8f95e126356936d02609adb36f86856a07d319da40a91edc",
            31,
            58,
            58,
            9,
        ),
    ] {
        let bytes = std::fs::read(mirror_path(root, filename)?).map_err(|e| e.to_string())?;
        if sha256_hex(&bytes) != digest {
            return Err(format!("unexpected digest for {filename}"));
        }
        let text = bdew::pdf_text(&bytes, &["-layout"])?;
        let pages: Vec<_> = text.split('\u{c}').collect();
        let mut products = BTreeMap::new();
        for (start, end, kind) in [
            (7, 16, "M"),
            (17, 18, "K"),
            (19, measurement_end, "M"),
            (technology_start, technology_end, "T"),
        ] {
            for page in pages
                .get(start - 1..end)
                .ok_or("missing configuration catalogue page")?
            {
                let mut lines = page.lines().peekable();
                while let Some(line) = lines.next() {
                    let Some(cells) = product.captures(line) else {
                        continue;
                    };
                    // Chapter 7 repeats a product in a prose footnote below the table.
                    if line[cells.get(0).unwrap().end()..]
                        .trim_start()
                        .starts_with("und/oder ")
                    {
                        continue;
                    }
                    let digit = cells
                        .get(2)
                        .and_then(|v| v.as_str().chars().next())
                        .or_else(|| {
                            lines
                                .peek()?
                                .trim_start()
                                .chars()
                                .next()
                                .filter(char::is_ascii_digit)
                        })
                        .ok_or_else(|| {
                            format!("missing product check digit in {filename}: {line}")
                        })?;
                    let code = format!("{}{digit}", cells[1].replace(' ', ""));
                    if products.insert(code.clone(), kind).is_some() {
                        return Err(format!("duplicate product {code} in {filename}"));
                    }
                }
            }
        }
        for (kind, expected) in [("M", 109), ("K", 3), ("T", technology_count)] {
            if products.values().filter(|v| **v == kind).count() != expected {
                return Err(format!("incomplete {kind} product table in {filename}"));
            }
        }
        let mut table = String::new();
        for (code, kind) in products {
            writeln!(table, "{code}\t{kind}").unwrap();
        }
        article_table(
            &root
                .join(PROFILES_DIR)
                .join(format!("pricat-products-{edition}.tsv")),
            &table,
            filename,
            check,
        )?;
    }
    Ok(())
}

// Chapter 3.5.1 (LF) and 3.5.2 (NB), pp. 53–56. Footnotes can be joined
// to the last digit or printed on a line preceding the description.
fn metering_articles(chapter: &str) -> Result<String, String> {
    use std::fmt::Write as _;
    let row = regex::Regex::new(r"^\s*([0-9]-[0-9]{2}-[0-9]-[0-9]{3})\s*(\d+)?(?:\s|$)").unwrap();
    let mut recipient = None;
    let mut rows = std::collections::BTreeMap::new();
    let marks = regex::Regex::new(r"\s(X|--)\s+(X|--)$").unwrap();
    let mut lines = chapter.lines().map(str::trim).peekable();
    while let Some(line) = lines.next() {
        if line.starts_with("3.5.1 ") {
            recipient = Some("LF");
        } else if line.starts_with("3.5.2 ") {
            recipient = Some("NB");
        } else if let Some(fields) = row.captures(line) {
            let code = fields[1].to_owned();
            let role = recipient.ok_or("article precedes its recipient table")?;
            let period = match fields.get(2).map(|part| part.as_str()) {
                None => "always",
                Some("16") => "before-2026",
                Some("17") => "from-2026",
                Some(other) => return Err(format!("unknown footnote {other} on article {code}")),
            };
            let capacity = if role == "LF" {
                let flags = marks
                    .captures(line)
                    .or_else(|| {
                        // A detached footnote places the description and its marks on the next line.
                        fields.get(2).and_then(|_| marks.captures(lines.peek()?))
                    })
                    .ok_or_else(|| format!("missing sender columns for {code}"))?;
                match (&flags[1], &flags[2]) {
                    ("X", "X") => "either",
                    ("X", "--") => "gMSB",
                    ("--", "X") => "wMSB",
                    _ => return Err(format!("article {code} has no permitted sender")),
                }
            } else {
                "either"
            };
            if rows
                .insert(code.clone(), (role, period, capacity))
                .is_some()
            {
                return Err(format!("duplicate PRICAT metering article {code}"));
            }
        }
    }
    let counts = |role, period| {
        rows.values()
            .filter(|(r, p, _)| *r == role && *p == period)
            .count()
    };
    if [("LF", 20), ("NB", 12)].iter().any(|&(role, always)| {
        counts(role, "always") != always
            || counts(role, "before-2026") != 2
            || counts(role, "from-2026") != 1
    }) {
        return Err("incomplete chapter 3.5 recipient or validity table".into());
    }
    let mut table = String::new();
    for (code, (role, period, capacity)) in rows {
        writeln!(table, "{code}\t{role}\t{period}\t{capacity}").unwrap();
    }
    Ok(table)
}

fn article_table(path: &Path, tsv: &str, name: &str, check: bool) -> Result<(), String> {
    if check {
        if std::fs::read_to_string(path).map_err(|e| e.to_string())? != tsv {
            return Err(format!("{} differs from {name}", path.display()));
        }
        Ok(())
    } else {
        std::fs::write(path, tsv).map_err(|e| e.to_string())
    }
}

pub(super) fn mirror_path(root: &Path, file: &str) -> Result<PathBuf, String> {
    if Path::new(file).file_name().and_then(|s| s.to_str()) != Some(file) || !file.ends_with(".pdf")
    {
        return Err(format!("invalid mirror PDF filename {file:?}"));
    }
    let p = root.join(MIRROR_DIR).join(file);
    if p.exists() {
        Ok(p)
    } else {
        Err(format!(
            "{file} is not in the document mirror — run `cargo xtask sync-regulatories --download`"
        ))
    }
}

/// The invariants every extraction must meet before it is written.
fn sanity(
    message_type: &str,
    src: &Source,
    mig_doc: &mig::MigDoc,
    ahb_doc: &ahb::AhbDoc,
) -> Result<(), String> {
    let segs = mig_doc.segments();
    let tags: Vec<&str> = segs.iter().map(|s| s.tag.as_str()).collect();
    if tags.first() != Some(&"UNH") || tags.last() != Some(&"UNT") {
        return Err(format!(
            "structure must run from UNH to UNT, found {:?} … {:?}",
            tags.first(),
            tags.last()
        ));
    }
    if let Some(s) = segs.iter().find(|s| s.elements.is_empty()) {
        return Err(format!("segment {} {} has no layout", s.nr, s.tag));
    }
    let unh = segs[0];
    let has_release = unh
        .elements
        .iter()
        .flat_map(|e| e.components.iter().chain(std::iter::once(e)))
        .any(|e| e.id == "0057" && e.codes.iter().any(|c| c.code == src.release));
    if !has_release {
        return Err(format!(
            "UNH DE 0057 of the MIG does not admit the wire code {:?}",
            src.release
        ));
    }
    let nrs: std::collections::BTreeSet<&str> = segs
        .iter()
        .map(|s| s.nr.as_str())
        .chain(mig_doc.envelope.iter().map(|s| s.nr.as_str()))
        .collect();
    for af in &ahb_doc.anwendungsfaelle {
        let label = af.pid.map_or_else(|| af.name.clone(), |p| p.to_string());
        if af.rows.is_empty() {
            return Err(format!("{message_type} Anwendungsfall {label}: no rows"));
        }
        for row in &af.rows {
            if let Some(nr) = &row.nr
                && !nrs.contains(nr.as_str())
            {
                return Err(format!(
                    "{message_type} Anwendungsfall {label}: AHB row {nr} is not in the MIG structure"
                ));
            }
        }
        let has_unh = af
            .rows
            .iter()
            .any(|r| r.nr.as_deref() == Some(unh.nr.as_str()));
        if !has_unh {
            let first: Vec<String> = af
                .rows
                .iter()
                .take(6)
                .map(|r| {
                    format!(
                        "{}{}={}",
                        r.nr.clone().unwrap_or_default(),
                        r.group.clone().unwrap_or_default(),
                        r.status.join("|")
                    )
                })
                .collect();
            return Err(format!(
                "{message_type} Anwendungsfall {label} ({}): no UNH row; first rows {first:?}",
                af.chapter.clone().unwrap_or_default()
            ));
        }
    }
    if src.pid_exempt && ahb_doc.anwendungsfaelle.iter().any(|a| a.pid.is_some()) {
        return Err(format!(
            "{message_type}: protocol profile declares a Prüfidentifikator"
        ));
    }
    if !src.pid_exempt && ahb_doc.anwendungsfaelle.iter().any(|a| a.pid.is_none()) {
        return Err(format!(
            "{message_type}: an Anwendungsfall without Prüfidentifikator"
        ));
    }
    Ok(())
}

/// Every `[n]` a status expression or an operand cites, and that no Bedingungen
/// or Pakete table gives a text.
///
/// A Bedingung the reader loses — its number swallowed by the status expression
/// left of it, or its entry printed next to the header a page break repeats —
/// leaves the citation dangling, and the evaluator then reads the place as
/// unconditioned. The citation is what proves the text was found.
///
/// Takes the serialised profile so the same check guards the import and the
/// committed file, the second of which is all `validate-profiles` has.
pub fn unresolved_conditions(ahb: &Value) -> BTreeSet<String> {
    let table = |key: &str| -> BTreeSet<String> {
        ahb.get(key)
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    };
    let conditions = table("conditions");
    let packages = table("packages");

    let mut missing = BTreeSet::new();
    let mut cite = |expr: &str| {
        for id in condition_ids(expr) {
            // `[UB1]`–`[UB3]` are the Zeitpunktangaben of the Allgemeinen
            // Festlegungen; no AHB reprints their text.
            // `[UB1]`–`[UB3]` carry no AHB text (above). A Paket is cited
            // with the occurrence it stands for — `[1P0..1]` — and the table
            // keys it by the Paket alone.
            let known = if id.starts_with("UB") {
                true
            } else if let Some(p) = id.find('P') {
                packages.contains(&id[..=p])
            } else {
                conditions.contains(&id)
            };
            if !known {
                missing.insert(id);
            }
        }
    };
    // Every string under `anwendungsfaelle` that can carry an expression, plus
    // the Paketvoraussetzungen themselves.
    fn walk(node: &Value, cite: &mut impl FnMut(&str)) {
        match node {
            Value::Object(m) => {
                for (k, v) in m {
                    if matches!(k.as_str(), "status" | "operand") {
                        match v {
                            Value::String(s) => cite(s),
                            Value::Array(a) => {
                                for e in a.iter().filter_map(Value::as_str) {
                                    cite(e);
                                }
                            }
                            _ => {}
                        }
                    }
                    walk(v, cite);
                }
            }
            Value::Array(a) => {
                for v in a {
                    walk(v, cite);
                }
            }
            _ => {}
        }
    }
    if let Some(faelle) = ahb.get("anwendungsfaelle") {
        walk(faelle, &mut cite);
    }
    if let Some(pkgs) = ahb.get("packages").and_then(Value::as_object) {
        for expr in pkgs.values().filter_map(Value::as_str) {
            cite(expr);
        }
    }
    missing
}

/// The `[n]` references in one status expression or operand.
fn condition_ids(expr: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut rest = expr;
    while let Some(open) = rest.find('[') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find(']') else { break };
        let id = &rest[..close];
        // `10`, `2061`, `UB1`, `1P0..1`.
        if !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, 'P' | 'U' | 'B' | '.'))
        {
            ids.push(id.to_owned());
        }
        rest = &rest[close + 1..];
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_case_proves_its_own_pid_at_one_rff_position() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/edi-energy/profiles/comdis/fv20260401");
        let read = |file: &str| {
            serde_json::from_slice::<Value>(&std::fs::read(path.join(file)).unwrap()).unwrap()
        };
        let mig = read("mig.json");
        let ahb = read("ahb.json");
        let mut valid = mig.clone();
        valid.as_object_mut().unwrap().remove("pid_source");
        set_pid_source(&mut valid, &ahb).unwrap();
        assert_eq!(valid["pid_source"], "rff_z13");
        let mut exempt = valid.clone();
        exempt["pid_exempt"] = json!(true);
        assert!(set_pid_source(&mut exempt, &ahb).is_err());
        let mut unnumbered = ahb.clone();
        for case in unnumbered["anwendungsfaelle"].as_array_mut().unwrap() {
            case.as_object_mut().unwrap().remove("pid");
        }
        assert!(set_pid_source(&mut valid, &unnumbered).is_err());
        set_pid_source(&mut exempt, &unnumbered).unwrap();
        assert!(exempt.get("pid_source").is_none());
        unnumbered["anwendungsfaelle"] = json!([]);
        assert!(set_pid_source(&mut exempt, &unnumbered).is_err());
        let mut incomplete = mig.clone();
        let codes = incomplete["structure"][2]["elements"][0]["components"][1]["codes"]
            .as_array_mut()
            .unwrap();
        assert_eq!(codes.pop().unwrap()["code"], "29002");
        assert!(
            set_pid_source(&mut incomplete, &ahb)
                .unwrap_err()
                .contains("PID 29002")
        );
        for (field, wrong) in [
            ("nr", json!("00001")),
            ("operands", json!([{"code":"29001","operand":"X"}])),
            ("operands", json!([{"code":"29002","operand":""}])),
        ] {
            let mut changed = ahb.clone();
            let element = changed["anwendungsfaelle"][1]["elements"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|e| e["de"] == "1154" && e["operands"][0]["code"] == "29002")
                .unwrap();
            element[field] = wrong;
            assert!(
                set_pid_source(&mut valid, &changed)
                    .unwrap_err()
                    .contains("PID 29002")
            );
        }
    }

    #[test]
    fn selector_requires_one_listed_profile_shape_and_a_calendar_date() {
        for args in [
            vec!["--candidate"],
            vec!["--check", "--check"],
            vec!["--profile", "utilmd/fv20260230"],
            vec!["--profile", "../fv20261001"],
            vec!["--candidate", "utilmd/fv20261001/other"],
            vec![
                "--profile",
                "utilmd/fv20261001",
                "--candidate",
                "utilmd/fv20261001",
            ],
            vec![
                "--profile",
                "utilmd/fv20261001",
                "--profile",
                "utilmd/fv20261001",
            ],
        ] {
            let args = args.into_iter().map(String::from).collect::<Vec<_>>();
            assert!(Selection::parse(&args).is_err(), "{args:?}");
        }
        let args = ["--profile", "utilmd/fv20261001_gas", "--check"].map(String::from);
        assert_eq!(
            Selection::parse(&args).unwrap().profile,
            Some("utilmd/fv20261001_gas")
        );
    }

    #[test]
    fn only_the_pinned_poppler_banner_identifies_the_extractor() {
        assert!(
            check_version(
                "pdftotext",
                &format!("pdftotext version {PDFTOTEXT_VERSION}\nCopyright")
            )
            .is_ok()
        );
        for banner in [
            "",
            "26.10.0",
            "pdftotext version 0.1",
            "pdftotext version 26.10.0rc1",
        ] {
            let error = check_version("pdftotext", banner).unwrap_err();
            assert!(error.contains(PDFTOTEXT_VERSION));
            if let Some(actual) = banner.strip_prefix("pdftotext version ") {
                assert!(error.contains(actual));
            }
        }
    }

    #[test]
    fn only_an_empty_mirror_skips_a_default_check() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mirror = root.join(MIRROR_DIR);
        let profiles = root.join(PROFILES_DIR);
        std::fs::create_dir_all(&mirror).unwrap();
        std::fs::create_dir_all(&profiles).unwrap();
        std::fs::write(mirror.join("manifest.json"), r#"{"files":{}}"#).unwrap();
        std::fs::write(profiles.join("sources.json"), r#"{"profiles":{}}"#).unwrap();
        assert!(import(root, &["--check".into()]).is_ok());
        assert!(
            import(
                root,
                &[
                    "--check".into(),
                    "--profile".into(),
                    "aperak/fv20261001".into()
                ]
            )
            .unwrap_err()
            .contains("unknown binding")
        );
        std::fs::write(mirror.join("other.pdf"), b"PDF payload").unwrap();
        assert!(mirror_has_pdfs(&mirror).unwrap());
        assert!(import(root, &["--check".into()]).is_err());
    }

    #[test]
    fn differing_pdf_bytes_fail_before_extraction() {
        let temp = tempfile::tempdir().unwrap();
        let mirror = temp.path().join(MIRROR_DIR);
        std::fs::create_dir_all(&mirror).unwrap();
        std::fs::write(mirror.join("source.pdf"), b"actual bytes").unwrap();
        let manifest = BTreeMap::from([(
            "source.pdf".into(),
            ManifestEntry {
                title: "source".into(),
                sha256: sha256_hex(b"other bytes"),
            },
        )]);
        for expected in [None, Some("wrong digest")] {
            let error = read_source(temp.path(), &manifest, "source.pdf", expected).unwrap_err();
            assert!(error.contains("source.pdf") && error.contains(&sha256_hex(b"actual bytes")));
        }
        assert!(
            read_source(temp.path(), &BTreeMap::new(), "source.pdf", None)
                .unwrap_err()
                .contains("missing from mirror manifest")
        );
    }

    #[test]
    fn serialized_profiles_sort_objects_recursively_and_keep_sequence_order() {
        let temp = tempfile::tempdir().unwrap();
        let doc = json!({"z": 0, "a": [{"y": 1, "b": 2}, 0]});
        let expected = "{\n  \"a\": [\n    {\n      \"b\": 2,\n      \"y\": 1\n    },\n    0\n  ],\n  \"z\": 0\n}\n";
        profile_files(temp.path(), &mut [("mig.json", doc)], false).unwrap();
        assert_eq!(
            std::fs::read_to_string(temp.path().join("mig.json")).unwrap(),
            expected
        );
    }

    #[test]
    fn comparing_candidate_outputs_leaves_missing_and_drifted_files_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let out = temp.path().join("candidate");
        let doc = json!({"source": {"pdftotext": PDFTOTEXT_VERSION}});
        let mut files = [
            ("mig.json", doc.clone()),
            ("ahb.json", doc),
            ("candidate.json", Value::Null),
        ];
        assert!(profile_files(&out, &mut files, true).is_err());
        assert!(!out.exists());
        profile_files(&out, &mut files, false).unwrap();
        let names = files.each_ref().map(|(name, _)| *name);
        let times = names.map(|name| {
            std::fs::metadata(out.join(name))
                .unwrap()
                .modified()
                .unwrap()
        });
        profile_files(&out, &mut files, true).unwrap();
        for (i, name) in names.iter().enumerate() {
            let path = out.join(name);
            assert_eq!(
                times[i],
                std::fs::metadata(&path).unwrap().modified().unwrap()
            );
            let original = std::fs::read(&path).unwrap();
            std::fs::write(&path, r#"{"source":{"pdftotext":"0.1"}}"#).unwrap();
            let error = profile_files(&out, &mut files, true).unwrap_err();
            assert!(error.contains(name));
            if *name != "candidate.json" {
                assert!(error.contains("0.1") && error.contains(PDFTOTEXT_VERSION));
            }
            assert!(std::fs::read_to_string(&path).unwrap().contains("0.1"));
            std::fs::remove_file(&path).unwrap();
            assert!(
                profile_files(&out, &mut files, true)
                    .unwrap_err()
                    .contains(name)
            );
            assert!(!path.exists());
            std::fs::write(&path, original).unwrap();
        }
    }
}
