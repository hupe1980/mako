//! Every Vorlauf catalogue row needs a production lookup, a rule constant read,
//! or a catalogue helper that a production caller invokes.

use crate::deadline_readers::{Readers, is_test_source};
use std::path::Path;

/// The catalogue.
const TABLE: &str = "crates/mako-fristen/src/vorlauf.rs";

/// The crate the catalogue lives in.
///
/// Excluded from the caller scan wholesale: the catalogue reaching its own rows
/// is what a table nothing consults looks like from the inside. It participates
/// only through [`helpers`], and only for a helper something outside calls.
const CATALOGUE_CRATE: &str = "crates/mako-fristen/";

/// Trees that may consult it.
const SCANNED: &[&str] = &["crates", "services"];

/// Documented operator-owned price rules outside the services’ scope.
const UNCHECKED: &[(&str, &str)] = &[
    (
        "wim.preisblatt-lf",
        "PRICAT 27002 — mako neither issues nor validates this MSB Preisblatt; the row documents \
         the window an operator's own price process must respect",
    ),
    (
        "wim.preisblatt-nb.initial",
        "PRICAT 27002 — mako neither issues nor validates this MSB Preisblatt; the row documents \
         the window an operator's own price process must respect",
    ),
    (
        "wim.preisblatt-nb.aenderung",
        "PRICAT 27002 — mako neither issues nor validates this MSB Preisblatt; the row documents \
         the window an operator's own price process must respect",
    ),
];

/// Scan the catalogue and its callers.
///
/// Returns `true` when every row is consulted or on the exemption list.
pub fn run(workspace_root: &Path) -> bool {
    let Ok(table) = std::fs::read_to_string(workspace_root.join(TABLE)) else {
        eprintln!("check-vorlauf-consulted: {TABLE} is unreadable — the scan cannot decide");
        return false;
    };
    let rows = parse_rows(&table);
    if rows.is_empty() {
        eprintln!(
            "check-vorlauf-consulted: no `VorlaufObligation` row found in {TABLE} — \
             the catalogue's shape has probably changed"
        );
        return false;
    }

    let mut callers = Readers::default();
    let mut scanned = 0usize;
    let catalogue_helpers = helpers(&table);
    let needles: Vec<&str> = ["vorlauf"]
        .into_iter()
        .chain(catalogue_helpers.iter().map(|h| h.name.as_str()))
        .chain(
            rows.iter()
                .flat_map(|r| r.consts.iter().map(String::as_str)),
        )
        .collect();
    for dir in SCANNED {
        if let Err(e) = scan_sources(
            &workspace_root.join(dir),
            workspace_root,
            &needles,
            &mut scanned,
            &mut callers,
        ) {
            eprintln!("check-vorlauf-consulted: {e}");
            return false;
        }
    }
    for helper in catalogue_helpers {
        if callers.calls.contains(&helper.name)
            && let Err(e) = callers.scan(&helper.body)
        {
            eprintln!(
                "check-vorlauf-consulted: invalid helper {}: {e}",
                helper.name
            );
            return false;
        }
    }
    if scanned == 0 {
        eprintln!(
            "check-vorlauf-consulted: the scan read no source under any of {SCANNED:?} — \
             the layout has probably changed"
        );
        return false;
    }

    let mut orphans: Vec<&str> = Vec::new();
    let mut stale: Vec<&str> = Vec::new();
    let mut consulted = 0usize;
    for row in &rows {
        let named = is_named(row, &callers);
        let exempt = UNCHECKED.iter().any(|(k, _)| *k == row.key);
        match (named, exempt) {
            (true, false) => consulted += 1,
            (false, false) => orphans.push(&row.key),
            (true, true) => stale.push(&row.key),
            (false, true) => {}
        }
    }

    if orphans.is_empty() && stale.is_empty() {
        println!(
            "check-vorlauf-consulted: {consulted} of {} catalogued Vorlauffrist(en) are \
             consulted by production code ({} operator-owned Preisblatt rules)",
            rows.len(),
            UNCHECKED.len()
        );
        return true;
    }

    for key in &orphans {
        eprintln!(
            "check-vorlauf-consulted: `{key}` is published with its citation and read by \
             nothing — either wire it or add it to UNCHECKED with what it needs"
        );
    }
    for key in &stale {
        eprintln!(
            "check-vorlauf-consulted: `{key}` is listed as not yet wired and now has a \
             caller — remove its entry from UNCHECKED"
        );
    }
    false
}

