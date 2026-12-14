//! `cargo xtask sync-regulatories` — mirror and audit the BDEW document set.
//!
//! `regulatories/bdew-mako/` is the source of truth behind every profile in
//! `crates/edi-energy/profiles/`: the MIG segment layouts, the AHB
//! Prüfidentifikator tables, the code lists and the Entscheidungsbäume are all
//! read out of those PDFs by hand, so a profile is only as correct as the
//! document it was read from.
//!
//! BDEW publishes the catalogue as JSON:
//!
//! - `GET https://www.bdew-mako.de/api/documents` — the whole index
//! - `GET https://www.bdew-mako.de/api/downloadFile/{fileId}` — one file
//!
//! ## What it does
//!
//! | Mode | Effect |
//! |---|---|
//! | (default) | Fetch the index, reconcile against the mirror, print a report |
//! | `--download` | Additionally fetch every document the mirror is missing, and every reissued one over the file it corrects |
//! | `--offline` | Check the manifest against what is on disk; no network |
//! | `--json` | Emit the reconciliation as JSON |
//!
//! ## Why a manifest
//!
//! BDEW reissues a corrected document under an unchanged version number, so
//! only a content hash can say whether the local copy is the one a profile was
//! read from. `manifest.json` records, per mirrored file, the upstream
//! `fileId`, the validity window and the SHA-256 of its bytes.
//!
//! The manifest is tracked while the PDFs are not, so `--offline` — what CI
//! runs — needs neither the network nor the 400 MB. There, a recorded document
//! that is simply absent is reported rather than failed; only one that is
//! present and no longer matches its hash is an error.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The catalogue endpoint. Public and unauthenticated.
const DOCUMENTS_API: &str = "https://www.bdew-mako.de/api/documents";
/// One file, by the `fileId` the catalogue gives it.
const DOWNLOAD_API: &str = "https://www.bdew-mako.de/api/downloadFile";
/// Where the mirror lives, relative to the workspace root.
const MIRROR_DIR: &str = "regulatories/bdew-mako";
/// The mirror's provenance record, inside the mirror.
const MANIFEST: &str = "manifest.json";

// ── The BDEW catalogue ───────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct ResponseModel {
    data: Vec<RemoteDocument>,
}

/// One entry of the BDEW document catalogue.
///
/// Only the fields the reconciliation needs are modelled; the catalogue carries
/// a dozen more (topic grouping, sort order, whether questions are allowed)
/// that say nothing about identity or validity.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteDocument {
    /// Catalogue entry id — stable across reissues of the same document.
    id: u64,
    /// The downloadable file. Absent for link-only entries.
    file_id: Option<u64>,
    title: String,
    /// Free documents need no BDEW membership; the rest cannot be mirrored.
    #[serde(default)]
    is_free: bool,
    /// **Anwendungszeitpunkt** — the day the document goes on the wire, not the
    /// day it was published. See `Publikationsdatum ≠ Anwendungszeitpunkt`.
    valid_from: Option<String>,
    /// Last day it applies; `None` for the open-ended current one.
    valid_to: Option<String>,
    #[serde(default)]
    is_consolidated_reading_version: bool,
    #[serde(default)]
    is_extraordinary_publication: bool,
    #[serde(default)]
    is_error_correction: bool,
    #[serde(default)]
    is_informational_reading_version: bool,
    correction_date: Option<String>,
    file_type: Option<String>,
}

impl RemoteDocument {
    /// Whether this entry can be mirrored at all.
    fn is_mirrorable(&self) -> bool {
        let informational = self.is_informational_reading_version
            || self.title.contains("informatorische Lesefassung");
        let word_tables = self.file_type.as_deref()
            == Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document");
        self.is_free && self.file_id.is_some() && (!informational || word_tables)
    }

    /// Whether the document applies on `today`, or is scheduled to.
    ///
    /// A superseded document is deliberately *not* dropped from the mirror:
    /// mako runs several format versions at once, and a process started under
    /// an older one continues under its rules. It is only excluded from the
    /// "missing" list, because nothing is gained by fetching a version no
    /// profile cites.
    fn is_current(&self, today: &str) -> bool {
        self.valid_to.as_deref().is_none_or(|v| v >= today)
    }

