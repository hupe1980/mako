//! `cargo xtask event-catalog [--check]`: the CloudEvent catalog page and the
//! published JSON Schema of each type's `data`.
//!
//! Generated from three sources, so the page cannot disagree with them:
//!
//! - `crates/mako-events/src/lib.rs` — every type, its first doc line, and
//!   whether it is a phantom (`⚠ phantom:`, no service emits it);
//! - the committed `events/<type>.json` of each crate that emits the type
//!   through a payload bound to it (`mako_service::EventPayload`), written and
//!   held by that crate's own test — the crate is the type's emitter;
//! - the production source of `services/*/src`, for the services that name
//!   the type's constant.
//!
//! It writes `site/content/docs/reference/events.md` and copies each schema to
//! `site/static/schemas/events/v1/<type>.json`, its published producer schema URL.
//! `--check` refuses a page or a schema that differs.
//!
//! Every emitted type must have a producer schema. A phantom has no emitter.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const CATALOG: &str = "crates/mako-events/src/lib.rs";
const PAGE: &str = "site/content/docs/reference/events.md";
const SCHEMAS: &str = "site/static/schemas/events/v1";
/// Where the site serves [`SCHEMAS`] — `mako_service::cloudevent::SCHEMA_BASE`.
const BASE: &str = "https://hupe1980.github.io/mako/schemas/events/v1/";

/// One catalog constant.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    module: String,
    name: String,
    value: String,
    phantom: bool,
    summary: String,
}

/// The catalog constants of `src`, in declaration order.
fn parse_catalog(src: &str) -> Vec<Entry> {
    let catalog = src.split("#[cfg(test)]").next().unwrap_or_default();
    let lines: Vec<&str> = catalog.lines().collect();
    let mut module = String::new();
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("pub mod ") {
            module = rest.trim_end_matches(" {").trim().to_owned();
            continue;
        }
        let Some(rest) = t.strip_prefix("pub const ") else {
            continue;
        };
        let Some(name) = rest.split(':').next() else {
            continue;
        };
        // rustfmt moves a long value onto the next line.
        let joined = match lines.get(i + 1) {
            Some(next) if !rest.contains("= \"") => format!("{rest} {}", next.trim()),
            _ => rest.to_owned(),
        };
        let Some(value) = joined
            .split_once("= \"")
            .and_then(|(_, v)| v.split('"').next())
        else {
            continue;
        };
        let mut doc = Vec::new();
        for prev in lines[..i].iter().rev() {
            let p = prev.trim();
            if let Some(d) = p.strip_prefix("///") {
                doc.push(d.trim().to_owned());
            } else if !p.is_empty() {
                break;
            }
        }
        doc.reverse();
        let phantom = doc.iter().any(|d| d.contains("⚠ phantom:"));
        let summary = without_intra_doc_links(
            &doc.iter()
                .take_while(|d| !d.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" "),
        );
        out.push(Entry {
            module: module.clone(),
            name: name.trim().to_owned(),
            value: value.to_owned(),
            phantom,
            summary,
        });
    }
    out
}

/// A doc comment's rustdoc intra-doc links (`` [`X`] `` with no target) as plain
/// code spans: Markdown has no intra-doc links, so the page would show the
/// brackets. A real link (`` [`X`](url) ``) is kept.
fn without_intra_doc_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("[`") {
        let after = &rest[at + 2..];
        let Some(close) = after.find("`]") else { break };
        let tail = &after[close + 2..];
        out.push_str(&rest[..at]);
        if tail.starts_with('(') || tail.starts_with('[') {
            out.push_str(&rest[at..at + 2 + close + 2]);
        } else {
            out.push('`');
            out.push_str(&after[..close]);
            out.push('`');
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// `events/<type>.json` of every crate under `crates/` and `services/`:
/// type → (crate, file).
fn schema_sources(root: &Path) -> Result<BTreeMap<String, (String, PathBuf)>, Vec<String>> {
    let mut out: BTreeMap<String, (String, PathBuf)> = BTreeMap::new();
    let mut problems = Vec::new();
    for tree in ["crates", "services"] {
        let Ok(dirs) = std::fs::read_dir(root.join(tree)) else {
            continue;
        };
        let mut dirs: Vec<_> = dirs.flatten().map(|e| e.path()).collect();
        dirs.sort();
        for dir in dirs {
            let Ok(files) = std::fs::read_dir(dir.join("events")) else {
                continue;
            };
            let krate = dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let mut files: Vec<_> = files.flatten().map(|e| e.path()).collect();
            files.sort();
            for file in files {
                let Some(ty) = file
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".json"))
                else {
                    continue;
                };
                if let Some((other, _)) = out.get(ty) {
                    problems.push(format!(
                        "{ty} has a schema in both {other} and {krate} — one crate emits a type"
                    ));
                    continue;
                }
                out.insert(ty.to_owned(), (krate.clone(), file.clone()));
            }
        }
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems)
    }
}

