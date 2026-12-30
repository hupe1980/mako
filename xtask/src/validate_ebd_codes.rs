//! Compare the compiled Antwortcode catalogues with the BDEW *Entscheidungsbaum-Diagramme und Codelisten*.
//!
//! The same code can confirm in one tree and refuse in another. Check code membership
//! in both directions for each implemented tree and compare the published Cluster where
//! the document prints one. Codelisten tables without a Cluster establish membership only.
//! [`KNOWN_UNCARRIED`] records published omissions and their reasons.
//!
//! Requires the PDF from `cargo xtask sync-regulatories --download` and Poppler's `pdftotext`.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

/// Where the mirrored BDEW documents live.
const MIRROR_DIR: &str = "regulatories/bdew-mako";

/// The catalogue's source, as `mako-pruefung`'s module docs cite it.
const EBD_STEM: &str = "Entscheidungsbaum-Diagramme_und_Codelisten";

/// BDEW qualifies some names by level, e.g. Ablehnung auf Kopfebene.
fn printed_cluster(printed: &str) -> Option<mako_pruefung::codes::Cluster> {
    use mako_pruefung::codes::Cluster;
    let printed = normalise(printed);
    [
        (
            "ablehnung der gesamten liste",
            Cluster::AblehnungDerGesamtenListe,
        ),
        (
            "korrekturliste wegen ablehnung",
            Cluster::KorrekturlisteWegenAblehnung,
        ),
        ("keine anderung der daten", Cluster::KeineAenderungDerDaten),
        ("anderung der daten", Cluster::AenderungDerDaten),
        ("zustimmung", Cluster::Zustimmung),
        ("ablehnung", Cluster::Ablehnung),
        ("abweisung", Cluster::Abweisung),
        ("reklamation", Cluster::Reklamation),
        ("erfolgreich", Cluster::Erfolgreich),
        ("gescheitert", Cluster::Gescheitert),
    ]
    .into_iter()
    .find_map(|(name, cluster)| {
        (printed == name
            || printed
                .strip_prefix(name)
                .is_some_and(|rest| rest.starts_with(' ')))
        .then_some(cluster)
    })
}

struct Entry {
    tree: &'static str,
    code: &'static str,
    cluster: mako_pruefung::codes::Cluster,
    file: &'static str,
}