    /// The file name this document takes in the mirror.
    ///
    /// Modelled on the naming already committed by hand — `UTILMD_MIG_Strom_S2.1.pdf`,
    /// `APERAK_AHB_1.0_-_konsolidierte_Lesefassung_Stand_30.09.2025.pdf` — so a
    /// freshly downloaded file lands beside its predecessors rather than under a
    /// second convention.
    fn mirror_file_name(&self) -> String {
        let mut stem = self
            .title
            .trim()
            .replace(['/', '\\'], "-")
            .replace(':', "")
            .replace("  ", " ");
        stem = stem.replace(' ', "_");
        let ext = match self.file_type.as_deref() {
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document") => {
                "docx"
            }
            Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet") => "xlsx",
            Some("XSD") => "xsd",
            Some("application/xml" | "text/xml") => "xml",
            _ => "pdf",
        };
        format!("{stem}.{ext}")
    }

    /// The tokens that identify this document, for matching a mirror file whose
    /// name was written by hand.
    ///
    /// Hand-written names transliterate umlauts (`Anwendungsuebersicht`), drop
    /// the boilerplate `mit Fehlerkorrekturen`, and vary in separators, so a
    /// generated name never matches. The tokens that survive normalisation are
    /// the identifying ones — message type, kind, version, Sparte, `Stand`
    /// date, variant.
    fn identity_tokens(&self) -> BTreeSet<String> {
        let mut t = normalise_tokens(&self.title);
        // The flags are unreliable (see `variant`), so the title decides; these
        // only add a token the title already implies.
        if self.is_consolidated_reading_version {
            t.insert("konsolidierte".to_owned());
        }
        if self.is_extraordinary_publication {
            t.insert("ausserordentliche".to_owned());
        }
        t
    }

    /// A short label for the report.
    ///
    /// Read off the title, not the booleans: the catalogue leaves
    /// `isConsolidatedReadingVersion` false on entries whose own title says
    /// „konsolidierte Lesefassung", so the flags cannot be trusted to
    /// distinguish a variant.
    fn variant(&self) -> &'static str {
        let t = &self.title;
        if self.is_consolidated_reading_version || t.contains("konsolidierte Lesefassung") {
            "konsolidiert"
        } else if self.is_extraordinary_publication || t.contains("außerordentliche") {
            "außerordentlich"
        } else if self.is_error_correction || t.contains("Fehlerkorrektur") {
            "Fehlerkorrektur"
        } else {
            "Fassung"
        }
    }
}

/// Words that carry no identity — every document's title is full of them, and
/// the hand-written mirror names drop them.
const NOISE: &[&str] = &[
    "der",
    "die",
    "das",
    "den",
    "des",
    "und",
    "mit",
    "zum",
    "zur",
    "zu",
    "fuer",
    "von",
    "im",
    "in",
    "lesefassung",
    "fehlerkorrekturen",
    "fehlerkorrektur",
    "stand",
    "veroeffentlichung",
    "version",
    "edi",
    "energy",
    "bdew",
];

/// Lower-case, transliterate, and split a title into identity tokens.
///
/// German transliteration is the point: the mirror writes `Anwendungsuebersicht`
/// where the catalogue writes `Anwendungsübersicht`, and `Uebertragungsweg` for
/// `Übertragungsweg`.
fn normalise_tokens(s: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut word = String::new();
    let push = |w: &mut String, out: &mut BTreeSet<String>| {
        if !w.is_empty() {
            let t = std::mem::take(w);
            if !NOISE.contains(&t.as_str()) {
                out.insert(t);
            }
        }
    };
    for c in s.chars() {
        match c {
            'ä' | 'Ä' => word.push_str("ae"),
            'ö' | 'Ö' => word.push_str("oe"),
            'ü' | 'Ü' => word.push_str("ue"),
            'ß' => word.push_str("ss"),
            c if c.is_ascii_alphanumeric() => word.extend(c.to_lowercase()),
            '.' if !word.is_empty() => word.push('.'),
            _ => push(&mut word, &mut out),
        }
    }
    push(&mut word, &mut out);
    out
}

// ── The local mirror ─────────────────────────────────────────────────────────

/// Provenance for one mirrored file.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManifestEntry {
    /// Upstream catalogue entry id.
    id: u64,
    /// Upstream file id — what `downloadFile` takes.
    file_id: u64,
    /// Catalogue title, verbatim. The version lives inside it.
    title: String,
    valid_from: Option<String>,
    valid_to: Option<String>,
    /// SHA-256 of the mirrored bytes.
    ///
    /// The reason the manifest exists: BDEW reissues corrected documents under
    /// the same version, so only the hash distinguishes the copy a profile was
    /// read from.
    sha256: String,
    /// Set when the upstream entry is flagged as a correction.
    #[serde(skip_serializing_if = "Option::is_none")]
    correction_date: Option<String>,
}

/// The mirror's provenance record, keyed by file name.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Manifest {
    /// Human note — this file is generated.
    #[serde(rename = "_note")]
    note: String,
    /// Day the manifest was last reconciled against the catalogue.
    synced_at: String,
    files: BTreeMap<String, ManifestEntry>,
}

fn read_manifest(path: &Path) -> Result<Manifest, Box<dyn std::error::Error>> {
    Ok(serde_json::from_reader(std::fs::File::open(path)?)?)
}

/// Verifies a Word reading against the mirrored edition of its binding PDF.
#[must_use = "refuse an unverified Word edition before extraction"]
pub(crate) fn verify_word_edition(manifest: &Path, pdf: &str, digest: &str) -> Result<(), String> {
    let (_, expected) = word_edition(manifest, pdf)?;
    if digest != expected {
        return Err(format!(
            "Word input does not match a unique mirrored reading of {pdf}"
        ));
    }
    Ok(())
}

/// Name and digest of the unique Word reading paired with the binding PDF.
#[must_use = "refuse an ambiguous edition"]
pub(crate) fn word_edition(manifest: &Path, pdf: &str) -> Result<(String, String), String> {
    let manifest = read_manifest(manifest).map_err(|error| error.to_string())?;
    let stem = Path::new(pdf)
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("invalid binding PDF name")?;
    let expected = normalise_tokens(stem);
    let mut candidates = manifest.files.iter().filter(|(name, _)| {
        let Some(stem) = name.strip_suffix(".docx") else {
            return false;
        };
        let mut tokens = normalise_tokens(stem);
        tokens.remove("informatorische");
        tokens == expected
    });
    match (candidates.next(), candidates.next()) {
        (Some((name, entry)), None)
            if Path::new(name).file_name().and_then(|s| s.to_str()) == Some(name.as_str()) =>
        {
            Ok((name.clone(), entry.sha256.clone()))
        }
        _ => Err(format!(
            "Word input does not match a unique mirrored reading of {pdf}"
        )),
    }
}

