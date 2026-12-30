//! Guard: a service's OpenAPI document says less with no change.
//!
//! A response typed as a bare JSON value, or an operation without a word on
//! what it does, reaches an integrator as „some object" and the Desk as
//! `unknown`: the read is cast by hand, and the next renamed field breaks it
//! where nobody compiles. The documents hold both, so the guard is a ratchet:
//! `xtask/openapi-ceilings.json` states how many a service may have, a change
//! may lower the number and never raise it, and a service the file does not
//! name may have none.
//!
//! - *untyped*: a JSON body of a 2xx answer whose schema names no field, no
//!   type below it and no component — `body = serde_json::Value`.
//! - *undescribed*: an operation with neither a summary nor a description.
//!
//! `cargo xtask check-openapi-quality --bless` writes the lower numbers after
//! a fix. It never writes a higher one.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

const CEILINGS: &str = "xtask/openapi-ceilings.json";

const METHODS: [&str; 7] = ["get", "put", "post", "delete", "patch", "head", "options"];

/// What one document leaves unsaid.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Gaps {
    untyped: usize,
    undescribed: usize,
}

pub fn run(workspace_root: &Path, bless: bool) -> bool {
    match check(workspace_root, bless) {
        Ok(line) => {
            println!("check-openapi-quality: {line}");
            true
        }
        Err(findings) => {
            for f in findings {
                eprintln!("check-openapi-quality: {f}");
            }
            false
        }
    }
}

fn check(root: &Path, bless: bool) -> Result<String, Vec<String>> {
    let one = |e: String| vec![e];
    let file = root.join(CEILINGS);
    let ceilings: BTreeMap<String, Gaps> = std::fs::read_to_string(&file)
        .map_err(|e| one(format!("{CEILINGS}: {e}")))
        .and_then(|t| serde_json::from_str(&t).map_err(|e| one(format!("{CEILINGS}: {e}"))))?;
    let found = documents(root).map_err(one)?;
    if found.is_empty() {
        return Err(one("no services/*/openapi.json found".into()));
    }
    let (worse, better) = compare(&ceilings, &found);
    if !worse.is_empty() {
        return Err(worse);
    }
    if !better.is_empty() {
        if !bless {
            return Err(better);
        }
        let text = serde_json::to_string_pretty(&found).map_err(|e| one(e.to_string()))?;
        std::fs::write(&file, text + "\n").map_err(|e| one(format!("{CEILINGS}: {e}")))?;
    }
    let sum = |f: fn(&Gaps) -> usize| found.values().map(f).sum::<usize>();
    Ok(format!(
        "{} documents, {} untyped answers and {} undescribed operations, none above its ceiling",
        found.len(),
        sum(|g| g.untyped),
        sum(|g| g.undescribed),
    ))
}

/// Every committed service document's gaps, by service.
fn documents(root: &Path) -> Result<BTreeMap<String, Gaps>, String> {
    let mut out = BTreeMap::new();
    let services = std::fs::read_dir(root.join("services")).map_err(|e| e.to_string())?;
    for entry in services.flatten() {
        let path = entry.path().join("openapi.json");
        if !path.is_file() {
            continue;
        }
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let doc: Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        out.insert(entry.file_name().to_string_lossy().into_owned(), gaps(&doc));
    }
    Ok(out)
}

fn gaps(doc: &Value) -> Gaps {
    let mut out = Gaps::default();
    let operations = doc["paths"]
        .as_object()
        .into_iter()
        .flat_map(serde_json::Map::values)
        .flat_map(|item| METHODS.iter().filter_map(move |m| item.get(*m)));
    for op in operations {
        let said = |key: &str| op[key].as_str().is_some_and(|s| !s.trim().is_empty());
        if !said("summary") && !said("description") {
            out.undescribed += 1;
        }
        let answers = op["responses"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(status, _)| status.starts_with('2'))
            .filter_map(|(_, answer)| answer["content"].as_object())
            .flatten()
            .filter(|(kind, _)| kind.contains("json"));
        out.untyped += answers.filter(|(_, body)| untyped(&body["schema"])).count();
    }
    out
}

/// A schema that says nothing about the value: empty, or an object or a list
/// of them without a field.
fn untyped(schema: &Value) -> bool {
    const SAYS: [&str; 9] = [
        "$ref",
        "properties",
        "additionalProperties",
        "patternProperties",
        "allOf",
        "oneOf",
        "anyOf",
        "enum",
        "const",
    ];
    if SAYS.iter().any(|k| schema.get(k).is_some()) {
        return false;
    }
    match schema["type"].as_str() {
        Some("array") => untyped(&schema["items"]),
        Some("object") => true,
        Some(_) => false,
        // A list of types — `["string", "null"]` — states what it may be.
        None => !schema["type"].is_array(),
    }
}