pub fn run(workspace_root: &str) -> bool {
    let root = Path::new(workspace_root);

    let Some(pdf) = newest_ebd(&root.join(MIRROR_DIR)) else {
        eprintln!(
            "validate-ebd-codes: SKIPPED — no {EBD_STEM}*.pdf under {MIRROR_DIR}. \
             Run `cargo xtask sync-regulatories --download` to fetch it."
        );
        return true;
    };
    let text = match layout_text(&pdf) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("validate-ebd-codes: SKIPPED — pdftotext is unavailable");
            return true;
        }
        Err(error) => {
            eprintln!("validate-ebd-codes: {}: {error}", pdf.display());
            return false;
        }
    };

    let doc = parse_document(&text);
    let entries = catalogue();
    if entries.is_empty() {
        eprintln!("validate-ebd-codes: no decision codes in the compiled catalogues");
        return false;
    }

    let mut errors: Vec<String> = Vec::new();
    let mut trees_seen: BTreeSet<&str> = BTreeSet::new();
    // The catalogue indexed the way the completeness check below reads it.
    let mut by_tree: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for e in &entries {
        by_tree.entry(e.tree).or_default().insert(e.code);
    }
    let mut clustered = 0usize;
    let mut unlabelled = 0usize;

    for e in &entries {
        trees_seen.insert(e.tree);
        let Some(tree) = doc.get(e.tree) else {
            errors.push(format!(
                "{}: tree {} is not a heading in {} — mako answers with a tree the \
                 document does not publish",
                e.file,
                e.tree,
                pdf.file_name().unwrap_or_default().to_string_lossy()
            ));
            continue;
        };
        if !tree.codes.contains(e.code) {
            errors.push(format!(
                "{}: {} does not publish code {} — every code must come from the tree \
                 that answers with it",
                e.file, e.tree, e.code
            ));
            continue;
        }
        match tree.clusters.get(e.code) {
            // Without a printed cluster, the PDF establishes membership only.
            None => unlabelled += 1,
            Some(printed) => {
                clustered += 1;
                if printed_cluster(printed) != Some(e.cluster) {
                    errors.push(format!(
                        "{}: {} {} is Cluster::{:?} in mako but „{}\" in the EBD — the \
                         same code with the opposite meaning reaches the wire",
                        e.file, e.tree, e.code, e.cluster, printed
                    ));
                }
            }
        }
    }

    // ── The other direction: codes the document publishes and mako omits ─────
    //
    // The check above can only be as complete as the catalogue is, so a whole
    // branch of a tree can be missing without a single disagreement: in
    // `E_0607`, Prüfschritt 10 „nein" opens an erzeugende branch with six codes
    // of its own — its **Zustimmung** among them — and a catalogue without them
    // confirms an erzeugende Abmeldung with the verbrauchend branch's `A11`
    // while every other guard passes.
    for (tree, mako_codes) in &by_tree {
        let Some(published) = doc.get(*tree) else {
            continue; // already reported above
        };
        let missing: Vec<&String> = published
            .codes
            .iter()
            .filter(|c| !mako_codes.contains(c.as_str()))
            .filter(|c| !is_exempt(tree, c))
            .collect();
        if !missing.is_empty() {
            errors.push(format!(
                "{tree}: the EBD publishes {} code(s) mako's catalogue omits — {}. A code \
                 mako does not carry is a branch mako cannot answer from, and it answers \
                 from the wrong one instead. Add them, or list them in KNOWN_UNCARRIED \
                 with the reason.",
                missing.len(),
                missing
                    .iter()
                    .map(|c| c.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }

    if errors.is_empty() {
        println!(
            "validate-ebd-codes: {} code(s) across {} tree(s) agree with {} \
             ({clustered} Cluster-annotated, {unlabelled} without a printed Cluster)",
            entries.len(),
            trees_seen.len(),
            pdf.file_name().unwrap_or_default().to_string_lossy(),
        );
        return true;
    }
    for e in &errors {
        eprintln!("ERROR  {e}");
    }
    eprintln!(
        "\nvalidate-ebd-codes: {} disagreement(s) with the published EBD",
        errors.len()
    );
    false
}

/// Codes the completeness check must not report for a tree, with the reason.
///
/// Two kinds of entry, and they are not the same thing:
///
/// - **Scan noise.** A section's codes are every code-shaped token in its text,
///   so a Prüfschritt that *quotes* another tree's code („wurde der Code A30 …
///   verwendet?") contributes it, and a Codelisten table printed after the last
///   `E_####` heading of a chapter is attributed to that tree. Neither is an
///   omission.
/// - **A tracked gap.** `"*"` exempts the whole tree; use it only with a pointer
///   to where the work is recorded, never to quiet a finding.
const KNOWN_UNCARRIED: &[(&str, &str, &str)] = &[
    (
        "E_3013",
        "ZG4",
        "printed in the tree's Codeliste G_0034 (EBD 4.3 Kap. 13.13.1.4), which mako \
         catalogues under its own number for the Antwort 44157; E_3013_CODES is G_0031's",
    ),
    (
        "E_3013",
        "ZJ5",
        "printed in the tree's Codeliste G_0036 (EBD 4.3 Kap. 13.13.1.2), which mako \
         catalogues under its own number for the Ablehnung 44182; E_3013_CODES is G_0031's",
    ),
    (
        "E_0623",
        "A30",
        "quoted by Prüfschritt 50: „wurde der Code A30 … verwendet?“ — an E_0624 code",
    ),
    (
        "E_0623",
        "A41",
        "quoted by Prüfschritt 440, the Tranchen twin of A30 — an E_0624 code",
    ),
    (
        "E_0275",
        "E15",
        "from the Codelisten table that follows chapter 10, not from this tree",
    ),
    ("E_0275", "Z13", "same table as E15"),
    ("E_0275", "Z15", "same table as E15"),
    ("E_0275", "Z21", "same table as E15"),
    (
        "E_0443",
        "E14",
        "from the S_0087 „Ablehnung Anfrage Stornierung“ Codeliste that follows the tree \
         (EBD 4.3 Kap. 6.27.2), not from this tree",
    ),
    (
        "E_0443",
        "E15",
        "from the S_0086 „Bestätigung Anfrage Stornierung“ Codeliste that follows the tree \
         (EBD 4.3 Kap. 6.27.1), not from this tree",
    ),
    ("E_0443", "Z14", "same S_0087 table as E14"),
    ("E_0443", "ZE1", "same S_0087 table as E14"),
    (
        "E_0406",
        "*",
        "the Netznutzungsabrechnung check covers specific header, position and total findings \
         from EBD 4.3 ch. 6.10.1, pp. 99 ff.",
    ),
];

/// Is this code exempt from the completeness check for this tree?
fn is_exempt(tree: &str, code: &str) -> bool {
    KNOWN_UNCARRIED
        .iter()
        .any(|(t, c, _)| *t == tree && (*c == code || *c == "*"))
}

// ── the document ──────────────────────────────────────────────────────────────

#[derive(Default)]
struct Tree {
    /// Every code token appearing anywhere in the tree's section.
    codes: BTreeSet<String>,
    /// The Cluster printed for a code, where the tree prints one.
    clusters: BTreeMap<String, String>,
}

/// Split the extracted text into tree sections and read each one's codes.
///
/// Headings look like `17.1.3          E_0510_Anmeldung prüfen`. The table of
/// contents uses the same shape padded with dot leaders, so those lines are
/// dropped rather than parsed as sections.
///
/// # A tree's codes are often printed in a *separate* section
///
/// Only the Prüfschritt trees carry their codes inline. The WiM trees put
/// theirs in a `G_####` Codeliste beside the tree, and the document does it two
/// ways: nested (`14.7.1 E_2014` → `14.7.1.1 G_0083`) and as following siblings
/// (`14.3.7 E_2004` → `14.3.8 G_0072`, `14.3.9 G_0073`). Attributing those codes
/// to the `G_####` alone would report every one of them as unpublished by the
/// tree that actually answers with them.
///
/// So a section contributes its codes to itself, to every heading whose section
/// number is a dotted prefix of its own, and — when it is a `G_####` or
/// `S_####` Codeliste — to the nearest `E_####` tree heading before it, which
/// is the tree it lists codes for.
///
/// A Codeliste is a section of its own because its rows are read differently
/// from a tree's: see [`code_tokens`].
fn parse_document(text: &str) -> BTreeMap<String, Tree> {
    let lines: Vec<&str> = text.lines().collect();
    let heads: Vec<(usize, String, String)> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| !l.contains("...."))
        .filter_map(|(i, l)| heading(l).map(|(num, id)| (i, num, id)))
        .collect();

    // Every heading is a tree the document publishes, whether or not the
    // section prints a code table — a tree that decides purely by branching to
    // another one (`E_0513`) has no codes of its own, and must still be known.
    let mut out: BTreeMap<String, Tree> = BTreeMap::new();
    for (_, _, id) in &heads {
        out.entry(id.clone()).or_default();
    }
    for (n, (start, num, _)) in heads.iter().enumerate() {
        let end = heads.get(n + 1).map_or(lines.len(), |(i, ..)| *i);
        let (_, _, id) = &heads[n];
        // This section, every ancestor section by number, and — for a
        // `G_####`/`S_####` Codeliste — the tree it lists codes for.
        let mut owners: Vec<&String> = heads
            .iter()
            .filter(|(_, other, _)| is_ancestor_or_self(other, num))
            .map(|(_, _, oid)| oid)
            .collect();
        let codeliste = is_codeliste_id(id);
        if codeliste {
            if let Some((_, _, tree)) = heads[..n]
                .iter()
                .rev()
                .find(|(_, _, other)| other.starts_with('E'))
            {
                owners.push(tree);
            }
        }
        for (li, line) in lines[*start..end].iter().enumerate() {
            for tok in code_tokens(line, codeliste) {
                // `Cluster:` sits in the Hinweis column — same line as the code,
                // or the next one when the row wraps.
                let cluster = cluster_after(line, &tok).or_else(|| {
                    lines
                        .get(*start + li + 1)
                        .and_then(|nx| cluster_at_start(nx))
                });
                for id in &owners {
                    let entry = out.entry((*id).clone()).or_default();
                    entry.codes.insert(tok.clone());
                    if let Some(c) = cluster.clone() {
                        entry.clusters.entry(tok.clone()).or_insert(c);
                    }
                }
            }
        }
    }
    out
}

/// `14.7.1` is an ancestor of `14.7.1.1`, and of itself. `14.7.10` is not.
fn is_ancestor_or_self(maybe_ancestor: &str, section: &str) -> bool {
    section == maybe_ancestor
        || (section.starts_with(maybe_ancestor)
            && section.as_bytes().get(maybe_ancestor.len()) == Some(&b'.'))
}

/// `12.3.4   E_0510_…` → `("12.3.4", "E_0510")`.
fn heading(line: &str) -> Option<(String, String)> {
    let t = line.trim_start();
    let mut it = t.split_whitespace();
    let num = it.next()?;
    if !num.starts_with(|c: char| c.is_ascii_digit())
        || !num.chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        return None;
    }
    // `E_0510_Anmeldung prüfen` — the id is the first six characters; the
    // underscore after them separates it from the tree's name, and splitting on
    // the *first* underscore would yield `E`.
    //
    // The separator is not always there. EBD 4.3 Kap. 8.14.2 prints
    // „E_0567 Nichtzahlungsavis prüfen" with a space, and requiring the
    // underscore made that whole tree unknown to this guard — so a catalogue
    // entry for it was reported as answering with a tree the document does not
    // publish, which is the opposite of the truth.
    let word = it.next()?;
    let id = match word.len() {
        6 => word,
        n if n > 6 && word.as_bytes()[6] == b'_' => &word[..6],
        _ => return None,
    };
    is_tree_id(id).then(|| (num.to_owned(), id.to_owned()))
}

/// `E_0510` / `G_0083` / `S_0109` — one letter, an underscore, four digits.
fn is_tree_id(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 6
        && matches!(b[0], b'E' | b'G' | b'S')
        && b[1] == b'_'
        && b[2..].iter().all(u8::is_ascii_digit)
}

/// A separately numbered Codeliste: `G_####` (Gas) or `S_####` (Strom).
fn is_codeliste_id(id: &str) -> bool {
    id.starts_with('G') || id.starts_with('S')
}

/// The answer-code tokens on one line.
///
/// Two code spaces appear: the `A##` of a Prüfschritt tree and the
/// `Code / Nutzung / Name` table of a Codeliste, whose codes are numeric or
/// `Z##`/`E##`. A Codeliste row is recognised by its Nutzung column — `O`, `M`
/// or `X`, depending on the table — so prose that happens to contain a number
/// is not mistaken for a code.
///
/// Inside a Codeliste (`in_codeliste`) the Nutzung column is required of an
/// `A##` as well. A Codeliste's Bedingung column names codes of **another**
/// list: `S_0109` (EBD 4.3 Kap. 6.10.4, S. 157–159) admits `Z58` only after a
/// REMADV that refused with `A01` or `A02` of `E_0406`, and those two are not
/// codes `S_0109` publishes. A published row carries its Nutzung; a quoted
/// precondition does not.
fn code_tokens(line: &str, in_codeliste: bool) -> Vec<String> {
    let f: Vec<&str> = line.split_whitespace().collect();
    let mut out = Vec::new();
    for (i, w) in f.iter().enumerate() {
        let w = w.trim_end_matches(['.', ',']);
        // Either code space: an `A##` needs no context, a Codelisten code is
        // only a code when the Nutzung column follows it.
        let nutzung_follows = matches!(f.get(i + 1), Some(&"O") | Some(&"M") | Some(&"X"));
        let is_code = (is_a_code(w) && (nutzung_follows || !in_codeliste))
            || (nutzung_follows && is_listed_code(w));
        if is_code {
            out.push(w.to_owned());
        }
    }
    out
}

/// `A01`, `A100`, `AC1`, `AE6`, `AF2` — the Prüfschritt code space.
///
/// The lettered forms are **not** just `AC#`. EBD 4.3 uses `AE6`–`AE9` and
/// `AF0`–`AF2` in the Messstellenbetrieb trees; hard-coding `C` makes every
/// one of them invisible to this guard — including to the completeness check
/// below, which can only report a code it can recognise — and a tree that
/// publishes nothing but lettered codes passes against an empty set.
fn is_a_code(w: &str) -> bool {
    let b = w.as_bytes();
    match b {
        [b'A', c, d] if c.is_ascii_uppercase() => d.is_ascii_digit(),
        [b'A', rest @ ..] if (2..=3).contains(&rest.len()) => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    }
}

/// A Codelisten code: `5`, `53`, `Z01`, `E15`, `ZB6`.
fn is_listed_code(w: &str) -> bool {
    !w.is_empty()
        && w.len() <= 3
        && w.bytes()
            .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
        && w.bytes().any(|c| c.is_ascii_digit())
}

fn cluster_after(line: &str, code: &str) -> Option<String> {
    let at = line.find(code)?;
    cluster_value(&line[at + code.len()..])
}

fn cluster_at_start(line: &str) -> Option<String> {
    cluster_value(line)
}

fn cluster_value(s: &str) -> Option<String> {
    let rest = s.split_once("Cluster:")?.1.trim();
    (!rest.is_empty()).then(|| rest.to_owned())
}

fn normalise(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .replace('ä', "a")
        .replace('ö', "o")
        .replace('ü', "u")
        .replace('ß', "ss")
}

// ── the catalogue ─────────────────────────────────────────────────────────────

fn catalogue() -> Vec<Entry> {
    use mako_pruefung::{codes::CODELISTEN, emob::codes::EMOB_TREES, mabis::codes::MABIS_TREES};

    let mut entries = Vec::new();
    for (file, tables) in [
        ("crates/mako-pruefung/src/codes.rs", CODELISTEN),
        ("crates/mako-pruefung/src/emob/codes.rs", EMOB_TREES),
        ("crates/mako-pruefung/src/mabis/codes.rs", MABIS_TREES),
    ] {
        for &(tree, answers) in tables {
            for answer in answers {
                entries.push(Entry {
                    tree,
                    code: answer.code,
                    cluster: answer.cluster,
                    file,
                });
            }
        }
    }
    entries
}

fn newest_ebd(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "pdf")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|name| name.starts_with(EBD_STEM))
        })
        .max_by_key(|path| {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let edition = name
                .strip_prefix(EBD_STEM)
                .unwrap_or_default()
                .trim_start_matches('_')
                .split('_')
                .next()
                .unwrap_or_default();
            let version: Vec<u32> = edition
                .split('.')
                .filter_map(|part| part.parse().ok())
                .collect();
            // The mirror names corrections DD.MM.YYYY, so filename order can select an older correction.
            let correction = name
                .rsplit_once("_Stand_")
                .map(|(_, date)| date.split('.').rev().collect::<Vec<_>>().join(""));
            (version, correction, path.clone())
        })
}