fn sha256_of(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let mut h = Sha256::new();
    h.update(&bytes);
    Ok(hex::encode(h.finalize()))
}

// ── Reconciliation ───────────────────────────────────────────────────────────

/// What the mirror and the catalogue disagree about.
#[derive(Debug, Default, Serialize)]
struct Reconciliation {
    /// Current upstream documents with no local file.
    missing: Vec<String>,
    /// Local files whose bytes no longer match the manifest.
    drifted: Vec<String>,
    /// Manifest entries with no file on disk.
    ///
    /// Not a defect: `regulatories/` is gitignored, so a fresh clone and every
    /// CI runner have the manifest and none of the PDFs. Only a file that is
    /// *present and changed* means the bytes a profile was read from moved.
    absent: Vec<String>,
    /// Local files the manifest does not describe.
    ///
    /// Not an error: the mirror holds hand-added sources (BNetzA Festlegungen,
    /// DVGW documents) that the BDEW catalogue never listed.
    unmanifested: Vec<String>,
    /// Upstream documents that superseded one the mirror holds.
    superseded: Vec<String>,
    /// Mirrored documents BDEW reissued under the same catalogue id — a new
    /// `fileId` or `correctionDate`. The local bytes are the uncorrected ones.
    reissued: Vec<String>,
}

/// Whether two identity tokens name the same thing.
///
/// Equal, or one a prefix of the other with at least four characters in common.
/// German declension is the reason: the catalogue writes "Codeliste der
/// **europäischen** Ländercodes" while the mirror was named
/// `Codeliste_europaeische_Laendercodes`, and an exact match reports a document
/// as missing that is sitting in the directory. The four-character floor keeps
/// short version tokens (`1.0` vs `1.0a`) from collapsing into each other.
fn token_matches(want: &str, have: &str) -> bool {
    if want == have {
        return true;
    }
    let (short, long) = if want.len() < have.len() {
        (want, have)
    } else {
        (have, want)
    };
    // A version is an identity, not a word: `1.0` must not match `1.0a`.
    if short.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    short.len() >= 4 && long.starts_with(short)
}

/// The mirrored file that carries this document's identity, if any.
///
/// A local file matches when its own tokens contain every identity token of the
/// remote document. Containment rather than equality, because a hand-written
/// name may carry extra words the catalogue title does not — a Sparte spelled
/// out, or a date the title puts in prose.
fn find_local(doc: &RemoteDocument, local: &BTreeMap<String, BTreeSet<String>>) -> Option<String> {
    let want = doc.identity_tokens();
    let file_name = doc.mirror_file_name();
    let extension = Path::new(&file_name).extension();
    if want.is_empty() {
        return None;
    }
    let mut best: Option<(usize, String)> = None;
    for (name, have) in local {
        if Path::new(name).extension() != extension {
            continue;
        }
        if !want
            .iter()
            .all(|t| have.iter().any(|h| token_matches(t, h)))
        {
            continue;
        }
        // A base version's tokens are a subset of its konsolidierte sibling's,
        // so prefer the *closest* match — the file with fewest extra tokens.
        let extra = have.len().saturating_sub(want.len());
        if best.as_ref().is_none_or(|(e, _)| extra < *e) {
            best = Some((extra, name.clone()));
        }
    }
    best.map(|(_, n)| n)
}

/// Collapse catalogue entries that describe the same document.
///
/// BDEW lists some documents twice under an identical title, once with
/// `isFree: false` and once with `isFree: true`, pointing at different
/// `fileId`s. Downloading the wrong one answers `403`, and since the two are
/// indistinguishable by title the choice has to be made here: prefer the free
/// entry, and among equals the newest catalogue id.
fn dedupe(mut remote: Vec<RemoteDocument>) -> Vec<RemoteDocument> {
    remote.sort_by(|a, b| {
        a.title
            .trim()
            .cmp(b.title.trim())
            // free first, then the newest entry
            .then(b.is_free.cmp(&a.is_free))
            .then(b.id.cmp(&a.id))
    });
    remote.dedup_by(|a, b| a.title.trim() == b.title.trim());
    remote
}