/// The services naming each constant (`module::NAME`) in production source.
fn references(root: &Path, entries: &[Entry]) -> BTreeMap<String, BTreeSet<String>> {
    let mut texts: Vec<(String, String)> = Vec::new();
    let Ok(dirs) = std::fs::read_dir(root.join("services")) else {
        return BTreeMap::new();
    };
    for dir in dirs.flatten() {
        let svc = dir.file_name().to_string_lossy().into_owned();
        let mut files = Vec::new();
        crate::check_workflow_purity::walk_rs(&dir.path().join("src"), &mut files);
        let mut text = String::new();
        for f in files {
            if let Ok(src) = std::fs::read_to_string(&f) {
                text.push_str(&crate::check_error_tuples::production_text(&src));
                text.push('\n');
            }
        }
        texts.push((svc, text));
    }
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in entries {
        let needle = format!("{}::{}", e.module, e.name);
        for (svc, text) in &texts {
            let named = text.match_indices(&needle).any(|(at, _)| {
                text[at + needle.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
            });
            if named {
                out.entry(e.value.clone()).or_default().insert(svc.clone());
            }
        }
    }
    out
}

/// Check the declared emissions against the producer schemas.
fn check_coverage(entries: &[Entry], typed: &BTreeSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    for entry in entries {
        let has_schema = typed.contains(&entry.value);
        if entry.phantom && has_schema {
            out.push(format!(
                "{} has a producer schema but is marked as a phantom",
                entry.value
            ));
        }
        if !entry.phantom && !has_schema {
            out.push(format!(
                "{} has no producer schema; bind the emitted payload and commit events/{}.json",
                entry.value, entry.value
            ));
        }
    }
    for ty in typed {
        if !entries.iter().any(|e| e.value == *ty) {
            out.push(format!(
                "events/{ty}.json names a type the catalog does not declare"
            ));
        }
    }
    out
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|")
}

/// The page text.
fn render(
    entries: &[Entry],
    schemas: &BTreeMap<String, (String, PathBuf)>,
    refs: &BTreeMap<String, BTreeSet<String>>,
) -> String {
    let typed = entries
        .iter()
        .filter(|e| schemas.contains_key(&e.value))
        .count();
    let phantoms = entries.iter().filter(|e| e.phantom).count();
    let mut out = String::from(
        "+++\n\
         title = \"Event catalog\"\n\
         description = \"Every CloudEvent type mako declares: who emits it, who names it, and the JSON Schema of its data.\"\n\
         weight = 20\n\
         +++\n\
         <!-- Generated by `cargo xtask event-catalog` from mako-events, the committed\n     \
         events/*.json and the services' source. Do not edit: `cargo xtask\n     \
         event-catalog --check` refuses a page that differs. -->\n\n",
    );
    let _ = write!(
        out,
        "Every type an integrator can subscribe to, with a webhook endpoint or the\n\
         `GET /api/v1/events` feed of the service that emits it. Every emitted type links its producer schema. Fixed records reject unknown fields. The event’s `dataschema` identifies its\n\
         shared profile or the linked schema. A **phantom** is declared and emitted by nothing.\n\n\
         {} types: {typed} with a schema, {phantoms} phantoms.\n\n\
         | Type | Emitted by | Named in | Schema | Handling | What it says |\n\
         |---|---|---|---|---|---|\n",
        entries.len()
    );
    for e in entries {
        let emitter = schemas.get(&e.value).map(|(k, _)| k.as_str());
        let named = refs
            .get(&e.value)
            .map(|s| s.iter().cloned().collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        let schema = if emitter.is_some() {
            format!("[schema]({BASE}{}.json)", e.value)
        } else {
            "—".to_owned()
        };
        let handling = mako_events::data_handling(&e.value).map_or_else(
            || "—".to_owned(),
            |policy| match policy.personal_category() {
                Some(category) => format!("{} · GDPR {category}", policy.classification()),
                None => policy.classification().to_owned(),
            },
        );
        let what = if e.phantom {
            format!("**phantom** — {}", cell(&e.summary))
        } else {
            cell(&e.summary)
        };
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {schema} | {handling} | {what} |",
            e.value,
            emitter.unwrap_or("—"),
            if named.is_empty() {
                "—".to_owned()
            } else {
                named
            },
        );
    }
    out
}

/// A native payload describes a record or a union of records, including local definitions.
fn describes_payload(root: &serde_json::Value, schema: &serde_json::Value) -> bool {
    let schema = if let Some(reference) = schema["$ref"].as_str() {
        let Some(target) = reference
            .strip_prefix('#')
            .and_then(|path| root.pointer(path))
        else {
            return false;
        };
        if target["type"] != "object" {
            return false;
        }
        target
    } else {
        schema
    };
    if schema["type"] == "object" {
        return schema["properties"]
            .as_object()
            .is_some_and(|p| !p.is_empty());
    }
    ["oneOf", "anyOf"].iter().any(|keyword| {
        schema[keyword].as_array().is_some_and(|branches| {
            !branches.is_empty()
                && branches
                    .iter()
                    .all(|branch| describes_payload(root, branch))
        })
    })
}

/// Check fixed records at every depth, including union branches and namespace maps.
fn check_record_closure(schema: &serde_json::Value, path: &str, problems: &mut Vec<String>) {
    let names_object = schema["type"] == "object"
        || schema["type"]
            .as_array()
            .is_some_and(|types| types.iter().any(|ty| ty == "object"));
    if names_object && schema.get("properties").is_some() {
        let closed = schema["additionalProperties"] == false;
        let namespace_map = schema["propertyNames"]["pattern"].is_string()
            && schema["additionalProperties"]["type"] == "object";
        if !closed && !namespace_map {
            problems.push(format!(
                "{path}: a fixed event record must set additionalProperties to false"
            ));
        }
    }
    for keyword in ["$defs", "properties", "patternProperties"] {
        if let Some(children) = schema[keyword].as_object() {
            for (key, child) in children {
                check_record_closure(child, &format!("{path}/{keyword}/{key}"), problems);
            }
        }
    }
    for keyword in ["items", "additionalProperties", "if", "then", "else", "not"] {
        if let Some(child) = schema.get(keyword) {
            check_record_closure(child, &format!("{path}/{keyword}"), problems);
        }
    }
    for keyword in ["allOf", "anyOf", "oneOf", "prefixItems"] {
        if let Some(children) = schema[keyword].as_array() {
            for (i, child) in children.iter().enumerate() {
                check_record_closure(child, &format!("{path}/{keyword}/{i}"), problems);
            }
        }
    }
}

/// Run the generator; `check` compares instead of writing.
pub fn run(root: &Path, check: bool) -> bool {
    let Ok(src) = std::fs::read_to_string(root.join(CATALOG)) else {
        eprintln!("event-catalog: cannot read {CATALOG}");
        return false;
    };
    let entries = parse_catalog(&src);
    if entries.len() < 80 {
        eprintln!(
            "event-catalog: parsed {} types from {CATALOG}; the parser broke, not the catalog",
            entries.len()
        );
        return false;
    }
    let schemas = match schema_sources(root) {
        Ok(s) => s,
        Err(problems) => {
            for p in problems {
                eprintln!("event-catalog: {p}");
            }
            return false;
        }
    };
    let typed: BTreeSet<String> = schemas.keys().cloned().collect();
    let mut problems = check_coverage(&entries, &typed);
    let refs = references(root, &entries);
    let page = render(&entries, &schemas, &refs);

    let mut published: BTreeMap<String, String> = BTreeMap::new();
    for (ty, (_, file)) in &schemas {
        match std::fs::read_to_string(file) {
            Ok(text) => {
                match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(schema) => {
                        if schema["$id"] != format!("{BASE}{ty}.json") {
                            problems.push(format!("{ty}: $id must equal its published schema URL"));
                        }
                        if !describes_payload(&schema, &schema) {
                            problems.push(format!(
                                "{ty}: describe the producer record or its alternatives"
                            ));
                        }
                        check_record_closure(&schema, ty, &mut problems);
                    }
                    Err(e) => problems.push(format!("{}: {e}", file.display())),
                }
                published.insert(format!("{ty}.json"), text);
            }
            Err(e) => problems.push(format!("{}: {e}", file.display())),
        }
    }
    let dir = root.join(SCHEMAS);
    if check {
        if std::fs::read_to_string(root.join(PAGE)).ok().as_deref() != Some(page.as_str()) {
            problems.push(format!("{PAGE} is stale — run `cargo xtask event-catalog`"));
        }
        let mut on_disk: BTreeMap<String, String> = BTreeMap::new();
        if let Ok(files) = std::fs::read_dir(&dir) {
            for f in files.flatten() {
                if let Ok(text) = std::fs::read_to_string(f.path()) {
                    on_disk.insert(f.file_name().to_string_lossy().into_owned(), text);
                }
            }
        }
        if on_disk != published {
            problems.push(format!(
                "{SCHEMAS}/ differs from the committed events/*.json — run `cargo xtask event-catalog`"
            ));
        }
    } else if problems.is_empty() {
        let write = || -> std::io::Result<()> {
            std::fs::write(root.join(PAGE), &page)?;
            if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
            }
            std::fs::create_dir_all(&dir)?;
            for (name, text) in &published {
                std::fs::write(dir.join(name), text)?;
            }
            Ok(())
        };
        if let Err(e) = write() {
            problems.push(format!("writing the catalog: {e}"));
        }
    }
    if problems.is_empty() {
        println!(
            "event-catalog: {} types, {} with a producer schema",
            entries.len(),
            typed.len()
        );
        return true;
    }
    for p in &problems {
        eprintln!("event-catalog: {p}");
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_payload_cannot_stand_in_for_a_producer_contract() {
        for placeholder in [
            serde_json::json!({}),
            serde_json::json!({"type":"object"}),
            serde_json::json!({"anyOf":[{"$ref":"#/$defs/Reading"}, {}]}),
        ] {
            assert!(!describes_payload(&placeholder, &placeholder));
        }
    }

    #[test]
    fn a_union_branch_must_close_its_records_and_may_expose_an_extension_namespace() {
        let schema = serde_json::json!({
            "anyOf": [{"$ref":"#/$defs/Fact"}],
            "$defs": {"Fact": {
                "type":"object", "additionalProperties":false,
                "properties":{
                    "items":{"type":"array", "items":{"type":["object","null"],"properties":{"id":{"type":"string"}}}},
                    "extensions":{"type":"object","properties":{"de.mako":{}},
                        "propertyNames":{"pattern":"^[a-z]+"},"additionalProperties":{"type":"object"}}
                },
                "if":{"properties":{"items":{"minItems":1}}}
            }}
        });
        let mut problems = Vec::new();
        check_record_closure(&schema, "event", &mut problems);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("event/$defs/Fact/properties/items/items:"));
    }

    #[test]
    fn an_intra_doc_link_becomes_a_code_span_and_a_real_link_stays() {
        assert_eq!(
            without_intra_doc_links(
                "emits [`GEKUENDIGT`] per child, see [`docs`](https://x.example)"
            ),
            "emits `GEKUENDIGT` per child, see [`docs`](https://x.example)"
        );
    }

    const SRC: &str = r#"