fn layout_text(pdf: &Path) -> std::io::Result<String> {
    let output = std::process::Command::new("pdftotext")
        .arg("-layout")
        .arg(pdf)
        .arg("-")
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    String::from_utf8(output.stdout).map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::printed_cluster;
    use mako_pruefung::codes::Cluster;

    #[test]
    fn edition_and_correction_date_select_the_latest_source() {
        let mirror = tempfile::tempdir().unwrap();
        for suffix in [
            "4.9",
            "4.10",
            "4.10_-_Stand_23.06.2026",
            "4.10_-_Stand_19.11.2026",
        ] {
            std::fs::write(
                mirror
                    .path()
                    .join(format!("{}_{suffix}.pdf", super::EBD_STEM)),
                [],
            )
            .unwrap();
        }
        let newest = super::newest_ebd(mirror.path()).unwrap();
        assert_eq!(
            newest,
            mirror
                .path()
                .join(format!("{}_4.10_-_Stand_19.11.2026.pdf", super::EBD_STEM))
        );
    }

    #[test]
    fn an_unreadable_mirrored_document_fails_validation() {
        if std::process::Command::new("pdftotext")
            .arg("-v")
            .output()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let mirror = root.path().join(super::MIRROR_DIR);
        std::fs::create_dir_all(&mirror).unwrap();
        std::fs::write(mirror.join(format!("{}.pdf", super::EBD_STEM)), b"invalid").unwrap();
        assert!(!super::run(root.path().to_str().unwrap()));
    }

    /// A Codeliste's Bedingung column quotes the codes of the list the previous
    /// answer drew from. Read as published, they are nine codes `E_0452` would
    /// have to carry and does not have — or, once listed as exempt, nine holes
    /// in the completeness check.
    #[test]
    fn a_quoted_precondition_is_not_a_code_the_codeliste_publishes() {
        // EBD 4.3 Kap. 6.10.3–6.10.5, S. 157–160, in `pdftotext -layout` order,
        // abridged: the rows `Z59`, `Z60` and `Z62`, the page breaks, what
        // `Z61` prints after its code list, the continuation lines of `A99`
        // and the prose under `E_0407` are left out.
        let excerpt = "\
6.10.3         E_0452_Nicht-Zahlungsavis prüfen

6.10.4         S_0109_Nichtzahlungsavis prüfen

 Code          Nutzung                   Bedingung bei Nut-             Bedingung bei Nutzung von         Name
                                         zung der Codes aus             Codes aus dem EBD E_0406
                                         S_0103
 Z58           X                        --                              Dieser Code ist nur zu verwen-    Anmeldung wurde bestätigt
                                                                        den, wenn in vorheriger REMADV
                                                                        zur Ablehnung der Zahlung einer
                                                                        der Codes

                                                                        A01
                                                                        A02

                                                                        verwendet wurde.

 Z61           X                        Dieser Code ist nur zu          Dieser Code ist nur zu verwen-      NN-MSCONS wurde übersendet
                                        verwenden, wenn in              den, wenn in vorheriger REMADV
                                        vorheriger REMADV               zur Ablehnung der Zahlung einer
                                        zur Ablehnung der               der Codes
                                        Zahlung der Code Z07
                                                                        A13
                                        = \"Netznutzungsmess-
                                                                        A14
                                        werte / - energiemen-
                                                                        A15
                                        gen fehlen\"
                                                                        A34
                                        verwendet wurde.
                                                                        verwendet wurde.

 A99           X                        Dieser Code ist nur zu          Dieser Code ist nur zu verwen-   Sonstiges (erfordert Erläuterung im Segment FTX)

6.10.5          E_0407_erneut Netznutzungsabrechnung prüfen

 900           Ist ein zuvor nicht spezifizierter Fehler aufgetreten?   ja           A70   Cluster: Ablehnung
";
        let doc = super::parse_document(excerpt);
        let codes = |id: &str| -> Vec<&str> {
            doc.get(id)
                .unwrap_or_else(|| panic!("{id} is a section"))
                .codes
                .iter()
                .map(String::as_str)
                .collect()
        };
        // The Codeliste is a section of its own and lends its rows to the tree
        // it is printed under.
        assert_eq!(codes("S_0109"), ["A99", "Z58", "Z61"]);
        assert_eq!(codes("E_0452"), ["A99", "Z58", "Z61"]);
        // A Prüfschritt tree's `A##` needs no Nutzung column.
        assert_eq!(codes("E_0407"), ["A70"]);
        assert_eq!(super::code_tokens(" A01", true), Vec::<String>::new());
        assert_eq!(super::code_tokens(" A01", false), ["A01"]);
        assert_eq!(super::code_tokens(" A99   X   Sonstiges", true), ["A99"]);
    }

    #[test]
    fn the_whole_list_refusal_is_distinct_from_a_qualified_refusal() {
        assert_eq!(
            printed_cluster("Ablehnung der gesamten Liste"),
            Some(Cluster::AblehnungDerGesamtenListe)
        );
        assert_eq!(
            printed_cluster("Ablehnung auf Kopfebene"),
            Some(Cluster::Ablehnung)
        );
        assert_eq!(
            printed_cluster("Korrekturliste wegen Ablehnung"),
            Some(Cluster::KorrekturlisteWegenAblehnung)
        );
        assert_eq!(printed_cluster("unbekannt"), None);
    }
}