/// How the catalogue's entries fall against the mirror.
#[derive(Debug, Default)]
struct Plan<'a> {
    /// In force upstream and in no local file.
    missing: Vec<&'a RemoteDocument>,
    /// Mirrored under the same catalogue id, but upstream carries another
    /// `fileId` or `correctionDate`: BDEW corrected it. Each with the local
    /// file name it replaces.
    reissued: Vec<(&'a RemoteDocument, String)>,
    /// An unchanged, recorded edition whose local copy is absent.
    restore: Vec<(&'a RemoteDocument, String)>,
    /// Superseded upstream and not mirrored — nothing cites them.
    superseded: Vec<String>,
}

/// One line of the report for a catalogue entry.
fn describe(doc: &RemoteDocument) -> String {
    format!(
        "{} [{}] valid {} → {}",
        doc.title.trim(),
        doc.variant(),
        doc.valid_from.as_deref().unwrap_or("?"),
        doc.valid_to.as_deref().unwrap_or("open"),
    )
}

/// The file name a newly fetched document takes: its generated name, or — when
/// the manifest already gives that name to another catalogue id, as for a
/// document republished under a new id with the same title — the name with the
/// new id appended, so the superseded edition stays beside it.
fn unused_name(doc: &RemoteDocument, manifest: &Manifest) -> String {
    let name = doc.mirror_file_name();
    match manifest.files.get(&name) {
        Some(e) if e.id != doc.id => match name.rsplit_once('.') {
            Some((stem, ext)) => format!("{stem}_{}.{ext}", doc.id),
            None => format!("{name}_{}", doc.id),
        },
        _ => name,
    }
}

/// Sort every mirrorable catalogue entry against the manifest and the files on
/// disk.
fn classify<'a>(
    remote: &'a [RemoteDocument],
    manifest: &Manifest,
    local_tokens: &BTreeMap<String, BTreeSet<String>>,
    today: &str,
) -> Plan<'a> {
    // Index the mirror by the upstream id it came from, so a renamed local file
    // is still recognised as the same document.
    let by_id: BTreeMap<u64, (&String, &ManifestEntry)> = manifest
        .files
        .iter()
        .map(|(name, e)| (e.id, (name, e)))
        .collect();

    // The filename-token fallback exists for files that predate the manifest.
    // A file the manifest already gives to another catalogue id is that id's;
    // letting it answer for a new id is how a living document republished
    // under a new id with an unchanged title (the Redispatch Änderungshistorie)
    // stays at its old edition.
    let unmanifested: BTreeMap<String, BTreeSet<String>> = local_tokens
        .iter()
        .filter(|(name, _)| !manifest.files.contains_key(*name))
        .map(|(n, t)| (n.clone(), t.clone()))
        .collect();

    let mut plan = Plan::default();
    for doc in remote {
        if !doc.is_mirrorable() {
            continue;
        }
        if let Some((name, entry)) = by_id.get(&doc.id) {
            if doc.file_id != Some(entry.file_id) || doc.correction_date != entry.correction_date {
                plan.reissued.push((doc, (*name).clone()));
            } else if !local_tokens.contains_key(*name) {
                plan.restore.push((doc, (*name).clone()));
            }
            continue;
        }
        // Not in the manifest — but the mirror predates the manifest, so fall
        // back to matching the local file whose name carries the same identity.
        if find_local(doc, &unmanifested).is_some() {
            continue;
        }
        if doc.is_current(today) {
            plan.missing.push(doc);
        } else {
            plan.superseded.push(doc.title.trim().to_owned());
        }
    }
    plan
}

/// Catalogue MIGs and AHBs carry publisher metadata even when the file is renamed.
fn catalogue_xml(text: &str) -> bool {
    let Ok(document) = roxmltree::Document::parse(text) else {
        return false;
    };
    let root = document.root_element();
    root.has_attribute("Versionsnummer")
        && root.has_attribute("Author")
        && (root.tag_name().name().starts_with("M_")
            || root.tag_name().name() == "Uebertragungsdatei"
            || root
                .children()
                .any(|child| child.has_tag_name("Bedingungen") || child.has_tag_name("AWF")))
}

fn check_tracked_sources(
    workspace: &Path,
    manifest: &Manifest,
) -> Result<(), Box<dyn std::error::Error>> {
    let files = std::process::Command::new("git")
        .current_dir(workspace)
        .args([
            "ls-files",
            "-z",
            "--",
            ":(icase)*.xml",
            ":(icase)*.pdf",
            ":(icase)*.docx",
            ":(icase)*.xlsx",
            ":(icase)*.xsd",
        ])
        .output()?;
    if !files.status.success() {
        return Err("git could not list tracked catalogue sources".into());
    }
    let known: BTreeSet<_> = manifest.files.values().map(|entry| &entry.sha256).collect();
    for file in std::str::from_utf8(&files.stdout)?
        .split('\0')
        .filter(|f| !f.is_empty())
    {
        let path = workspace.join(file);
        if !path.exists() {
            continue;
        }
        let xml = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"));
        let published = known.contains(&sha256_of(&path)?);
        let licensed = xml && catalogue_xml(&String::from_utf8_lossy(&std::fs::read(&path)?));
        if published || licensed {
            return Err(format!("{file}: keep the catalogue document in the local mirror").into());
        }
    }
    Ok(())
}