/// What is above its ceiling, and what is below it.
fn compare(
    ceilings: &BTreeMap<String, Gaps>,
    found: &BTreeMap<String, Gaps>,
) -> (Vec<String>, Vec<String>) {
    let (mut worse, mut better) = (Vec::new(), Vec::new());
    for (service, now) in found {
        let max = ceilings.get(service).copied().unwrap_or_default();
        for (what, now, max, fix) in [
            (
                "2xx answers without a type",
                now.untyped,
                max.untyped,
                "name a `ToSchema` type as the response `body`",
            ),
            (
                "operations without summary or description",
                now.undescribed,
                max.undescribed,
                "write the handler's doc comment",
            ),
        ] {
            if now > max {
                worse.push(format!("{service}: {now} {what}, {max} allowed — {fix}"));
            } else if now < max {
                better.push(format!(
                    "{service}: {now} {what}, {CEILINGS} still allows {max} — run \
                     `cargo xtask check-openapi-quality --bless`"
                ));
            }
        }
    }
    for service in ceilings.keys().filter(|s| !found.contains_key(*s)) {
        better.push(format!(
            "{service}: {CEILINGS} names it and it has no openapi.json — run \
             `cargo xtask check-openapi-quality --bless`"
        ));
    }
    (worse, better)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn answer(schema: &Value) -> Value {
        json!({ "paths": { "/a": { "parameters": [], "get": {
            "summary": "Reads a.",
            "responses": {
                "200": { "content": { "application/json": { "schema": schema } } },
                "404": { "content": { "application/json": { "schema": {} } } }
            }
        } } } })
    }

    #[test]
    fn an_answer_is_untyped_only_where_the_schema_names_nothing() {
        for none in [
            json!({}),
            json!({ "description": "some object" }),
            json!({ "type": "object" }),
            json!({ "type": "array", "items": {} }),
        ] {
            assert_eq!(gaps(&answer(&none)).untyped, 1, "{none}");
        }
        for typed in [
            json!({ "$ref": "#/components/schemas/A" }),
            json!({ "type": "array", "items": { "$ref": "#/components/schemas/A" } }),
            json!({ "type": "object", "properties": { "n": {} } }),
            json!({ "type": "object", "additionalProperties": { "type": "string" } }),
            json!({ "type": ["string", "null"] }),
            json!({ "type": "string" }),
        ] {
            assert_eq!(gaps(&answer(&typed)).untyped, 0, "{typed}");
        }
    }

    #[test]
    fn an_operation_needs_a_summary_or_a_description() {
        let doc = json!({ "paths": { "/a": {
            "get": { "responses": { "204": {} } },
            "post": { "summary": " ", "responses": {} },
            "put": { "description": "Sets a.", "responses": {} }
        } } });
        assert_eq!(
            gaps(&doc),
            Gaps {
                untyped: 0,
                undescribed: 2
            }
        );
    }

    /// More than the ceiling fails, fewer asks for the lower number, and a
    /// service nobody listed starts at none.
    #[test]
    fn the_ceiling_only_falls() {
        let g = |untyped| Gaps {
            untyped,
            undescribed: 0,
        };
        let one = |name: &str, n| BTreeMap::from([(name.to_owned(), g(n))]);
        assert_eq!(compare(&one("a", 3), &one("a", 3)), (vec![], vec![]));
        assert_eq!(compare(&one("a", 3), &one("a", 4)).0.len(), 1);
        assert_eq!(compare(&one("a", 3), &one("a", 2)).1.len(), 1);
        assert_eq!(compare(&BTreeMap::new(), &one("new", 1)).0.len(), 1);
        assert_eq!(compare(&one("gone", 1), &BTreeMap::new()).1.len(), 1);
    }

    /// `--bless` lowers a ceiling and leaves the file alone when one would rise.
    #[test]
    fn blessing_never_raises_a_ceiling() {
        let root = std::env::temp_dir().join(format!("openapi-quality-{}", std::process::id()));
        std::fs::create_dir_all(root.join("services/a")).unwrap();
        std::fs::create_dir_all(root.join("xtask")).unwrap();
        let doc = |schema| answer(&schema).to_string();
        let ceiling = |n: usize| {
            std::fs::write(
                root.join(CEILINGS),
                format!(r#"{{"a":{{"untyped":{n},"undescribed":0}}}}"#),
            )
            .unwrap();
        };
        let written = || std::fs::read_to_string(root.join(CEILINGS)).unwrap();

        std::fs::write(root.join("services/a/openapi.json"), doc(json!({}))).unwrap();
        ceiling(0);
        assert!(check(&root, true).is_err());
        assert!(written().contains(r#""untyped":0"#));

        ceiling(5);
        assert!(check(&root, false).is_err());
        assert!(check(&root, true).is_ok());
        assert!(written().contains(r#""untyped": 1"#));
        assert!(check(&root, false).is_ok());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