pub mod vertrag {
    /// Ein Vertrag wurde gekündigt.
    pub const GEKUENDIGT: &str = "de.mako.vertrag.gekuendigt";
    /// Not emitted.
    ///
    /// ⚠ phantom: no emitter.
    pub const GEISTER: &str = "de.mako.vertrag.geister";
    /// Emitted, bound.
    pub const AKTIV: &str = "de.mako.vertrag.aktiv";
}
#[cfg(test)]
mod tests {
}
"#;

    #[test]
    fn the_catalog_is_parsed_with_its_phantoms() {
        let e = parse_catalog(SRC);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].value, "de.mako.vertrag.gekuendigt");
        assert_eq!(e[0].summary, "Ein Vertrag wurde gekündigt.");
        assert!(!e[0].phantom && e[1].phantom);
        assert_eq!(e[1].summary, "Not emitted.");
    }

    #[test]
    fn every_emission_and_only_an_emission_has_a_schema() {
        let entries = parse_catalog(SRC);
        let mut typed = BTreeSet::from(["de.mako.vertrag.aktiv".to_owned()]);
        assert_eq!(check_coverage(&entries, &typed).len(), 1);
        typed.insert("de.mako.vertrag.gekuendigt".to_owned());
        assert!(check_coverage(&entries, &typed).is_empty());
        typed.insert("de.mako.vertrag.geister".to_owned());
        assert!(check_coverage(&entries, &typed)[0].contains("phantom"));
        typed.insert("de.mako.unknown".to_owned());
        assert!(
            check_coverage(&entries, &typed)
                .iter()
                .any(|e| e.contains("does not declare"))
        );
    }

    #[test]
    fn a_value_wrapped_onto_the_next_line_is_read() {
        let src = "pub mod billing {\n    /// Monthly.\n    pub const LONG: &str =\n        \"de.mako.billing.a.very.long.type\";\n    pub const SHORT: &str = \"de.mako.billing.short\";\n}\n";
        let entries = parse_catalog(src);
        let values: Vec<&str> = entries.iter().map(|e| e.value.as_str()).collect();
        assert_eq!(
            values,
            ["de.mako.billing.a.very.long.type", "de.mako.billing.short"]
        );
        assert_eq!(entries[0].summary, "Monthly.");
    }

    #[test]
    fn a_stale_page_fails() {
        let real = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."));
        let root = std::env::temp_dir().join(format!("event-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("crates/mako-events/src")).unwrap();
        std::fs::create_dir_all(root.join("site/content/docs/reference")).unwrap();
        std::fs::create_dir_all(root.join("services")).unwrap();
        std::fs::copy(real.join(CATALOG), root.join(CATALOG)).unwrap();
        for (ty, (krate, file)) in schema_sources(real).unwrap() {
            let dir = root.join("crates").join(krate).join("events");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::copy(file, dir.join(format!("{ty}.json"))).unwrap();
        }
        assert!(run(&root, false), "the fixture generates");
        assert!(run(&root, true), "a generated page checks clean");
        let page = std::fs::read_to_string(root.join(PAGE)).unwrap();
        std::fs::write(root.join(PAGE), page.replacen("| `de.", "| `xx.", 1)).unwrap();
        let stale = run(&root, true);
        std::fs::write(root.join(PAGE), &page).unwrap();
        std::fs::remove_dir_all(root.join(SCHEMAS)).unwrap();
        let missing_schemas = run(&root, true);
        let _ = std::fs::remove_dir_all(&root);
        assert!(!stale, "a stale page passed --check");
        assert!(!missing_schemas, "unpublished schemas passed --check");
    }

    /// The committed page and producer schemas are current.
    #[test]
    fn the_real_tree_is_current() {
        let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."));
        assert!(run(root, true));
    }

    /// The page links the schemas where `mako_service` says they are served.
    #[test]
    fn the_base_is_mako_services() {
        let src = std::fs::read_to_string(
            Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
                .join("crates/mako-service/src/cloudevent.rs"),
        )
        .unwrap();
        assert!(src.contains(&format!("pub const SCHEMA_BASE: &str = \"{BASE}\";")));
    }
}