fn is_named(row: &Row, callers: &Readers) -> bool {
    callers.keys.contains(&row.key) || row.consts.iter().any(|name| callers.values.contains(name))
}

/// `src` with every comment removed — line comments (`//`, `///`, `//!`) and
/// block comments (`/* … */`, nested) — and every string, raw string and
/// character literal kept, so a key in a `"…"` literal survives and a `//`
/// inside one (a URL) is not taken for a comment.
pub(crate) fn strip_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut kept = 0usize;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                out.push_str(&src[kept..i]);
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                kept = i;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                out.push_str(&src[kept..i]);
                let mut depth = 0usize;
                while i < b.len() {
                    if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                out.push(' ');
                kept = i;
            }
            b'r' if matches!(b.get(i + 1), Some(b'"' | b'#'))
                && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) =>
            {
                let mut j = i + 1;
                let mut hashes = 0usize;
                while b.get(j) == Some(&b'#') {
                    hashes += 1;
                    j += 1;
                }
                if b.get(j) != Some(&b'"') {
                    i += 1;
                    continue;
                }
                j += 1;
                let close: Vec<u8> = std::iter::once(b'"')
                    .chain(std::iter::repeat_n(b'#', hashes))
                    .collect();
                while j < b.len() && !b[j..].starts_with(&close) {
                    j += 1;
                }
                i = (j + close.len()).min(b.len());
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            // A character literal (`'"'`, `'\''`), not a lifetime.
            b'\'' if b.get(i + 1) == Some(&b'\\') => {
                i += 2;
                while i < b.len() && b[i] != b'\'' {
                    i += 1;
                }
                i += 1;
            }
            b'\'' if b.get(i + 2) == Some(&b'\'') => i += 3,
            _ => i += 1,
        }
    }
    out.push_str(&src[kept.min(src.len())..]);
    out
}

/// One catalogued row, as far as this scan reads it.
struct Row {
    /// The lookup slug.
    key: String,
    /// Constants named in its `shape`, if any.
    consts: Vec<String>,
}

/// Every `key:` / `shape:` pair in the catalogue.
///
/// A hand-rolled scan rather than a parse: the table is a `const` array of
/// struct literals in one file, and a `syn` dependency in `xtask` to read two
/// fields would cost more than it settles.
fn parse_rows(src: &str) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut pending: Option<String> = None;
    for line in src.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("key: \"")
            && let Some(key) = rest.split('"').next()
        {
            pending = Some(key.to_owned());
        } else if let Some(rest) = line.strip_prefix("shape: ")
            && let Some(key) = pending.take()
        {
            rows.push(Row {
                key,
                consts: screaming_idents(rest),
            });
        }
    }
    rows
}

/// The `SCREAMING_SNAKE` identifiers in one expression.
fn screaming_idents(expr: &str) -> Vec<String> {
    expr.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| {
            w.len() > 3
                && w.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        })
        .map(ToOwned::to_owned)
        .collect()
}

fn scan_sources(
    dir: &Path,
    root: &Path,
    needles: &[&str],
    scanned: &mut usize,
    callers: &mut Readers,
) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if is_test_source(rel)
            || rel.starts_with(CATALOGUE_CRATE)
            || rel.components().any(|c| c.as_os_str() == "target")
        {
            continue;
        }
        if path.is_dir() {
            scan_sources(&path, root, needles, scanned, callers)?;
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && rel
                .components()
                .nth(2)
                .is_some_and(|c| c.as_os_str() == "src")
        {
            let src =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            *scanned += 1;
            if needles.iter().any(|needle| src.contains(needle)) {
                callers
                    .scan(&src)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
        }
    }
    Ok(())
}

/// A public function in the catalogue that may resolve a row.
struct Helper {
    /// Its name, as a caller would write it.
    name: String,
    /// Its source, where a key or a constant would appear.
    body: String,
}