/// Run the sync. Returns `true` when the mirror is consistent.
pub fn run(workspace_root: &Path, args: &[String]) -> bool {
    let download = args.iter().any(|a| a == "--download");
    let offline = args.iter().any(|a| a == "--offline");
    let json_out = args.iter().any(|a| a == "--json");

    let mirror = workspace_root.join(MIRROR_DIR);
    if !mirror.is_dir() {
        eprintln!("sync-regulatories: {} does not exist", mirror.display());
        return false;
    }
    let manifest_path = mirror.join(MANIFEST);
    let mut manifest = match read_manifest(&manifest_path) {
        Ok(manifest) => manifest,
        Err(error) => {
            eprintln!(
                "sync-regulatories: cannot read {}: {error}",
                manifest_path.display()
            );
            return false;
        }
    };

    if let Err(error) = check_tracked_sources(workspace_root, &manifest) {
        eprintln!("sync-regulatories: {error}");
        return false;
    }

    let local: BTreeSet<String> = std::fs::read_dir(&mirror)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != MANIFEST)
        .collect();

    // Every local file, reduced to the tokens that identify it.
    // The *stem*, not the file name: `IFTSTA_MIG_2.0g.pdf` tokenised whole
    // yields `2.0g.pdf`, and the version no longer matches the catalogue's
    // `2.0g`.
    let local_tokens: BTreeMap<String, BTreeSet<String>> = local
        .iter()
        .map(|n| {
            let stem = n.rsplit_once('.').map_or(n.as_str(), |(s, _)| s);
            (n.clone(), normalise_tokens(stem))
        })
        .collect();

    let mut rec = Reconciliation::default();

    // ── Offline half: the manifest against the files on disk ─────────────────
    for (name, entry) in &manifest.files {
        let path = mirror.join(name);
        if !path.is_file() {
            rec.absent.push(name.clone());
            continue;
        }
        match sha256_of(&path) {
            Ok(h) if h == entry.sha256 => {}
            Ok(_) => rec.drifted.push(name.clone()),
            Err(e) => {
                eprintln!("sync-regulatories: cannot hash {name}: {e}");
                return false;
            }
        }
    }
    if offline {
        for name in &local {
            if !manifest.files.contains_key(name) {
                rec.unmanifested.push(name.clone());
            }
        }
        return report(&rec, &manifest, json_out, true);
    }

    // ── Online half: the catalogue ───────────────────────────────────────────
    let remote = match fetch_catalogue() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("sync-regulatories: cannot reach the BDEW catalogue: {e}");
            eprintln!(
                "  Re-run with --offline to check the mirror against the committed manifest."
            );
            return false;
        }
    };
    let remote = dedupe(remote);
    let today = today_iso();
    eprintln!(
        "sync-regulatories: {} catalogue entries, {} mirrorable, {} in force on {today}",
        remote.len(),
        remote.iter().filter(|d| d.is_mirrorable()).count(),
        remote
            .iter()
            .filter(|d| d.is_mirrorable() && d.is_current(&today))
            .count()
    );

    let plan = classify(&remote, &manifest, &local_tokens, &today);
    // A reissue is fetched over the file it corrects, so every reference to
    // that file name now meets the corrected bytes — and a profile whose
    // `source.sha256` was read from the old ones is refused by
    // `validate-profiles`.
    let to_download: Vec<(&RemoteDocument, String)> = plan
        .missing
        .iter()
        .map(|d| (*d, unused_name(d, &manifest)))
        .chain(plan.reissued.iter().chain(&plan.restore).cloned())
        .collect();
    rec.missing = plan.missing.iter().map(|d| describe(d)).collect();
    rec.reissued = plan
        .reissued
        .iter()
        .map(|(d, n)| format!("{n} ← {}", describe(d)))
        .collect();
    rec.superseded = plan.superseded.clone();

    if download && !to_download.is_empty() {
        eprintln!("\nDownloading {} document(s):", to_download.len());
        let mut failed: Vec<String> = Vec::new();
        for (doc, name) in &to_download {
            let Some(file_id) = doc.file_id else { continue };
            match download_file(file_id) {
                Ok(bytes) => {
                    let digest = hex::encode(Sha256::digest(&bytes));
                    if manifest.files.get(name).is_some_and(|entry| {
                        entry.file_id == file_id
                            && entry.correction_date == doc.correction_date
                            && entry.sha256 != digest
                    }) {
                        failed.push(format!(
                            "{name}: restored bytes differ from the recorded edition"
                        ));
                        continue;
                    }
                    let path = mirror.join(name);
                    if let Err(e) = std::fs::write(&path, &bytes) {
                        eprintln!("  FAILED {name}: {e}");
                        failed.push(format!("{} — {e}", doc.title.trim()));
                        continue;
                    }
                    rec.absent.retain(|candidate| candidate != name);
                    manifest.files.insert(
                        name.clone(),
                        ManifestEntry {
                            id: doc.id,
                            file_id,
                            title: doc.title.trim().to_owned(),
                            valid_from: doc.valid_from.clone(),
                            valid_to: doc.valid_to.clone(),
                            sha256: digest,
                            correction_date: doc.correction_date.clone(),
                        },
                    );
                    eprintln!("  {} ({} bytes)", name, bytes.len());
                }
                Err(e) => {
                    // One document that will not come down must not abandon the
                    // other twenty-four; the run reports what it could not get.
                    eprintln!("  FAILED {name}: {e}");
                    failed.push(format!("{} — {e}", doc.title.trim()));
                }
            }
        }
        rec.missing = failed;
        rec.reissued.clear();
    }

    // Adopt every already-mirrored document into the manifest, so the next run
    // can reconcile by id and `--offline` has something to check.
    let mut adopted = 0usize;
    for doc in &remote {
        let Some(file_id) = doc.file_id else { continue };
        if !doc.is_mirrorable() {
            continue;
        }
        let Some(name) = find_local(doc, &local_tokens) else {
            continue;
        };
        if manifest.files.contains_key(&name) {
            continue;
        }
        let Ok(sha) = sha256_of(&mirror.join(&name)) else {
            continue;
        };
        manifest.files.insert(
            name,
            ManifestEntry {
                id: doc.id,
                file_id,
                title: doc.title.trim().to_owned(),
                valid_from: doc.valid_from.clone(),
                valid_to: doc.valid_to.clone(),
                sha256: sha,
                correction_date: doc.correction_date.clone(),
            },
        );
        adopted += 1;
    }
    if adopted > 0 {
        eprintln!("adopted {adopted} already-mirrored document(s) into the manifest");
    }

    // After adoption, so a file the catalogue *does* describe is not reported
    // as unknown to it.
    for name in &local {
        if !manifest.files.contains_key(name) {
            rec.unmanifested.push(name.clone());
        }
    }

    manifest.note = "Generated by `cargo xtask sync-regulatories`. \
         Records which BDEW document each mirrored file came from, and the hash \
         of the bytes the profiles were read from — BDEW reissues corrections \
         under an unchanged version number, so the version alone cannot say \
         whether a local copy is current."
        .to_owned();
    manifest.synced_at = today.clone();
    let rendered = match serde_json::to_string_pretty(&manifest) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("sync-regulatories: cannot render the manifest: {e}");
            return false;
        }
    };
    if let Err(e) = std::fs::write(&manifest_path, rendered + "\n") {
        eprintln!("sync-regulatories: cannot write the manifest: {e}");
        return false;
    }

    report(&rec, &manifest, json_out, false)
}

/// Print the reconciliation. Returns `true` when nothing needs attention.
fn report(rec: &Reconciliation, manifest: &Manifest, json_out: bool, offline: bool) -> bool {
    if json_out {
        match serde_json::to_string_pretty(rec) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("cannot render JSON: {e}");
                return false;
            }
        }
        return rec.missing.is_empty() && rec.reissued.is_empty() && rec.drifted.is_empty();
    }
    println!(
        "\nmirror: {} file(s) with recorded provenance",
        manifest.files.len()
    );

    let mut ok = true;
    // Drift is the error: the bytes a profile was read from are not the bytes
    // on disk any more. Absence is not — see `Reconciliation::absent`.
    if !rec.drifted.is_empty() {
        ok = false;
        eprintln!(
            "\n{} file(s) changed since they were mirrored:",
            rec.drifted.len()
        );
        for f in &rec.drifted {
            eprintln!("  {f}");
        }
    }
    if !rec.absent.is_empty() {
        println!(
            "\n{} of {} recorded document(s) are not on disk — \
             `cargo xtask sync-regulatories --download` fetches them",
            rec.absent.len(),
            manifest.files.len()
        );
    }
    if !rec.missing.is_empty() {
        ok = false;
        eprintln!(
            "\n{} document(s) in force upstream but not mirrored:",
            rec.missing.len()
        );
        for f in &rec.missing {
            eprintln!("  {f}");
        }
        eprintln!("\nRe-run with --download to fetch them.");
    }
    if !rec.reissued.is_empty() {
        ok = false;
        eprintln!(
            "\n{} mirrored document(s) reissued upstream under the same catalogue id:",
            rec.reissued.len()
        );
        for f in &rec.reissued {
            eprintln!("  {f}");
        }
        eprintln!("\nRe-run with --download to fetch the corrected files.");
    }
    if !rec.superseded.is_empty() {
        println!(
            "\n{} superseded document(s) upstream are not mirrored (expected — \
             nothing cites them)",
            rec.superseded.len()
        );
    }
    if !rec.unmanifested.is_empty() {
        println!(
            "\n{} local file(s) are not in the BDEW catalogue (BNetzA Festlegungen, \
             DVGW, hand-added sources)",
            rec.unmanifested.len()
        );
    }
    if ok {
        println!(
            "\nsync-regulatories: mirror consistent{}",
            if offline { " (offline check)" } else { "" }
        );
    }
    ok
}

// ── HTTP ─────────────────────────────────────────────────────────────────────

fn client() -> Result<reqwest::blocking::Client, reqwest::Error> {
    reqwest::blocking::Client::builder()
        // The MIG PDFs run to tens of megabytes and the catalogue serves them
        // slowly; a two-minute ceiling truncated the largest ones mid-body,
        // which reqwest reports only as "error decoding response body".
        .timeout(std::time::Duration::from_secs(600))
        .connect_timeout(std::time::Duration::from_secs(30))
        .user_agent("mako-xtask/sync-regulatories (+https://github.com/hupe1980/mako)")
        .build()
}

fn fetch_catalogue() -> Result<Vec<RemoteDocument>, Box<dyn std::error::Error>> {
    let resp = client()?.get(DOCUMENTS_API).send()?.error_for_status()?;
    Ok(resp.json::<ResponseModel>()?.data)
}

fn download_file(file_id: u64) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let url = format!("{DOWNLOAD_API}/{file_id}");
    let resp = client()?.get(&url).send()?.error_for_status()?;
    Ok(resp.bytes()?.to_vec())
}