/// The public functions of the catalogue, each with its own body.
///
/// A body runs from the signature to the first `}` in column 0, which is where a
/// top-level `fn` closes. Bounding it there rather than at the next signature
/// matters: the stretch between two functions holds the module's `pub const`
/// declarations, and absorbing those into the preceding helper credits its
/// callers with rows it never reads.
fn helpers(src: &str) -> Vec<Helper> {
    let src = strip_comments(&without_table_literal(
        src.split("#[cfg(test)]").next().unwrap_or_default(),
    ));
    let mut starts: Vec<(usize, String)> = Vec::new();
    for pat in ["\npub fn ", "\npub const fn "] {
        let mut from = 0usize;
        while let Some(i) = src[from..].find(pat) {
            let at = from + i;
            let rest = &src[at + pat.len()..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                starts.push((at, name));
            }
            from = at + pat.len();
        }
    }
    starts.sort_by_key(|(at, _)| *at);
    starts
        .iter()
        .map(|(at, name)| {
            let rest = &src[*at..];
            let end = rest.find("\n}\n").map_or(rest.len(), |i| i + 2);
            Helper {
                name: name.clone(),
                body: rest[..end].to_owned(),
            }
        })
        .collect()
}

/// The catalogue's source with the `WIM` table literal removed.
///
/// Everything from `pub const WIM` to the `];` that closes it, so the `key:`
/// fields inside cannot count as callers of themselves.
fn without_table_literal(src: &str) -> String {
    let Some(start) = src.find("pub const WIM") else {
        return src.to_owned();
    };
    let Some(end) = src[start..].find("\n];") else {
        return src[..start].to_owned();
    };
    format!("{}{}", &src[..start], &src[start + end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A helper counts only when something calls it. `rechnung_antwort_spaetester_uet`
    /// reads three rows and has no production caller, which is why the second
    /// condition exists at all.
    #[test]
    fn helpers_are_found_with_the_rows_they_resolve() {
        let hs = helpers(
            "\npub fn anmeldung_vorlauf(e: bool) -> VorlaufShape {\n\
             vorlauf(\"wim.anmeldung-msb\")\n}\n\
             \npub fn realisierungskorridor(d: Date) -> R {\n\
             REALISIERUNGSKORRIDOR_WT\n}\n",
        );
        assert_eq!(hs.len(), 2);
        assert_eq!(hs[0].name, "anmeldung_vorlauf");
        assert!(hs[0].body.contains("wim.anmeldung-msb"));
        assert_eq!(hs[1].name, "realisierungskorridor");
        assert!(
            !hs[1].body.contains("wim.anmeldung-msb"),
            "a helper must not absorb the one before it"
        );
    }

    /// A body stops at its own closing brace, so module constants declared
    /// between two functions belong to neither.
    #[test]
    fn a_helper_body_stops_at_its_closing_brace() {
        let hs = helpers(
            "\npub fn reads_nothing() -> u32 {\n    7\n}\n\
             \n/// Between the two.\npub const ANTWORT_IMS_RECHNUNG_NB_WT: u32 = 4;\n\
             \npub fn also_reads_nothing() -> u32 {\n    8\n}\n",
        );
        assert_eq!(hs.len(), 2);
        assert!(
            !hs[0].body.contains("ANTWORT_IMS_RECHNUNG_NB_WT"),
            "a constant after the closing brace is not part of the helper"
        );
    }

    /// The table literal is dropped, and only it.
    #[test]
    fn the_table_cannot_count_as_its_own_caller() {
        let src = "fn helper() { vorlauf(\"wim.anmeldung-msb\") }\n\
                   pub const WIM: &[VorlaufObligation] = &[\n\
                   key: \"wim.ende-msb\",\n\
                   ];\n\
                   fn after() { vorlauf(\"wim.verpflichtungsanfrage\") }";
        let out = without_table_literal(src);
        assert!(
            out.contains("wim.anmeldung-msb"),
            "helpers before it survive"
        );
        assert!(
            out.contains("wim.verpflichtungsanfrage"),
            "code after it survives"
        );
        assert!(!out.contains("wim.ende-msb"), "the table itself is dropped");
    }

    /// A doc comment that quotes a key is a claim about a reader, not a reader:
    /// the 21029 row was certified by exactly such a comment on
    /// `SendVorabinformation`.
    #[test]
    fn a_key_named_only_in_a_comment_is_not_consulted() {
        let row = Row {
            key: "wim.vorabinformation-ersteinbau-ims".to_owned(),
            consts: vec!["VORAB_MONATE".to_owned()],
        };
        for only_in_a_comment in [
            "/// checked against `vorlauf(\"wim.vorabinformation-ersteinbau-ims\")`\npub struct S;",
            "//! \"wim.vorabinformation-ersteinbau-ims\"\nfn f() {}",
            "fn f() { /* VORAB_MONATE */ }",
            r#"fn f() { let s = "wim.vorabinformation-ersteinbau-ims"; }"#,
            r#"const KEY: &str = "wim.vorabinformation-ersteinbau-ims";"#,
            r#"fn f() { let s = "VORAB_MONATE"; }"#,
            r#"#[tokio::test] async fn only_in_tests() { vorlauf("wim.vorabinformation-ersteinbau-ims"); }"#,
            r#"impl S { #[cfg(all(feature="meter",test))] fn check() { vorlauf("wim.vorabinformation-ersteinbau-ims"); } }"#,
            r#"#![cfg(test)] fn check() { vorlauf("wim.vorabinformation-ersteinbau-ims"); }"#,
            r#"#[cfg(test)] mod checks { fn read() { vorlauf("wim.vorabinformation-ersteinbau-ims"); } }"#,
            "fn f() { /* outer /* \"wim.vorabinformation-ersteinbau-ims\" */ */ }",
        ] {
            assert!(
                {
                    let mut readers = Readers::default();
                    readers.scan(only_in_a_comment).unwrap();
                    !is_named(&row, &readers)
                },
                "{only_in_a_comment}"
            );
        }
        for in_code in [
            "fn f() { vorlauf(\"wim.vorabinformation-ersteinbau-ims\") } // read",
            "const U: &str = \"https://x\"; fn f() { g(VORAB_MONATE) }",
            "fn f() { let c = '\"'; vorlauf(\"wim.vorabinformation-ersteinbau-ims\") }",
            "fn f<'a>(x: &'a str) { vorlauf(r#\"wim.vorabinformation-ersteinbau-ims\"#) }",
        ] {
            let mut readers = Readers::default();
            readers.scan(in_code).unwrap();
            assert!(is_named(&row, &readers), "{in_code}");
        }
        // A string holding `//` does not swallow the code after it.
        assert!(strip_comments("let u = \"a//b\"; KEEP").contains("KEEP"));
    }

    /// A scan that read nothing certifies nothing.
    #[test]
    fn refuses_a_tree_it_found_nothing_in() {
        assert!(!run(Path::new("/nonexistent-mako-root")));
    }

    /// Every exemption says what wiring it needs, not merely that it is one.
    #[test]
    fn every_exemption_states_what_it_needs() {
        for (key, reason) in UNCHECKED {
            assert!(!key.is_empty());
            assert!(
                reason.len() > 40,
                "{key}'s exemption must say what wiring it needs"
            );
        }
    }

    /// The exemption list names real rows. A typo would silently exempt nothing
    /// and leave the row it meant to cover reported as an orphan — which fails
    /// loudly — but a *renamed* row would leave a dead entry behind.
    #[test]
    fn no_exemption_names_a_row_that_is_gone() {
        let table = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../crates/mako-fristen/src/vorlauf.rs"
        ))
        .expect("the catalogue is a workspace file");
        let keys: Vec<String> = parse_rows(&table).into_iter().map(|r| r.key).collect();
        for (key, _) in UNCHECKED {
            assert!(
                keys.iter().any(|k| k == key),
                "UNCHECKED names `{key}`, which the catalogue no longer has"
            );
        }
    }

    /// The row scan reads both fields, and misses neither a keyless shape nor a
    /// shape built from a constant.
    #[test]
    fn rows_carry_their_key_and_their_constants() {
        let rows = parse_rows(
            r#"
            VorlaufObligation {
                key: "wim.ende-msb",
                shape: VorlaufShape::LatestWerktageBefore(ABMELDUNG_WT),
            },
            VorlaufObligation {
                key: "wim.gmsb-uebernahme-anstoss",
                shape: VorlaufShape::LatestWerktageBefore(4),
            },
            "#,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key, "wim.ende-msb");
        assert_eq!(rows[0].consts, ["ABMELDUNG_WT"]);
        assert_eq!(rows[1].key, "wim.gmsb-uebernahme-anstoss");
        assert!(rows[1].consts.is_empty());
    }

    /// Only `SCREAMING_SNAKE` names count — a variant name is not a constant a
    /// caller can be found by.
    #[test]
    fn variant_names_are_not_mistaken_for_constants() {
        assert!(screaming_idents("VorlaufShape::LatestWerktageBefore(20)").is_empty());
        assert_eq!(
            screaming_idents("VorlaufShape::Korridor(REALISIERUNGSKORRIDOR_WT)"),
            ["REALISIERUNGSKORRIDOR_WT"]
        );
    }
}