/// Today, as the catalogue writes its dates.
fn today_iso() -> String {
    let now = mako_fristen::heute();
    format!(
        "{:04}-{:02}-{:02}",
        now.year(),
        u8::from(now.month()),
        now.day()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(title: &str, file_type: &str) -> RemoteDocument {
        RemoteDocument {
            id: 1,
            file_id: Some(2),
            title: title.to_owned(),
            is_free: true,
            valid_from: None,
            valid_to: None,
            is_consolidated_reading_version: false,
            is_extraordinary_publication: false,
            is_error_correction: false,
            is_informational_reading_version: false,
            correction_date: None,
            file_type: Some(file_type.to_owned()),
        }
    }

    /// The generated name matches the convention already committed by hand, so
    /// a downloaded file lands beside its predecessors.
    #[test]
    fn unreadable_provenance_cannot_be_replaced_by_an_empty_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join(MANIFEST);
        assert!(read_manifest(&file).is_err());
        std::fs::write(&file, "{").unwrap();
        assert!(read_manifest(&file).is_err());
    }

    #[test]
    fn the_mirror_name_follows_the_committed_convention() {
        assert_eq!(
            doc("UTILMD MIG Strom S2.1", "application/pdf").mirror_file_name(),
            "UTILMD_MIG_Strom_S2.1.pdf"
        );
        assert_eq!(
            doc("APERAK AHB 1.1 ", "application/pdf").mirror_file_name(),
            "APERAK_AHB_1.1.pdf"
        );
    }

    /// A `.docx` info sheet keeps its extension; the catalogue's MIME type is
    /// the only place that says so.
    #[test]
    fn the_extension_comes_from_the_mime_type() {
        assert_eq!(
            doc(
                "UTILMD MIG Strom S2 2 info Fehlerkorrektur",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            )
            .mirror_file_name(),
            "UTILMD_MIG_Strom_S2_2_info_Fehlerkorrektur.docx"
        );
        assert_eq!(doc("Kaskade", "XSD").mirror_file_name(), "Kaskade.xsd");
        assert_eq!(
            doc(
                "Catalogue",
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            )
            .mirror_file_name(),
            "Catalogue.xlsx"
        );
    }

    /// A document with no `validTo` is open-ended and always current; one that
    /// expired yesterday is not.
    #[test]
    fn currency_is_decided_by_valid_to() {
        let mut d = doc("X", "application/pdf");
        assert!(d.is_current("2026-08-30"));
        d.valid_to = Some("2026-09-30T00:00:00".to_owned());
        assert!(d.is_current("2026-08-30"));
        d.valid_to = Some("2026-08-29T00:00:00".to_owned());
        assert!(!d.is_current("2026-08-30"));
    }

    /// A paid document has no `fileId` we may fetch, and a link-only entry has
    /// none at all.
    #[test]
    fn only_free_downloadable_entries_are_mirrorable() {
        let mut d = doc("X", "application/pdf");
        assert!(d.is_mirrorable());
        d.is_free = false;
        assert!(!d.is_mirrorable());
        d.is_free = true;
        d.file_id = None;
        assert!(!d.is_mirrorable());
    }

    #[test]
    fn word_reading_editions_keep_their_own_table_source() {
        let title = "APERAK AHB 1.0 - informatorische Lesefassung";
        let pdf = doc(title, "application/pdf");
        let word = doc(
            title,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        );
        assert!(!pdf.is_mirrorable());
        assert!(word.is_mirrorable());
        let local = BTreeMap::from([(pdf.mirror_file_name(), pdf.identity_tokens())]);
        assert_eq!(find_local(&word, &local), None);
        let mut restricted = word;
        restricted.is_free = false;
        assert!(!restricted.is_mirrorable());
    }

    #[test]
    fn publisher_tables_are_detected_independently_of_their_file_name() {
        for xml in [
            "<M_ORDERS Author='BDEW' Versionsnummer='1'/>",
            "<Uebertragungsdatei Author='BDEW' Versionsnummer='1'/>",
            "<AHB Author='BDEW' Versionsnummer='1'><AWF/></AHB>",
        ] {
            assert!(catalogue_xml(xml));
        }
        assert!(!catalogue_xml("<ScheduleMessage/>"));
    }

    #[test]
    fn only_a_tracked_catalogue_source_blocks_the_mirror_check() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .current_dir(root)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        };
        assert!(git(&["init", "--quiet"]));
        let relative = "crates/schematic.xml";
        std::fs::create_dir(root.join("crates")).unwrap();
        std::fs::write(
            root.join(relative),
            "<M_ORDERS Author='BDEW' Versionsnummer='1'/>",
        )
        .unwrap();
        assert!(check_tracked_sources(root, &Manifest::default()).is_ok());
        assert!(git(&["add", "--", relative]));
        let error = check_tracked_sources(root, &Manifest::default()).unwrap_err();
        assert!(error.to_string().contains(relative));
    }

    fn manifest_with(name: &str, id: u64, file_id: u64, correction_date: Option<&str>) -> Manifest {
        let mut m = Manifest::default();
        m.files.insert(
            name.to_owned(),
            ManifestEntry {
                id,
                file_id,
                title: "X".to_owned(),
                valid_from: None,
                valid_to: None,
                sha256: "0".repeat(64),
                correction_date: correction_date.map(str::to_owned),
            },
        );
        m
    }

    #[test]
    fn word_reading_requires_the_reviewed_kind_edition_and_digest() {
        let pdf = "APERAK_AHB_1.1.pdf";
        let doc = "APERAK_AHB_1.1_-_informatorische_Lesefassung.docx";
        let manifest = manifest_with(doc, 1, 2, None);
        let file = tempfile::NamedTempFile::new().unwrap();
        serde_json::to_writer(file.as_file(), &manifest).unwrap();
        let digest = "0".repeat(64);
        assert!(verify_word_edition(file.path(), pdf, &digest).is_ok());
        assert!(verify_word_edition(file.path(), pdf, &"1".repeat(64)).is_err());
        assert!(verify_word_edition(file.path(), "APERAK_AHB_1.0.pdf", &digest).is_err());
        assert!(verify_word_edition(file.path(), "APERAK_MIG_1.1.pdf", &digest).is_err());
    }

    /// BDEW corrects a document under its catalogue id with a new `fileId` and a
    /// `correctionDate`. A mirror that skips every id it already holds keeps the
    /// uncorrected bytes, and a profile read from them looks current.
    #[test]
    fn a_mirrored_id_with_a_new_file_is_reissued() {
        let manifest = manifest_with("X.pdf", 1, 2, None);
        let mut d = doc("X", "application/pdf");
        d.file_id = Some(3);
        d.correction_date = Some("2026-10-01T00:00:00".to_owned());
        let remote = vec![d];
        let plan = classify(&remote, &manifest, &BTreeMap::new(), "2026-11-17");
        assert!(plan.missing.is_empty());
        assert_eq!(plan.reissued.len(), 1);
        assert_eq!(plan.reissued[0].1, "X.pdf");
    }

    /// A correction date alone moves the entry too: BDEW may reissue under the
    /// same `fileId`.
    #[test]
    fn a_new_correction_date_alone_is_a_reissue() {
        let manifest = manifest_with("X.pdf", 1, 2, Some("2026-09-01T00:00:00"));
        let mut d = doc("X", "application/pdf");
        d.correction_date = Some("2026-10-01T00:00:00".to_owned());
        let remote = vec![d];
        let plan = classify(&remote, &manifest, &BTreeMap::new(), "2026-11-17");
        assert_eq!(plan.reissued.len(), 1);
    }

    /// The unchanged entry is neither missing nor reissued.
    #[test]
    fn an_unchanged_mirrored_id_is_left_alone() {
        let manifest = manifest_with("X.pdf", 1, 2, None);
        let remote = vec![doc("X", "application/pdf")];
        let absent = classify(&remote, &manifest, &BTreeMap::new(), "2026-11-17");
        assert_eq!(absent.restore[0].1, "X.pdf");
        let local = BTreeMap::from([("X.pdf".into(), BTreeSet::new())]);
        let plan = classify(&remote, &manifest, &local, "2026-11-17");
        assert!(plan.restore.is_empty());
        assert!(plan.missing.is_empty());
        assert!(plan.reissued.is_empty());
    }

    /// BDEW also republishes a living document under a *new* catalogue id with
    /// an unchanged title — the „Änderungshistorie zu den XML-Datenformaten für
    /// den Redispatch 2.0" moved from id 8268 to 8473 on 01.10.2026. The file the
    /// manifest records for the old id must not answer the filename-token
    /// fallback for the new one, or the new edition is never fetched.
    #[test]
    fn a_new_id_does_not_match_a_file_the_manifest_gives_another_id() {
        let name = "Aenderungshistorie_XML-Datenformate_Redispatch_2.0.pdf";
        let manifest = manifest_with(name, 8268, 12088, None);
        let mut d = doc(
            "Änderungshistorie zu den XML-Datenformaten für den Redispatch 2.0 ",
            "application/pdf",
        );
        d.id = 8473;
        d.file_id = Some(12327);
        let remote = vec![d];
        let local: BTreeMap<String, BTreeSet<String>> = [(
            name.to_owned(),
            normalise_tokens("Aenderungshistorie_XML-Datenformate_Redispatch_2.0"),
        )]
        .into();
        let plan = classify(&remote, &manifest, &local, "2026-11-17");
        assert_eq!(plan.missing.len(), 1);
    }

    /// A file that predates the manifest is still found by its tokens.
    #[test]
    fn an_unmanifested_file_still_answers_the_fallback() {
        let name = "Aenderungshistorie_XML-Datenformate_Redispatch_2.0.pdf";
        let mut d = doc(
            "Änderungshistorie zu den XML-Datenformaten für den Redispatch 2.0",
            "application/pdf",
        );
        d.id = 8473;
        let remote = vec![d];
        let local: BTreeMap<String, BTreeSet<String>> = [(
            name.to_owned(),
            normalise_tokens("Aenderungshistorie_XML-Datenformate_Redispatch_2.0"),
        )]
        .into();
        let plan = classify(&remote, &Manifest::default(), &local, "2026-11-17");
        assert!(plan.missing.is_empty());
    }

    /// A new id whose generated name the manifest holds for another id lands
    /// beside it, never over it.
    #[test]
    fn a_new_id_never_overwrites_another_ids_file() {
        let manifest = manifest_with("X.pdf", 1, 2, None);
        let mut d = doc("X", "application/pdf");
        d.id = 9;
        assert_eq!(unused_name(&d, &manifest), "X_9.pdf");
        d.id = 1;
        assert_eq!(unused_name(&d, &manifest), "X.pdf");
    }
}
