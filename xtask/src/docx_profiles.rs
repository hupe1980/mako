//! Independent Word-table oracle; binding profile data is read only after extraction.

mod verdicts;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use verdicts::{compare_verdicts, locate_verdicts};

use roxmltree::Node;
use serde_json::{Value, json};

const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
// The two binding UTILMD Strom Word readings expand to 82 and 91 MiB.
const MAX_XML: u64 = 128 * 1024 * 1024;

fn is(node: Node<'_, '_>, name: &str) -> bool {
    node.has_tag_name((W, name))
}

fn text(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    for child in node.descendants() {
        if is(child, "t") {
            out.push_str(child.text().unwrap_or_default());
        } else if is(child, "br") || is(child, "tab") || is(child, "p") {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn children<'a, 'b>(node: Node<'a, 'b>, name: &'a str) -> impl Iterator<Item = Node<'a, 'b>> {
    node.children().filter(move |n| is(*n, name))
}

#[must_use = "handle Word extraction or scratch-output errors"]
fn xml(path: &Path, manifest: &Path, pdf: &str) -> Result<(String, Value), String> {
    use sha2::{Digest as _, Sha256};
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .take(MAX_XML + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_XML {
        return Err("Word archive exceeds 128 MiB".into());
    }
    let digest = hex::encode(Sha256::digest(&bytes));
    crate::sync_regulatories::verify_word_edition(manifest, pdf, &digest)?;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let entry = zip
        .by_name("word/document.xml")
        .map_err(|e| e.to_string())?;
    let mut xml = String::new();
    entry
        .take(MAX_XML + 1)
        .read_to_string(&mut xml)
        .map_err(|e| e.to_string())?;
    if xml.len() as u64 > MAX_XML {
        return Err("Word document.xml exceeds 128 MiB".into());
    }
    Ok((
        xml,
        json!({"file":path.file_name().unwrap_or_default().to_string_lossy(), "sha256":digest}),
    ))
}

// Resolve the nearest existing ancestor before creating anything: symlinks and
// `..` must not turn a scratch destination into a write to the binding tree.
#[must_use = "handle Word extraction or scratch-output errors"]
fn scratch(root: &Path, output: &Path) -> Result<PathBuf, String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let absolute = if output.is_absolute() {
        output.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(output)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::CurDir => (),
            c => normalized.push(c),
        }
    }
    let mut ancestor = normalized.as_path();
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        suffix.push(
            ancestor
                .file_name()
                .ok_or("invalid scratch path")?
                .to_owned(),
        );
        ancestor = ancestor.parent().ok_or("invalid scratch path")?;
    }
    let mut resolved = ancestor.canonicalize().map_err(|e| e.to_string())?;
    for part in suffix.iter().rev() {
        resolved.push(part);
    }
    if resolved.starts_with(root) {
        return Err("--from-docx output must be outside the workspace".into());
    }
    // A fresh directory also prevents pre-existing per-file symlinks from
    // redirecting a write after the destination itself has been checked.
    if resolved.exists() {
        return Err("--from-docx output must be a new scratch directory".into());
    }
    Ok(resolved)
}

#[must_use = "handle Word extraction or scratch-output errors"]
pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let mut options = BTreeMap::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--from-docx" {
            continue;
        }
        if !["--profile", "--mig-docx", "--ahb-docx", "--output"].contains(&arg) {
            return Err(format!("unsupported Word import argument {arg}"));
        }
        let value = args
            .next()
            .filter(|v| !v.starts_with('-'))
            .ok_or_else(|| format!("{arg} needs a value"))?;
        if options.insert(arg, value).is_some() {
            return Err(format!("duplicate {arg}"));
        }
    }
    let required = |key| {
        options
            .get(key)
            .copied()
            .ok_or_else(|| format!("--from-docx requires {key}"))
    };
    let dir = required("--profile")?;
    let mig_path = Path::new(required("--mig-docx")?);
    let ahb_path = Path::new(required("--ahb-docx")?);
    let output = Path::new(required("--output")?);
    let (ty, _) = crate::import_profiles::profile_directory(dir)?;
    let out = scratch(root, output)?;
    let profiles = root.join("crates/edi-energy/profiles");
    let sources: Value = read_json(&profiles.join("sources.json"))?;
    let source = sources["profiles"]
        .get(dir)
        .ok_or_else(|| format!("unknown binding profile {dir}"))?;
    let manifest = root.join("regulatories/bdew-mako/manifest.json");
    let (mut mig, mig_stamp) = {
        let (input, stamp) = xml(
            mig_path,
            &manifest,
            source["mig"].as_str().ok_or("missing binding MIG name")?,
        )?;
        let document = roxmltree::Document::parse(&input).map_err(|e| e.to_string())?;
        (mig_read(&document)?, stamp)
    };
    let mut operand_fields = Vec::new();
    let mut status_fields = Vec::new();
    let (mut ahb, ahb_stamp) = {
        let (input, stamp) = xml(
            ahb_path,
            &manifest,
            source["ahb"].as_str().ok_or("missing binding AHB name")?,
        )?;
        let document = roxmltree::Document::parse(&input).map_err(|e| e.to_string())?;
        (
            ahb_read_with_origins(
                &document,
                source["pid_exempt"].as_bool().unwrap_or(false),
                &mut operand_fields,
                &mut status_fields,
            )?,
            stamp,
        )
    };
    for doc in [&mut mig, &mut ahb] {
        doc["schema_version"] = json!(2);
        doc["message_type"] = json!(ty.to_ascii_uppercase());
        for key in ["release", "ahb_version"] {
            doc[key] = source[key].clone();
        }
    }
    for key in [
        "track",
        "valid_from",
        "valid_until",
        "publikationsdatum",
        "pid_exempt",
    ] {
        if let Some(value) = source.get(key) {
            mig[key] = value.clone();
        }
    }
    mig["source"] = mig_stamp;
    ahb["source"] = ahb_stamp;
    crate::import_profiles::set_pid_source(&mut mig, &ahb).map_err(|e| format!("Word: {e}"))?;
    let mut differences = Vec::new();
    let mut binding_profiles = BTreeMap::new();
    let word_mig: edi_energy::profile::MigProfile =
        serde::Deserialize::deserialize(&mig).map_err(|e: serde_json::Error| e.to_string())?;
    // A blank segment status with marked elements inherits the Word MIG status.
    // INVOIC AHB 1.0a ch. 3.1.1 pp. 18–19, 24 and MIG 2.8e Segmentlayout p. 67.
    let statuses: BTreeMap<_, _> = word_mig
        .segments()
        .into_iter()
        .map(|s| {
            (
                s.nr.as_str(),
                if matches!(s.status.as_str(), "M" | "R") {
                    "Muss"
                } else {
                    "Kann"
                },
            )
        })
        .collect();
    for case in ahb["anwendungsfaelle"].as_array_mut().unwrap() {
        let used: Vec<_> = case["elements"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["nr"].as_str().map(str::to_owned))
            .collect();
        let rows = case["rows"].as_array_mut().unwrap();
        for nr in used {
            if rows.iter().any(|r| r["nr"] == nr) {
                continue;
            }
            let status = statuses
                .get(nr.as_str())
                .ok_or_else(|| format!("Word AHB element refers to missing MIG segment {nr}"))?;
            rows.push(json!({"nr":nr,"status":[status]}));
        }
    }
    let word = edi_energy::profile::Profile::new(
        word_mig,
        serde::Deserialize::deserialize(&ahb).map_err(|e: serde_json::Error| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    validate_operand_paths(&ahb, &operand_fields)?;
    let read_binding = |name: &str| {
        std::fs::read_to_string(profiles.join(dir).join(format!("{name}.json")))
            .map_err(|e| e.to_string())
    };
    let binding_mig = read_binding("mig")?;
    let binding_ahb = read_binding("ahb")?;
    let published = edi_energy::profile::Profile::from_json(&binding_mig, &binding_ahb)
        .map_err(|e| e.to_string())?;
    let mut verdicts = compare_verdicts(&published, &word);
    let source_review = if verdicts.differences.is_empty() {
        json!({"status":"no_divergences"})
    } else {
        match binding_page_text(root, &published.ahb.source) {
            Ok(text) => {
                locate_verdicts(&mut verdicts.differences, &text);
                json!({"status":"unverified", "page_numbers":"one_based_pdf_viewer_indices","locator":"active_pid_header_and_segment_number"})
            }
            Err(error) => {
                locate_verdicts(&mut verdicts.differences, "");
                json!({"status":"unverified", "lookup_error":error})
            }
        }
    };
    for (name, doc, raw) in [("mig", &mig, &binding_mig), ("ahb", &ahb, &binding_ahb)] {
        use sha2::{Digest as _, Sha256};
        binding_profiles.insert(name, hex::encode(Sha256::digest(raw.as_bytes())));
        let mut binding: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let mut oracle = doc.clone();
        binding.as_object_mut().unwrap().remove("source");
        oracle.as_object_mut().unwrap().remove("source");
        diff(&format!("/{name}"), &binding, &oracle, &mut differences);
    }
    let count = differences.len();
    std::fs::create_dir_all(out.parent().ok_or("missing scratch parent")?)
        .map_err(|e| e.to_string())?;
    std::fs::create_dir(&out).map_err(|e| format!("cannot reserve scratch directory: {e}"))?;
    write_json(&out.join("mig.json"), &mig)?;
    write_json(&out.join("ahb.json"), &ahb)?;
    write_json(
        &out.join("word-origins.json"),
        &json!({
            "source": ahb["source"], "part": "word/document.xml", "element_operand_fields": operand_fields, "status_fields": status_fields
        }),
    )?;
    let parties = edi_energy::profile::SkeletonParties::default();
    write_json(
        &out.join("diff.json"),
        &json!({"profile":dir, "binding_profile_sha256":binding_profiles, "differences":differences,
        "binding_ahb":published.ahb.source.file, "binding_ahb_sha256":published.ahb.source.sha256,
        "source_review": source_review,
        "validation_context": {"sender": parties.sender, "receiver": parties.receiver, "partner_facts": [], "decimal_mark": "."},
        "difference_count": count,
        "adjudicated": false,
        "binding_case_count": published.anwendungsfaelle().len(),
        "generated_cases": verdicts.cases.len(),
        "case_verdicts": verdicts.cases,
        "verdict_differences": verdicts.differences,
        "incomplete_cases": verdicts.incomplete,
        "limitations":["Raw structural differences include text and ordering; no semantic equivalence or PDF-page adjudication is inferred.",
        "Word digests identify the mirrored readings of the selected binding edition.",
        "Word page numbers are not PDF page references. GEFEG tables use nested cells or explicit tab stops. Unrecognized row forms may be omitted and require review.",
        "AHB chapters require a matching numbered contents entry and heading. The first nonempty condition definition is retained.",
        "MIG code descriptions use tab-separated Word paragraphs and an indentation heuristic distinguishes components."]}),
    )?;
    eprintln!(
        "{dir}: Word reading written to {}; {count} unadjudicated structural differences",
        out.display()
    );
    if count > 0 || !verdicts.differences.is_empty() || !verdicts.incomplete.is_empty() {
        return Err("Word/PDF differences require review; see scratch diff.json".into());
    }
    Ok(())
}

#[must_use = "preserve a failed page lookup in the report"]
fn binding_page_text(
    root: &Path,
    source: &edi_energy::profile::model::Source,
) -> Result<String, String> {
    use sha2::{Digest as _, Sha256};
    let bytes = std::fs::read(crate::import_profiles::mirror_path(root, &source.file)?)
        .map_err(|e| format!("{}: {e}", source.file))?;
    let digest = hex::encode(Sha256::digest(&bytes));
    if source.sha256.as_deref() != Some(&digest) {
        return Err(format!("{}: binding AHB digest mismatch", source.file));
    }
    crate::bdew::pdf_text(&bytes, &["-layout"])
}

#[must_use = "handle Word extraction or scratch-output errors"]
fn read_json(path: &Path) -> Result<Value, String> {
    serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}

#[must_use = "handle Word extraction or scratch-output errors"]
fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    std::fs::write(
        path,
        serde_json::to_string_pretty(value).map_err(|e| e.to_string())? + "\n",
    )
    .map_err(|e| e.to_string())
}

fn diff(path: &str, binding: &Value, word: &Value, out: &mut Vec<Value>) {
    if binding == word {
        return;
    }
    match (binding, word) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: BTreeSet<_> = a.keys().chain(b.keys()).collect();
            for k in keys {
                let key = k.replace('~', "~0").replace('/', "~1");
                diff_field(&format!("{path}/{key}"), a.get(k), b.get(k), out);
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for i in 0..a.len().max(b.len()) {
                diff_field(&format!("{path}/{i}"), a.get(i), b.get(i), out);
            }
        }
        _ => out.push(json!({"path":path,"pdf":binding,"word":word})),
    }
}

// Absence must remain distinct from JSON null, or an omitted field disappears
// from the evidence even though the two profile shapes differ.
fn diff_field(path: &str, binding: Option<&Value>, word: Option<&Value>, out: &mut Vec<Value>) {
    match (binding, word) {
        (Some(a), Some(b)) => diff(path, a, b, out),
        (None, None) => (),
        _ => out.push(json!({"path":path,"pdf":binding,"word":word,
            "pdf_present":binding.is_some(),"word_present":word.is_some()})),
    }
}

// INVOIC MIG 2.8e and AHB 1.0a/b print UNH DE0057 without a code description.
fn is_unlabelled_association_code(id: &str, value: &str) -> bool {
    static VERSION: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^[0-9]+\.[0-9]+[a-z]?$").unwrap());
    id == "0057" && VERSION.is_match(value)
}

#[must_use = "handle Word extraction or scratch-output errors"]
fn mig_read(doc: &roxmltree::Document<'_>) -> Result<Value, String> {
    let row_pattern = regex::Regex::new(
        r"^(\d{4}) (?:(\d{5}) ([A-Z]{3})|(SG\d+)) [MCRDON] ([MCRDON]) \d+ (\d+) (\d+) (.+)$",
    )
    .unwrap();
    let structure = doc
        .descendants()
        .filter(|n| is(*n, "tbl"))
        .find(|t| {
            children(*t, "tr").next().is_some_and(|r| {
                let s = text(r);
                s.contains("Status") && s.contains("Ebene") && s.contains("Inhalt")
            })
        })
        .ok_or("unsupported Word MIG: no Nachrichtenstruktur table")?;
    let mut flat = Vec::new();
    for row in children(structure, "tr").skip(1) {
        let s = text(row);
        if s.is_empty() || (s.contains("Status") && s.contains("Ebene") && s.contains("Inhalt")) {
            continue;
        }
        let c = row_pattern
            .captures(&s)
            .ok_or_else(|| format!("unsupported MIG structure row: {s}"))?;
        let mut node = json!({"zaehler":&c[1],"status":&c[5],"max":c[6].parse::<u32>().map_err(|e|e.to_string())?,"name":&c[8]});
        if let Some(group) = c.get(4) {
            node["group"] = json!(group.as_str());
            node["children"] = json!([]);
        } else {
            node["nr"] = json!(&c[2]);
            node["tag"] = json!(&c[3]);
            node["elements"] = json!([]);
        }
        flat.push((c[7].parse::<usize>().map_err(|e| e.to_string())?, node));
    }
    if flat.is_empty() {
        return Err("Word MIG structure is empty".into());
    }
    let mut envelope = BTreeMap::new();
    let mut layouts: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut current = None;
    let mut examples = BTreeMap::<String, String>::new();
    let mut composite: Option<usize> = None;
    for table in doc.descendants().filter(|n| is(*n, "tbl")) {
        for row in children(table, "tr") {
            let cell_nodes: Vec<_> = children(row, "tc").collect();
            let cells: Vec<_> = cell_nodes.iter().copied().map(text).collect();
            if cells.len() == 4 && cells[0].split_whitespace().count() == 2 {
                let parts: Vec<_> = cells[0].split_whitespace().collect();
                if parts[1].len() == 5
                    && parts[1].bytes().all(|b| b.is_ascii_digit())
                    && cells[1].len() == 3
                {
                    if matches!(cells[1].as_str(), "UNB" | "UNZ" | "UNG" | "UNE") {
                        let fields: Vec<_> = cells[2].split_whitespace().collect();
                        let [_, _, status, repeats, _] = fields.as_slice() else {
                            return Err(format!("invalid Word envelope layout for {}", cells[1]));
                        };
                        let max = repeats.parse::<u32>().map_err(|e| e.to_string())?;
                        let header = json!({
                            "zaehler":parts[0], "nr":parts[1], "tag":cells[1],
                            "status":status, "max":max, "name":cells[3]
                        });
                        if envelope
                            .insert(parts[1].to_owned(), header.clone())
                            .is_some_and(|old| old != header)
                        {
                            return Err(format!(
                                "conflicting Word envelope headers at {}",
                                parts[1]
                            ));
                        }
                    }
                    current = Some(parts[1].to_owned());
                    composite = None;
                    layouts.entry(parts[1].into()).or_default();
                }
            }
            if cells.len() == 1
                && let Some(nr) = current.as_ref()
            {
                let segments: Vec<_> = children(cell_nodes[0], "p")
                    .map(text)
                    .take_while(|line| {
                        line.as_bytes().get(3) == Some(&b'+') && line.ends_with('\'')
                    })
                    .collect();
                if !segments.is_empty() {
                    examples
                        .entry(nr.clone())
                        .or_insert_with(|| segments.join("\n"));
                } else if cells[0].as_bytes().get(3) == Some(&b'+') && cells[0].ends_with('\'') {
                    // A long segment can wrap across several Word paragraphs.
                    examples
                        .entry(nr.clone())
                        .or_insert_with(|| cells[0].clone());
                }
            }
            if cells.len() != 7 {
                continue;
            }
            // Word repeats the layout header at a page break. A row with six blank
            // cells continues the preceding data element's code list.
            if cells[..6].iter().all(String::is_empty) && !cells[6].is_empty() {
                let (codes, _) = codes_and_note(cell_nodes[6]);
                if !codes.is_empty() {
                    let last = current
                        .as_ref()
                        .and_then(|nr| layouts.get_mut(nr))
                        .and_then(|elements| elements.last_mut())
                        .ok_or("Word code continuation has no preceding element")?;
                    let target = if last.get("components").is_some() {
                        last["components"]
                            .as_array_mut()
                            .and_then(|items| items.last_mut())
                            .ok_or("Word code continuation has no preceding component")?
                    } else {
                        last
                    };
                    target
                        .as_object_mut()
                        .unwrap()
                        .entry("codes")
                        .or_insert_with(|| json!([]))
                        .as_array_mut()
                        .unwrap()
                        .extend(codes);
                }
                continue;
            }
            let id = &cells[0];
            if !(id.len() == 4
                && (id.bytes().all(|b| b.is_ascii_digit())
                    || matches!(id.as_bytes()[0], b'C' | b'S')
                        && id[1..].bytes().all(|b| b.is_ascii_digit())))
            {
                continue;
            }
            let Some(nr) = current.as_ref() else {
                continue;
            };
            let elements = layouts.get_mut(nr).unwrap();
            let mut element = json!({"id":id,"name":cells[1],"status":cells[4]});
            let format = if cells[5].is_empty() {
                &cells[3]
            } else {
                &cells[5]
            };
            if !format.is_empty() {
                element["format"] = json!(format);
            }
            let (codes, note) = codes_and_note(cell_nodes[6]);
            if !codes.is_empty() {
                element["codes"] = json!(codes);
            }
            if !note.is_empty() {
                if codes.is_empty() && is_unlabelled_association_code(id, &note) {
                    element["codes"] = json!([{"code":note,"name":""}]);
                } else {
                    element["note"] = json!(note);
                }
            }
            if id.bytes().all(|b| b.is_ascii_digit())
                && attr_number(cell_nodes[0], "ind", "left").is_some_and(|n| n < 100)
            {
                composite = None;
            }
            if id.starts_with(['C', 'S']) {
                element["components"] = json!([]);
                elements.push(element);
                composite = Some(elements.len() - 1);
            } else if let Some(index) = composite {
                elements[index]["components"]
                    .as_array_mut()
                    .unwrap()
                    .push(element);
            } else {
                elements.push(element);
            }
        }
    }
    for (_, node) in &flat {
        if let Some(header) = node["nr"].as_str().and_then(|nr| envelope.get(nr))
            && node["tag"] != header["tag"]
        {
            return Err(format!(
                "conflicting structure and envelope tags at {}",
                node["nr"]
            ));
        }
    }
    flat.retain(|(_, node)| {
        node["nr"]
            .as_str()
            .is_none_or(|nr| !envelope.contains_key(nr))
    });
    for node in flat
        .iter_mut()
        .map(|(_, node)| node)
        .chain(envelope.values_mut())
    {
        if let Some(nr) = node["nr"].as_str() {
            let elements = layouts
                .remove(nr)
                .ok_or_else(|| format!("missing Word layout for segment {nr}"))?;
            if elements.is_empty() {
                return Err(format!("empty Word layout for segment {nr}"));
            }
            if let Some(example) = examples.remove(nr) {
                node["example"] = json!(example);
            }
            node["elements"] = json!(elements);
        }
    }
    // Group scope follows the printed level; a trigger shares its group's level.
    fn nest(flat: &[(usize, Value)], index: &mut usize, parent: Option<usize>) -> Vec<Value> {
        let mut out = Vec::new();
        while *index < flat.len() {
            let (level, mut node) = flat[*index].clone();
            let group = node.get("group").is_some();
            if parent.is_some_and(|p| level < p || (group && level <= p)) {
                break;
            }
            *index += 1;
            if group {
                node["children"] = json!(nest(flat, index, Some(level)));
            }
            out.push(node);
        }
        out
    }
    Ok(
        json!({"structure":nest(&flat,&mut 0,None),"envelope":envelope.into_values().collect::<Vec<_>>()}),
    )
}

fn codes_and_note(cell: Node<'_, '_>) -> (Vec<Value>, String) {
    let mut codes: Vec<Value> = Vec::new();
    let mut notes = Vec::new();
    for paragraph in children(cell, "p") {
        let mut fields = vec![String::new()];
        for run in children(paragraph, "r") {
            for node in run.children() {
                if is(node, "tab") {
                    fields.push(String::new());
                } else if is(node, "t") {
                    fields
                        .last_mut()
                        .unwrap()
                        .push_str(node.text().unwrap_or_default());
                }
            }
        }
        let in_code_column = fields.len() > 1 && fields[0].trim().is_empty();
        let fields: Vec<_> = fields
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if in_code_column
            && (1..=2).contains(&fields.len())
            && !fields[0].contains(char::is_whitespace)
            && let Some(previous) = codes.last_mut()
            && let Some(prefix) = previous["code"].as_str().filter(|v| v.ends_with('-'))
        {
            previous["code"] = json!(format!("{prefix}{}", fields[0]));
            if let Some(name) = fields.get(1) {
                previous["name"] = json!(format!("{} {name}", previous["name"].as_str().unwrap()));
            }
            continue;
        }
        if fields.len() == 2 && !fields[0].contains(char::is_whitespace) {
            codes.push(json!({"code":fields[0],"name":fields[1]}));
        } else {
            let value = text(paragraph);
            if !value.is_empty() {
                if let Some(last) = codes.last_mut() {
                    last["name"] = json!(format!("{} {value}", last["name"].as_str().unwrap()));
                } else {
                    notes.push(value);
                }
            }
        }
    }
    (codes, notes.join(" "))
}

#[derive(Debug)]
struct Cell {
    text_nodes: Vec<WordText>,
    x: u32,
    width: u32,
    text: String,
}

fn attr_number(node: Node<'_, '_>, element: &str, attr: &str) -> Option<u32> {
    node.descendants()
        .find(|n| is(*n, element))
        .and_then(|n| n.attribute((W, attr)))
        .and_then(|s| s.parse().ok())
}

fn column_cell<'a>(row: &'a [Cell], column: &Cell) -> Option<&'a Cell> {
    let center = column.x + column.width / 2;
    row.iter().find(|c| c.x <= center && center < c.x + c.width)
}

fn column_text<'a>(row: &'a [Cell], column: &Cell) -> &'a str {
    column_cell(row, column).map_or("", |c| c.text.as_str())
}

#[derive(Debug, serde::Serialize)]
struct WordText {
    xml: [usize; 2],
    // Start bytes of the physical table, row, cell and paragraph.
    ancestors: [Option<usize>; 4],
    text: String,
}

impl WordText {
    fn new(node: Node<'_, '_>) -> Self {
        Self {
            xml: [node.range().start, node.range().end],
            ancestors: ["tbl", "tr", "tc", "p"].map(|tag| {
                node.ancestors()
                    .find(|n| is(*n, tag))
                    .map(|n| n.range().start)
            }),
            text: node.text().unwrap_or_default().into(),
        }
    }
}

fn text_nodes(cell: Node<'_, '_>) -> Vec<WordText> {
    cell.descendants()
        .filter(|n| is(*n, "t"))
        .map(WordText::new)
        .collect()
}

/// Check the final scratch addresses before reserving the output directory.
#[must_use = "refuse missing or ambiguous Word evidence"]
fn validate_operand_paths(ahb: &Value, fields: &[Value]) -> Result<(), String> {
    let mut remaining = BTreeSet::new();
    for (case, column) in ahb["anwendungsfaelle"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        for (index, element) in column["elements"].as_array().unwrap().iter().enumerate() {
            for operand in 0..element["operands"].as_array().unwrap().len() {
                remaining.insert(format!(
                    "/anwendungsfaelle/{case}/elements/{index}/operands/{operand}"
                ));
            }
        }
    }
    for field in fields {
        let invalid = || {
            format!(
                "invalid Word operand attribution at XML byte {}",
                field["row_xml"]
            )
        };
        let paths = field["operand_paths"].as_array().ok_or_else(invalid)?;
        let first = field["first_operand"].as_u64().ok_or_else(invalid)?;
        let owner = format!(
            "/anwendungsfaelle/{}/elements/{}",
            field["case_index"], field["element_index"]
        );
        let element = ahb.pointer(&owner).ok_or_else(invalid)?;
        if paths.is_empty()
            || field["operand_count"] != paths.len()
            || field["operand_spans"].as_array().map(Vec::len) != Some(paths.len())
            || field["nr"] != element["nr"]
            || field["de"] != element["de"]
            || field["occurrence"] != element["occurrence"].as_u64().unwrap_or_default()
        {
            return Err(invalid());
        }
        for (offset, path) in paths.iter().enumerate() {
            let path = path.as_str().ok_or_else(invalid)?;
            if path != format!("{owner}/operands/{}", first + offset as u64)
                || !remaining.remove(path)
            {
                return Err(invalid());
            }
        }
    }
    if let Some(path) = remaining.first() {
        return Err(format!("missing Word source for {path}"));
    }
    Ok(())
}

/// Locate each alternative in the decoded source text, allowing layout whitespace between runs.
#[must_use = "refuse an operand without complete printed evidence"]
fn operand_spans(field: &Cell, row: usize) -> Result<Vec<Vec<[usize; 3]>>, String> {
    if field
        .text_nodes
        .windows(2)
        .any(|pair| pair[0].xml[1] > pair[1].xml[0])
    {
        return Err(format!(
            "overlapping or reordered Word text nodes at XML byte {row}"
        ));
    }
    let mut source = field
        .text_nodes
        .iter()
        .enumerate()
        .flat_map(|(node, part)| {
            part.text
                .chars()
                .enumerate()
                .filter(|(_, c)| !c.is_whitespace())
                .map(move |(offset, c)| (node, offset, c))
        });
    let mismatch = || format!("Word operand differs from its text nodes at XML byte {row}");
    let mut alternatives = Vec::new();
    for operand in field.text.lines() {
        let mut spans: Vec<[usize; 3]> = Vec::new();
        for printed in operand.chars().filter(|c| !c.is_whitespace()) {
            let (node, offset, c) = source.next().ok_or_else(mismatch)?;
            if printed != c {
                return Err(mismatch());
            }
            if let Some(last) = spans.last_mut().filter(|last| last[0] == node) {
                last[2] = offset + 1;
            } else {
                spans.push([node, offset, offset + 1]);
            }
        }
        alternatives.push(spans);
    }
    if source.next().is_some() {
        return Err(mismatch());
    }
    Ok(alternatives)
}

fn starts_alternative(value: &str) -> bool {
    matches!(
        value.split_whitespace().next(),
        Some("Muss" | "Soll" | "Kann" | "M" | "S" | "K" | "X" | "O" | "U")
    )
}

// A case cell contains status words and predicates. A status word cannot be a predicate operand.
#[must_use = "preserve an ambiguous Word reading for review"]
fn separate_alternatives(
    value: &str,
    pid: Option<u64>,
    structure: &str,
) -> Result<Option<String>, String> {
    let mut alternatives = Vec::<String>::new();
    for token in value.split_whitespace() {
        if starts_alternative(token) || alternatives.is_empty() {
            alternatives.push(token.to_owned());
        } else if let Some(alternative) = alternatives.last_mut() {
            alternative.push(' ');
            alternative.push_str(token);
        }
    }
    for alternative in &alternatives {
        if starts_alternative(alternative)
            && let Some((_, predicate)) = alternative.split_once(' ')
            // UTILMD Strom 2.1, p. 326, PID 55692 SG6: both editions print this
            // extra closing bracket. Keep the complete printed alternative for comparison.
            && !(pid == Some(55692) && structure == "SG6" && alternative == "Soll [8] ∧ [301] ∧ [2080]]")
            // INVOIC AHB 1.0a/b, SG2 LOC DE3225: Word prints ASCII V between operands.
            // Check the grammar and retain that glyph in the reported Word reading.
            && edi_energy::profile::conditions::Expr::parse(&predicate.replace(" V ", " ∨ ")).is_err()
        {
            return Err(format!(
                "invalid Word status predicate {alternative:?} in {value:?}"
            ));
        }
    }
    Ok((alternatives.len() > 1).then(|| alternatives.join("\n")))
}

fn cells(row: Node<'_, '_>, offset: u32) -> Vec<Cell> {
    let mut x = offset;
    children(row, "tc")
        .map(|c| {
            let width = attr_number(c, "tcW", "w").unwrap_or(0);
            let cell = Cell {
                x,
                width,
                text_nodes: text_nodes(c),
                text: text(c),
            };
            x += width;
            cell
        })
        .collect()
}

fn content_rows(cell: Node<'_, '_>, offset: u32) -> Vec<Vec<Cell>> {
    let tables: Vec<_> = children(cell, "tbl").collect();
    if tables.is_empty() {
        return vec![vec![Cell {
            x: offset,
            width: attr_number(cell, "tcW", "w").unwrap_or(0),
            text_nodes: text_nodes(cell),
            text: text(cell),
        }]];
    }
    tables
        .into_iter()
        .flat_map(|t| children(t, "tr").map(move |r| cells(r, offset)))
        .collect()
}

// Older GEFEG tables place several logical columns in a single Word cell.
struct TabField {
    x: u32,
    centered: bool,
    value: String,
    text_nodes: Vec<WordText>,
}

fn tab_fields(paragraph: Node<'_, '_>, offset: u32) -> Result<Vec<TabField>, String> {
    let properties = children(paragraph, "pPr").next();
    let mut stops = properties
        .into_iter()
        .flat_map(|p| children(p, "tabs"))
        .flat_map(|tabs| children(tabs, "tab"))
        .filter(|t| t.attribute((W, "val")) != Some("clear"));
    let mut position = offset
        .checked_add(
            properties
                .and_then(|p| attr_number(p, "ind", "left"))
                .unwrap_or(0),
        )
        .ok_or("Word indent outside page")?;
    let mut centered = false;
    let mut value = String::new();
    let mut nodes = Vec::new();
    let mut fields = Vec::new();
    for run in children(paragraph, "r") {
        for node in run.children() {
            if is(node, "t") {
                nodes.push(WordText::new(node));
                value.push_str(node.text().unwrap_or_default());
            }
            if is(node, "tab") {
                if !value.trim().is_empty() {
                    fields.push(TabField {
                        x: position,
                        centered,
                        value: value.trim().to_owned(),
                        text_nodes: std::mem::take(&mut nodes),
                    });
                }
                value.clear();
                nodes.clear();
                let stop = stops
                    .next()
                    .ok_or("unsupported Word paragraph: missing explicit tab stop")?;
                position = offset
                    .checked_add(
                        stop.attribute((W, "pos"))
                            .and_then(|v| v.parse::<u32>().ok())
                            .ok_or("invalid Word tab position")?,
                    )
                    .ok_or("Word tab outside page")?;
                centered = stop.attribute((W, "val")) == Some("center");
            }
        }
    }
    if !value.trim().is_empty() {
        fields.push(TabField {
            x: position,
            centered,
            value: value.trim().to_owned(),
            text_nodes: std::mem::take(&mut nodes),
        });
    }
    Ok(fields)
}

fn tab_header(cell: Node<'_, '_>, offset: u32) -> Result<Vec<Vec<Cell>>, String> {
    let mut paragraphs = children(cell, "p");
    let first = paragraphs.next().ok_or("missing Word header paragraph")?;
    let fields = tab_fields(first, offset)?;
    if fields.len() < 3
        || fields[0].value != "Beschreibung"
        || fields.last().unwrap().value != "Bedingung"
    {
        return Err("unsupported Word tabular header".into());
    }
    let mut right = fields.last().unwrap().x;
    let mut header = vec![Cell {
        x: right,
        width: 1,
        text_nodes: Vec::new(),
        text: "Bedingung".into(),
    }];
    for TabField {
        x,
        centered,
        value: title,
        ..
    } in fields[1..fields.len() - 1].iter().rev()
    {
        let half = right
            .checked_sub(*x)
            .filter(|v| *v > 0)
            .ok_or("overlapping Word header columns")?;
        let left = if *centered {
            x.checked_sub(half).ok_or("invalid centered Word header")?
        } else {
            *x
        };
        header.push(Cell {
            x: left,
            width: right - left,
            text_nodes: Vec::new(),
            text: title.clone(),
        });
        right = left;
    }
    header.push(Cell {
        x: offset,
        width: right
            .checked_sub(offset)
            .ok_or("invalid Word description width")?,
        text_nodes: Vec::new(),
        text: "Beschreibung".into(),
    });
    header.reverse();
    let mut rows = vec![header];
    for p in paragraphs {
        let fields = tab_fields(p, offset)?;
        if fields.is_empty() {
            continue;
        }
        if matches!(
            fields[0].value.as_str(),
            "Kommunikation von" | "Prüfidentifikator"
        ) {
            rows.push(
                rows[0]
                    .iter()
                    .map(|c| Cell {
                        x: c.x,
                        width: c.width,
                        text_nodes: Vec::new(),
                        text: String::new(),
                    })
                    .collect(),
            );
        }
        let row = rows.last_mut().unwrap();
        for TabField { x, value, .. } in fields {
            let col = row
                .iter_mut()
                .rev()
                .find(|c| x.saturating_add(32) >= c.x)
                .ok_or("Word header fragment outside columns")?;
            if col.text.ends_with('-') && value.starts_with(char::is_lowercase) {
                col.text.pop();
            } else if !col.text.is_empty() {
                col.text.push(' ');
            }
            col.text.push_str(&value);
        }
    }
    Ok(rows)
}

fn continuation_fits(header: &[Cell], [left, body, conditions]: [u32; 3]) -> bool {
    let Some((heading, fields)) = header.split_last() else {
        return false;
    };
    let Some(boundary) = left.checked_add(body) else {
        return false;
    };
    let Some(end) = boundary.checked_add(conditions) else {
        return false;
    };
    heading.text == "Bedingung"
        && (boundary..end).contains(&heading.x)
        && fields
            .iter()
            .skip(1)
            .all(|c| (left..boundary).contains(&(c.x + c.width / 2)))
}

fn append_tab_body(
    cell: Node<'_, '_>,
    offset: u32,
    columns: &[&Cell],
    body: &mut Vec<Vec<Cell>>,
) -> Result<(), String> {
    for p in children(cell, "p") {
        let fields = tab_fields(p, offset)?;
        if fields.is_empty() {
            continue;
        }
        // A code starts a new operand. Subsequent paragraphs can wrap the
        // description and the condition independently in their own columns.
        let description_fields = fields
            .iter()
            .take_while(|field| field.x.saturating_add(32) < columns[0].x)
            .count();
        // A wrapped code can continue beside a description that repeats the full code
        // (IFTSTA AHB 2.0h, SG15 STS DE1131). Require that independent printed witness.
        let continued_code = description_fields == 2
            && fields.len() == 2
            && body.last().and_then(|row| row.first()).is_some_and(|code| {
                code.width == 1
                    && fields[0].x.abs_diff(code.x) <= 32
                    && fields[1].value.strip_prefix(&code.text) == Some(fields[0].value.as_str())
            });
        if body.is_empty() || (description_fields >= 2 && !continued_code) {
            body.push(Vec::new());
        }
        let row = body.last_mut().unwrap();
        let row_has_code = row.iter().filter(|c| c.width == 1).count() == 2;
        let code_x = row.first().map_or(0, |c| c.x);
        for TabField {
            x,
            value,
            text_nodes,
            ..
        } in fields
        {
            let column = columns.iter().rev().find(|c| {
                x.saturating_add(32) >= c.x && x < c.x.saturating_add(c.width).saturating_add(32)
            });
            let (x, width) = match column {
                Some(c) => (c.x, c.width),
                None if x < columns[0].x => (x, 1),
                None => return Err(format!("Word field at {x} falls outside the case columns")),
            };
            // The outer cell can shift by a few twips across a page break.
            if let Some(field) = row
                .iter_mut()
                .find(|f| f.x == x || (width == 1 && f.width == 1 && f.x.abs_diff(x) <= 32))
            {
                if width != 1 && starts_alternative(&value) {
                    field.text.push('\n');
                } else if !((description_fields == 1 || continued_code)
                    && row_has_code
                    && field.x == code_x)
                {
                    field.text.push(' ');
                }
                field.text.push_str(&value);
                field.text_nodes.extend(text_nodes);
            } else {
                row.push(Cell {
                    x,
                    width,
                    text_nodes,
                    text: value,
                });
            }
        }
    }
    Ok(())
}

fn read_definitions(
    condition_text: &str,
    reference: &regex::Regex,
    conditions: &mut BTreeMap<String, String>,
    continuation: bool,
    last_definition: &mut Option<String>,
) {
    // An inline reference belongs to its enclosing definition. A second
    // sentence in the same cell can still introduce a new definition.
    let refs: Vec<_> = reference
        .captures_iter(condition_text)
        .filter(|capture| {
            let before = condition_text[..capture.get(0).unwrap().start()]
                .split_whitespace()
                .next_back();
            !matches!(
                before,
                Some("Bedingung" | "Bedingungen" | "∧" | "∨" | "⊻" | "und" | "oder")
            )
        })
        .collect();
    // REMADV AHB 1.0a pp. 15–16 continues [517] before the next definition.
    let prefix_end = refs
        .first()
        .map_or(condition_text.len(), |c| c.get(0).unwrap().start());
    let prefix = condition_text[..prefix_end].trim();
    if continuation
        && !prefix.is_empty()
        && let Some(previous) = last_definition
            .as_ref()
            .and_then(|id| conditions.get_mut(id))
    {
        previous.push(' ');
        previous.push_str(prefix);
    }
    *last_definition = None;
    for (i, c) in refs.iter().enumerate() {
        let end = refs
            .get(i + 1)
            .map_or(condition_text.len(), |c| c.get(0).unwrap().start());
        let value = condition_text[c.get(0).unwrap().end()..end].trim();
        if !value.is_empty() {
            if let std::collections::btree_map::Entry::Vacant(entry) = conditions.entry(c[1].into())
            {
                entry.insert(value.into());
                *last_definition = Some(c[1].to_owned());
            } else {
                *last_definition = None;
            }
        }
    }
}

fn read_package_rows(
    rows: &[Node<'_, '_>],
    packages: &mut BTreeMap<String, String>,
    conditions: &mut BTreeMap<String, String>,
    reference: &regex::Regex,
) -> Result<(), String> {
    for row in rows {
        let mut cells = children(*row, "tc").map(text);
        let label = cells.next().unwrap_or_default();
        let id = label
            .strip_prefix('[')
            .and_then(|v| v.strip_suffix(']'))
            .filter(|v| {
                v.strip_suffix('P')
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
            })
            .ok_or_else(|| {
                format!(
                    "invalid Word package identifier {label:?} at XML byte {}",
                    row.range().start
                )
            })?;
        let printed = cells
            .next()
            .ok_or_else(|| format!("Word package {id} lacks its prerequisite cell"))?;
        // UTILTS AHB 1.1 p. 5 prefixes the prerequisite with its operand X.
        let expression = if printed == "--" {
            ""
        } else {
            let expression = printed.strip_prefix("X ").unwrap_or(&printed);
            edi_energy::profile::conditions::Expr::parse(expression)
                .map_err(|e| format!("invalid Word prerequisite for {id}: {e}"))?;
            expression
        };
        // The prerequisite cites conditions. Only the third column defines them
        // (MSCONS AHB 3.2 ch. 3 p. 8).
        if let Some(definitions) = cells.next() {
            read_definitions(&definitions, reference, conditions, false, &mut None);
        }
        if let Some(previous) = packages.insert(id.to_owned(), expression.to_owned())
            && previous != expression
        {
            return Err(format!("conflicting Word prerequisites for {id}"));
        }
    }
    Ok(())
}

fn case_header(cell: Node<'_, '_>, offset: u32) -> Result<Vec<Vec<Cell>>, String> {
    if children(cell, "tbl").next().is_some() {
        Ok(content_rows(cell, offset))
    } else {
        tab_header(cell, offset)
    }
}

/// XML origins differ across pages. Column positions and case identities must agree.
fn header_layout(rows: &[Vec<Cell>]) -> Vec<Vec<(u32, u32, &str)>> {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|c| (c.x, c.width, c.text.as_str()))
                .collect()
        })
        .collect()
}

fn has_paragraph_style(paragraph: Node<'_, '_>, prefix: &str) -> bool {
    children(paragraph, "pPr")
        .flat_map(|p| children(p, "pStyle"))
        .any(|s| {
            s.attribute((W, "val"))
                .is_some_and(|style| style.starts_with(prefix))
        })
}

#[must_use = "handle Word extraction or scratch-output errors"]
#[cfg(test)]
fn ahb_read(doc: &roxmltree::Document<'_>, pid_exempt: bool) -> Result<Value, String> {
    ahb_read_with_origins(doc, pid_exempt, &mut Vec::new(), &mut Vec::new())
}

#[must_use = "handle Word extraction or scratch-output errors"]
fn ahb_read_with_origins(
    doc: &roxmltree::Document<'_>,
    pid_exempt: bool,
    operand_fields: &mut Vec<Value>,
    status_fields: &mut Vec<Value>,
) -> Result<Value, String> {
    let mut cases = Vec::new();
    let mut packages = BTreeMap::new();
    let mut conditions = BTreeMap::<String, String>::new();
    let reference = regex::Regex::new(r"\[([0-9]+|UB[0-9]+)\]").unwrap();
    // Word stores the displayed section number in the linked table of contents.
    let mut contents = BTreeMap::new();
    for paragraph in doc.descendants().filter(|n| is(*n, "p")) {
        if !has_paragraph_style(paragraph, "Verzeichnis") {
            continue;
        }
        for link in children(paragraph, "hyperlink") {
            let Some(anchor) = link.attribute((W, "anchor")) else {
                continue;
            };
            let label = text(link);
            if let Some((entry, page)) = label.rsplit_once(' ')
                && page.parse::<u32>().is_ok()
                && let Some((number, _)) = entry.split_once(' ')
                && number.split('.').all(|part| part.parse::<u32>().is_ok())
            {
                contents.insert(anchor, entry.to_owned());
            }
        }
    }
    let mut chapter = None;
    for table in doc
        .descendants()
        .filter(|n| is(*n, "tbl") || (is(*n, "p") && n.parent().is_some_and(|p| is(p, "body"))))
    {
        if is(table, "p") {
            if has_paragraph_style(table, "berschrift") {
                let title = text(table);
                chapter = table
                    .descendants()
                    .filter(|n| is(*n, "bookmarkStart"))
                    .filter_map(|n| contents.get(n.attribute((W, "name"))?))
                    .find(|entry| entry.split_once(' ').is_some_and(|(_, name)| name == title));
            }
            continue;
        }
        let mut rows: Vec<_> = children(table, "tr").collect();
        let Some(first) = rows.first() else {
            continue;
        };
        let header_cells: Vec<_> = children(*first, "tc").collect();
        if header_cells.len() >= 2
            && text(header_cells[0]) == "Paket"
            && text(header_cells[1]) == "Paketvoraussetzung(en)"
        {
            if header_cells
                .get(2)
                .is_none_or(|c| text(*c) != "Bedingungen")
            {
                return Err(format!(
                    "Word package table at XML byte {} lacks its condition heading",
                    table.range().start
                ));
            }
            read_package_rows(&rows[1..], &mut packages, &mut conditions, &reference)?;
            continue;
        }
        if header_cells
            .first()
            .is_none_or(|cell| text(*cell) != "EDIFACT Struktur")
        {
            continue;
        }
        let invalid_header = |reason: &str| {
            format!(
                "Word case table at XML byte {}: {reason}",
                table.range().start
            )
        };
        if header_cells.len() != 2 {
            return Err(invalid_header("expected two outer header cells"));
        }
        let offset = attr_number(header_cells[0], "tcW", "w")
            .filter(|width| *width > 0)
            .ok_or_else(|| invalid_header("missing or zero structure-column width"))?;
        let headers =
            case_header(header_cells[1], offset).map_err(|error| invalid_header(&error))?;
        let header = headers
            .first()
            .ok_or_else(|| invalid_header("empty case header"))?;
        let positioned = children(header_cells[1], "tbl").next().is_none();
        if positioned {
            // A logical case table may continue in adjacent physical tables, one
            // per segment. A heading or another set of case columns ends it.
            for next in table.next_siblings().skip(1).filter(Node::is_element) {
                if is(next, "p") && text(next).is_empty() {
                    continue;
                }
                if !is(next, "tbl") {
                    break;
                }
                let mut continuation = children(next, "tr").peekable();
                let Some(first) = continuation.peek() else {
                    break;
                };
                let first_cells: Vec<_> = children(*first, "tc").collect();
                if first_cells.len() != 3
                    || attr_number(first_cells[0], "tcW", "w")
                        .is_none_or(|x| x.abs_diff(offset) > 100)
                    || text(first_cells[0]) == "EDIFACT Struktur"
                {
                    break;
                }
                // Equal structure widths alone cannot identify the case grid.
                // Each case centre must remain in the body and the condition
                // heading must still point into the separate definition cell.
                let widths =
                    std::array::from_fn(|i| attr_number(first_cells[i], "tcW", "w").unwrap_or(0));
                if !continuation_fits(header, widths) {
                    return Err(format!(
                        "Word continuation table at XML byte {}: incompatible case columns",
                        next.range().start
                    ));
                }
                rows.extend(continuation);
            }
        }
        let description = header
            .iter()
            .find(|c| c.text == "Beschreibung")
            .ok_or_else(|| invalid_header("no Beschreibung"))?;
        // Some editions leave the title above the separate condition cell blank.
        let condition_heading = header.iter().find(|c| c.text == "Bedingung");
        let condition_x = condition_heading
            .map(|c| c.x)
            .or_else(|| {
                rows.iter().skip(1).find_map(|r| {
                    let cells: Vec<_> = children(*r, "tc").collect();
                    if cells.len() != 3 {
                        return None;
                    }
                    let boundary = attr_number(cells[0], "tcW", "w")?
                        .checked_add(attr_number(cells[1], "tcW", "w")?)?;
                    header
                        .iter()
                        .any(|h| {
                            h.text.is_empty() && h.x.abs_diff(boundary) <= 100 && h.width > 100
                        })
                        .then_some(boundary)
                })
            })
            .ok_or_else(|| invalid_header("no condition column"))?;
        let columns: Vec<_> = header
            .iter()
            .filter(|c| c.x > description.x && c.x < condition_x && !c.text.is_empty())
            .collect();
        if columns.is_empty() {
            return Err(invalid_header("no case columns"));
        }
        let start = cases.len();
        for column in &columns {
            let mut case = json!({"name":column.text,"rows":[],"elements":[]});
            if let Some(chapter) = chapter {
                case["chapter"] = json!(chapter);
            }
            for row in headers.iter().skip(1) {
                let label = row
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let value = column_text(row, column);
                if label.contains("Prüfidentifikator") {
                    if value.is_empty() && pid_exempt {
                        continue;
                    }
                    case["pid"] = json!(
                        value
                            .replace(' ', "")
                            .parse::<edi_energy::Pruefidentifikator>()
                            .map_err(|_| format!("invalid Word PID {value:?}"))?
                            .as_u32()
                    );
                } else if label.contains("Kommunikation von") && !value.is_empty() {
                    case["communication"] = json!(value);
                }
            }
            if !pid_exempt && case.get("pid").is_none() {
                return Err(format!("missing Word PID for case {}", column.text));
            }
            cases.push(case);
        }
        let mut nr = String::new();
        let mut occurrences = BTreeMap::<String, u8>::new();
        let mut pending_group = None;
        let header_signature = text(header_cells[1]);
        let mut last_definition: Option<String> = None;
        let mut after_header = false;
        let mut rows = rows.iter().copied().skip(1);
        while let Some(row) = rows.next() {
            let tc: Vec<_> = children(row, "tc").collect();
            let Some(first) = tc.first() else { continue };
            let left = text(*first);
            if left == "EDIFACT Struktur" {
                let error = || {
                    format!(
                        "changed case header inside Word table at XML byte {}",
                        row.range().start
                    )
                };
                if tc.len() != 2 || attr_number(tc[0], "tcW", "w") != Some(offset) {
                    return Err(error());
                }
                let repeated = case_header(tc[1], offset).map_err(|_| error())?;
                if header_layout(&repeated) != header_layout(&headers) {
                    return Err(error());
                }
                after_header = true;
                continue;
            }
            let invalid_row =
                |reason: &str| format!("Word case row at XML byte {}: {reason}", row.range().start);
            if tc.len() < 2 {
                if !left.is_empty() {
                    return Err(invalid_row("missing case cells"));
                }
                continue;
            }
            let raw_tokens: Vec<_> = left.split_whitespace().collect();
            let tokens: Vec<_> = raw_tokens
                .iter()
                .copied()
                .filter(|s| !s.starts_with("SG"))
                .collect();
            let mut x = 0_u32;
            let mut condition_text = String::new();
            for (i, c) in tc.iter().enumerate() {
                let width = attr_number(*c, "tcW", "w").unwrap_or(0);
                let end = x
                    .checked_add(width)
                    .ok_or_else(|| invalid_row("column widths overflow"))?;
                // The right-hand definition cell may start left of its inset heading (ORDCHG AHB 1.1).
                let covers_heading = i == 2
                    && tc.len() == 3
                    && condition_heading.is_some_and(|h| {
                        let center = h.x + h.width / 2;
                        (x..end).contains(&center)
                    });
                if i > 1 && (x >= condition_x.saturating_sub(100) || covers_heading) {
                    condition_text.push_str(&text(*c));
                    condition_text.push(' ');
                }
                x = end;
            }
            read_definitions(
                &condition_text,
                &reference,
                &mut conditions,
                after_header && left.is_empty(),
                &mut last_definition,
            );
            after_header = false;
            let body_offset = attr_number(tc[0], "tcW", "w").unwrap_or(0);
            let mut body = if positioned {
                let mut body = Vec::new();
                append_tab_body(tc[1], body_offset, &columns, &mut body).map_err(|error| {
                    format!(
                        "Word case table at XML byte {}, row at {}: {error}",
                        table.range().start,
                        row.range().start
                    )
                })?;
                body
            } else {
                content_rows(tc[1], body_offset)
            };
            // A page header may divide a single data-element row. A continuation
            // has an empty structure cell and the same case grid (COMDIS AHB 1.0h pp. 7–8).
            let group_row = tokens.is_empty()
                && raw_tokens.last().is_some_and(|s| {
                    s.strip_prefix("SG")
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                });
            let element_row = tokens.len() == 2
                && tokens[1].len() == 4
                && tokens[1].bytes().all(|b| b.is_ascii_digit());
            if positioned && (group_row || element_row) {
                for next in rows.clone() {
                    let cells: Vec<_> = children(next, "tc").collect();
                    if cells.len() == 2
                        && text(cells[0]) == "EDIFACT Struktur"
                        && text(cells[1]) == header_signature
                    {
                        continue;
                    }
                    if cells.len() != 3 || !text(cells[0]).is_empty() {
                        break;
                    }
                    let offset = attr_number(cells[0], "tcW", "w")
                        .ok_or("missing Word continuation grid width")?;
                    append_tab_body(cells[1], offset, &columns, &mut body).map_err(|error| {
                        format!(
                            "Word continuation row at XML byte {}: {error}",
                            next.range().start
                        )
                    })?;
                }
            }
            for field in body.iter_mut().flatten() {
                if let Some(index) = columns
                    .iter()
                    .position(|c| (field.x..field.x + field.width).contains(&(c.x + c.width / 2)))
                    && let Some(alternatives) = separate_alternatives(
                        &field.text,
                        cases[start + index]["pid"].as_u64(),
                        &left,
                    )
                    .map_err(|why| {
                        format!(
                            "Word case row at XML byte {} ({left}): {why}",
                            row.range().start
                        )
                    })?
                {
                    field.text = alternatives;
                }
            }
            if group_row {
                if pending_group.is_some() {
                    return Err(invalid_row("group without a numbered trigger"));
                }
                pending_group = Some((
                    raw_tokens.last().unwrap().to_string(),
                    body,
                    row.range().start,
                ));
                continue;
            }
            let numbered = tokens.len() == 2
                && tokens[1].len() == 5
                && tokens[1].bytes().all(|b| b.is_ascii_digit());
            if !numbered && !element_row {
                if !left.is_empty()
                    && body.iter().any(|r| {
                        columns.iter().any(|col| {
                            let value = column_text(r, col);
                            starts_alternative(value) || value.starts_with('[')
                        })
                    })
                {
                    return Err(invalid_row(&format!(
                        "unsupported populated structure {left}"
                    )));
                }
                continue;
            }
            let id = tokens[1];
            if numbered {
                nr = id.into();
                occurrences.clear();
                let group = pending_group.take();
                for (i, case) in cases[start..].iter_mut().enumerate() {
                    let rows = case["rows"].as_array_mut().unwrap();
                    let mut append = |body: &[Vec<Cell>],
                                      offset: usize,
                                      mut entry: Value|
                     -> Result<(), String> {
                        let mut statuses = Vec::new();
                        for field in body
                            .iter()
                            .filter_map(|r| column_cell(r, columns[i]))
                            .filter(|f| !f.text.is_empty())
                        {
                            let spans = operand_spans(field, offset)?;
                            let paths: Vec<_> = (statuses.len()..statuses.len() + spans.len())
                                .map(|index| {
                                    format!(
                                        "/anwendungsfaelle/{}/rows/{}/status/{index}",
                                        start + i,
                                        rows.len()
                                    )
                                })
                                .collect();
                            status_fields.push(json!({"row_xml":offset,"column_x":columns[i].x,
                                "status_paths":paths,"text_nodes":field.text_nodes,"status_spans":spans}));
                            statuses.extend(field.text.lines().map(str::to_owned));
                        }
                        if !statuses.is_empty() {
                            entry["status"] = json!(statuses);
                            rows.push(entry);
                        }
                        Ok(())
                    };
                    if let Some((name, fields, offset)) = &group {
                        append(fields, *offset, json!({"group":name,"before":nr}))?;
                    }
                    append(&body, row.range().start, json!({"nr":nr}))?;
                }
            } else {
                if nr.is_empty() || pending_group.is_some() {
                    return Err(invalid_row("element precedes a numbered segment"));
                }
                // Occurrence belongs to the printed layout, including rows blank in this case.
                let next = occurrences.entry(id.to_owned()).or_default();
                let occurrence = *next;
                *next = next
                    .checked_add(1)
                    .ok_or_else(|| format!("too many occurrences of Word element {nr}/{id}"))?;
                for (i, case) in cases[start..].iter_mut().enumerate() {
                    let mut operands = Vec::new();
                    for r in &body {
                        let Some(field) = column_cell(r, columns[i]) else {
                            continue;
                        };
                        let operand = &field.text;
                        if operand.is_empty() {
                            continue;
                        }
                        let desc: Vec<_> = r
                            .iter()
                            .filter(|c| {
                                c.x + c.width <= columns[0].x + columns[0].width / 2
                                    && !c.text.is_empty()
                            })
                            .collect();
                        if !(1..=2).contains(&desc.len()) {
                            return Err(format!(
                                "unsupported Word code/description cells at {nr}/{id}: {desc:?}; first column {column:?}",
                                column = columns[0]
                            ));
                        }
                        let case_index = start + i;
                        let element_index = case["elements"].as_array().unwrap().len();
                        let paths: Vec<_> = (operands.len()..operands.len()+operand.lines().count())
                            .map(|index| format!("/anwendungsfaelle/{case_index}/elements/{element_index}/operands/{index}"))
                            .collect();
                        let mut origin = json!({
                            "case_index":case_index, "element_index":element_index,
                            "row_xml":row.range().start, "column_x":columns[i].x,
                            "nr":nr, "de":id, "occurrence":occurrence, "operand_paths":paths,
                            "first_operand":operands.len(), "operand_count":operand.lines().count(),
                            "text_nodes":field.text_nodes, "operand_spans":operand_spans(field,row.range().start)?
                        });
                        // INVOIC AHB 1.0a/b prints the UNH association code without a description.
                        let has_code = desc.len() == 2
                            || (tokens[0] == "UNH"
                                && is_unlabelled_association_code(id, &desc[0].text));
                        if has_code {
                            let spans = operand_spans(desc[0], row.range().start)?;
                            origin["code_spans"] =
                                json!(spans.into_iter().flatten().collect::<Vec<_>>());
                            origin["code_nodes"] = json!(desc[0].text_nodes);
                        }
                        operand_fields.push(origin);
                        for value in operand.lines() {
                            let mut item = json!({"operand":value});
                            if has_code {
                                item["code"] = json!(desc[0].text);
                            }
                            operands.push(item);
                        }
                    }
                    if !operands.is_empty() {
                        let mut element = json!({"nr":nr,"de":id,"operands":operands});
                        if occurrence > 0 {
                            element["occurrence"] = json!(occurrence);
                        }
                        case["elements"].as_array_mut().unwrap().push(element);
                    }
                }
            }
        }
        if let Some((group, _, offset)) = pending_group {
            return Err(format!(
                "Word group {group} at XML byte {offset} lacks a numbered trigger"
            ));
        }
    }
    if cases.is_empty()
        || cases
            .iter()
            .any(|c| c["rows"].as_array().unwrap().is_empty())
    {
        return Err("unsupported Word AHB: no populated case tables".into());
    }
    Ok(json!({"conditions":conditions,"packages":packages,"anwendungsfaelle":cases}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_operands_keep_their_own_characters_inside_shared_text_nodes() {
        let xml = format!(
            r#"<w:tc xmlns:w="{W}"><w:p><w:r><w:t> X [9</w:t><w:t>1]  X [91]</w:t></w:r></w:p></w:tc>"#
        );
        let document = roxmltree::Document::parse(&xml).unwrap();
        let mut field = Cell {
            x: 0,
            width: 1,
            text: "X [91]\nX [91]".into(),
            text_nodes: text_nodes(document.root_element()),
        };
        assert_eq!(
            operand_spans(&field, 17).unwrap(),
            [vec![[0, 1, 5], [1, 0, 2]], vec![[1, 4, 10]]]
        );
        for changed in ["X [91]", "X [92]\nX [91]", "X [91]\nX [91]\nX"] {
            field.text = changed.into();
            assert!(
                operand_spans(&field, 17)
                    .unwrap_err()
                    .contains("XML byte 17")
            );
        }
        field.text = "X [91]\nX [91]".into();
        field.text_nodes.swap(0, 1);
        assert!(operand_spans(&field, 17).unwrap_err().contains("reordered"));
    }

    #[test]
    fn continuation_preserves_the_case_and_condition_columns() {
        let field = |x, width, text: &str| Cell {
            x,
            width,
            text: text.into(),
            text_nodes: vec![],
        };
        let header = [
            field(100, 100, "Beschreibung"),
            field(200, 100, "A"),
            field(300, 100, "B"),
            field(400, 1, "Bedingung"),
        ];
        assert!(continuation_fits(&header, [100, 300, 100]));
        // The outer width is unchanged, but B or the heading crosses the divider.
        assert!(!continuation_fits(&header, [100, 245, 155]));
        assert!(!continuation_fits(&header, [100, 345, 55]));
        assert!(!continuation_fits(&header, [100, u32::MAX, 100]));
    }

    #[test]
    fn positioned_operands_stay_in_their_case_across_paragraphs() {
        let xml = format!(
            r#"<w:tc xmlns:w="{W}"><w:p><w:pPr><w:tabs><w:tab w:pos="700" w:val="left"/></w:tabs></w:pPr><w:r><w:tab/><w:t>Muss [1]</w:t></w:r></w:p><w:p><w:pPr><w:ind w:left="700"/></w:pPr><w:r><w:t>und [2]</w:t></w:r></w:p><w:p><w:pPr><w:ind w:left="700"/></w:pPr><w:r><w:t>Soll [3]</w:t></w:r></w:p></w:tc>"#
        );
        let document = roxmltree::Document::parse(&xml).unwrap();
        let columns = [
            Cell {
                x: 300,
                width: 400,
                text_nodes: Vec::new(),
                text: String::new(),
            },
            Cell {
                x: 700,
                width: 400,
                text_nodes: Vec::new(),
                text: String::new(),
            },
        ];
        let mut rows = Vec::new();
        append_tab_body(
            document.root_element(),
            0,
            &[&columns[0], &columns[1]],
            &mut rows,
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len(), 1);
        assert_eq!(rows[0][0].x, 700);
        let source: Vec<_> = rows[0][0]
            .text_nodes
            .iter()
            .map(|node| &xml[node.xml[0]..node.xml[1]])
            .collect();
        assert_eq!(
            source,
            [
                "<w:t>Muss [1]</w:t>",
                "<w:t>und [2]</w:t>",
                "<w:t>Soll [3]</w:t>"
            ]
        );
        assert_eq!(rows[0][0].text, "Muss [1] und [2]\nSoll [3]");
        let paragraph = children(document.root_element(), "p").next().unwrap();
        assert!(tab_fields(paragraph, u32::MAX).is_err());
        let xml = format!(r#"<w:p xmlns:w="{W}"><w:r><w:tab/><w:t>Muss</w:t></w:r></w:p>"#);
        let document = roxmltree::Document::parse(&xml).unwrap();
        assert!(tab_fields(document.root_element(), 0).is_err());
    }

    #[test]
    fn invalid_options_refuse_before_reading_inputs_or_creating_output() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let output = outside.path().join("evidence");
        let complete: Vec<String> = [
            "--from-docx",
            "--profile",
            "aperak/fv20261001",
            "--mig-docx",
            "missing-mig.docx",
            "--ahb-docx",
            "missing-ahb.docx",
            "--output",
            output.to_str().unwrap(),
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        for flag in ["--profile", "--mig-docx", "--ahb-docx", "--output"] {
            let mut args = complete.clone();
            let index = args.iter().position(|arg| arg == flag).unwrap();
            args.drain(index..index + 2);
            assert_eq!(
                run(root.path(), &args),
                Err(format!("--from-docx requires {flag}"))
            );
            let mut args = complete.clone();
            args.extend([flag.into(), "duplicate".into()]);
            assert_eq!(run(root.path(), &args), Err(format!("duplicate {flag}")));
            let args = vec!["--from-docx".into(), flag.into()];
            assert_eq!(
                run(root.path(), &args),
                Err(format!("{flag} needs a value"))
            );
        }
        let mut args = complete;
        args.push("--check".into());
        assert_eq!(
            run(root.path(), &args),
            Err("unsupported Word import argument --check".into())
        );
        assert!(!output.exists());
    }

    fn cell(width: u32, value: &str) -> String {
        format!(
            r#"<w:tc><w:tcPr><w:tcW w:w="{width}"/></w:tcPr><w:p><w:r><w:t>{value}</w:t></w:r></w:p></w:tc>"#
        )
    }

    // REMADV AHB 1.0a section 3.1.2, p. 17, SG7 AJT 00017 DE4465.
    const REMADV_33003_AJT: &str = "X ([14] ⊻ [16]) ∧ ([11] ⊻ [12] ⊻ [47] ⊻ [48] ⊻ [75] ⊻ [76] ⊻ [77] ⊻ [78] ⊻ [79] ⊻ [80] ⊻ [91] ⊻ [92] ⊻ [105] ⊻ [106] ⊻ [107] ⊻ [108])";

    #[test]
    fn remadv_predicate_preserves_order_operators_and_groups_across_bracket_spacing() {
        use edi_energy::profile::conditions::Status;
        let expected = Status::parse(REMADV_33003_AJT).unwrap();
        for printed in ["[92 ]⊻", "[92]⊻", "[92] ⊻"] {
            let input = REMADV_33003_AJT.replace("[92] ⊻", printed);
            assert_eq!(Status::parse(&input), Some(expected.clone()));
        }
        for (original, changed) in [
            ("[91] ⊻ ", ""),
            ("[92]", "[91]"),
            ("[91] ⊻ [92]", "[92] ⊻ [91]"),
            ("[92] ⊻", "[92] ∧"),
            ("[92] ⊻ [105]", "[92] [105]"),
            (
                "([14] ⊻ [16]) ∧ ([11] ⊻ [12]",
                "([14] ⊻ [16] ∧ [11]) ⊻ ([12]",
            ),
        ] {
            let input = REMADV_33003_AJT.replace(original, changed);
            let actual = Status::parse(&input).expect("control is a valid, different predicate");
            assert_ne!(actual, expected);
        }
    }

    #[test]
    fn word_case_cells_keep_alternatives_and_join_wrapped_conditions() {
        let xml = format!(
            r#"<w:tc xmlns:w="{W}"><w:p><w:r><w:t>So</w:t></w:r><w:r><w:t>ll [1] ∧</w:t></w:r></w:p><w:p><w:r><w:t>[68]</w:t><w:br/><w:t>Muss [35]</w:t></w:r></w:p><w:p><w:r><w:t>∧ ([38] ⊻ [113])</w:t></w:r></w:p></w:tc>"#
        );
        let document = roxmltree::Document::parse(&xml).unwrap();
        assert_eq!(
            separate_alternatives(&text(document.root_element()), None, "")
                .unwrap()
                .unwrap(),
            "Soll [1] ∧ [68]\nMuss [35] ∧ ([38] ⊻ [113])"
        );
    }

    #[test]
    fn a_new_word_status_cannot_complete_the_previous_predicate() {
        for incomplete in ["M [2] ∧ S [3]", "M [517] ⊻", "S [2] M [517] ⊻", "X [92 "] {
            assert!(
                separate_alternatives(incomplete, None, "").is_err(),
                "{incomplete}"
            );
        }
        assert_eq!(
            separate_alternatives("X [2] ∧ [3]", None, "").unwrap(),
            None
        );
        assert_eq!(
            separate_alternatives("M [64] V [70] S [3]", None, "")
                .unwrap()
                .unwrap(),
            "M [64] V [70]\nS [3]"
        );
    }

    #[test]
    fn package_conditions_keep_cited_numbers_in_their_sentence() {
        let xml = format!(
            r#"<w:tr xmlns:w="{W}">{}{}{}</w:tr>"#,
            cell(20, "[1P]"),
            cell(60, "[11] ⊻ [15]"),
            cell(
                200,
                "[11] Wenn die Bedingungen [3] ∧ [4] erfüllt sind [15] Sonst"
            )
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let mut definitions = BTreeMap::new();
        let reference = regex::Regex::new(r"\[([0-9]+|UB[0-9]+)\]").unwrap();
        read_package_rows(
            &[doc.root_element()],
            &mut BTreeMap::new(),
            &mut definitions,
            &reference,
        )
        .unwrap();
        assert_eq!(
            definitions,
            BTreeMap::from([
                (
                    "11".into(),
                    "Wenn die Bedingungen [3] ∧ [4] erfüllt sind".into()
                ),
                ("15".into(), "Sonst".into())
            ])
        );
    }

    #[test]
    fn package_definitions_require_an_explicit_prerequisite_and_agree_across_tables() {
        let read = |label: &str, value: &str, packages: &mut BTreeMap<String, String>| {
            let xml = format!(
                r#"<w:tr xmlns:w="{W}">{}{}</w:tr>"#,
                cell(20, label),
                cell(60, value)
            );
            let doc = roxmltree::Document::parse(&xml).unwrap();
            read_package_rows(
                &[doc.root_element()],
                packages,
                &mut BTreeMap::new(),
                &regex::Regex::new(r"\[([0-9]+)\]").unwrap(),
            )
        };
        let mut packages = BTreeMap::new();
        read("[1P]", "--", &mut packages).unwrap();
        read("[1P]", "--", &mut packages).unwrap();
        assert_eq!(packages["1P"], "");
        read("[9P]", "X [50] ∧ [528]", &mut packages).unwrap();
        assert_eq!(packages["9P"], "[50] ∧ [528]");
        for (id, value) in [
            ("[1P]", "[7]"),
            ("1P", "--"),
            ("[2P]", ""),
            ("[2P]", "[50] ∧"),
        ] {
            assert!(read(id, value, &mut packages).is_err());
        }
    }

    fn nested(width: u32, rows: &str) -> String {
        format!(r#"<w:tc><w:tcPr><w:tcW w:w="{width}"/></w:tcPr><w:tbl>{rows}</w:tbl></w:tc>"#)
    }

    #[test]
    fn nested_columns_keep_asymmetric_codes_and_group_scope() {
        let header = format!(
            "<w:tr>{}{}{}{}</w:tr>",
            cell(114, "Beschreibung"),
            cell(100, "Case A"),
            cell(100, "Case B"),
            cell(86, "Bedingung")
        );
        let pids = format!(
            "<w:tr>{}{}{}{}</w:tr>",
            cell(114, "Prüfidentifikator"),
            cell(100, "21003"),
            cell(100, "21004"),
            cell(86, "")
        );
        let mut rows = format!(
            "<w:tr>{}{}</w:tr>",
            cell(100, "EDIFACT Struktur"),
            nested(400, &format!("{header}{pids}"))
        );
        for (left, description, a, b, condition) in [
            ("SG2", "", "Muss", "Muss", ""),
            ("SG2 RFF 00004", "", "Muss", "Muss", ""),
            (
                "SG2 RFF 1153",
                "ACE Reference",
                "X",
                "",
                "[7] A required reference",
            ),
            ("SG2 RFF 1153", "ACE Reference", "", "S", ""),
        ] {
            let description = if description.is_empty() {
                cell(100, "")
            } else {
                format!("{}{}", cell(30, "ACE"), cell(70, "Reference"))
            };
            let body = format!(
                "<w:tr>{}{}{}</w:tr>",
                description,
                cell(100, a),
                cell(100, b)
            );
            rows.push_str(&format!(
                "<w:tr>{}{}{}</w:tr>",
                cell(100, left),
                nested(300, &body),
                cell(100, condition)
            ));
        }
        let xml = format!(r#"<w:document xmlns:w="{W}"><w:tbl>{rows}</w:tbl></w:document>"#);
        let toc = r#"<w:p><w:pPr><w:pStyle w:val="Verzeichnis2"/></w:pPr><w:hyperlink w:anchor="_Toc1"><w:r><w:t>3.1</w:t><w:tab/><w:t>Requests</w:t><w:tab/><w:t>10</w:t></w:r></w:hyperlink></w:p>"#;
        let heading = r#"<w:p><w:pPr><w:pStyle w:val="berschrift2"/></w:pPr><w:bookmarkStart w:name="_Toc1"/><w:r><w:t>Requests</w:t></w:r></w:p>"#;
        let unlinked = heading.replace("_Toc1", "_Toc2");
        let body = format!(
            r#"<w:document xmlns:w="{W}"><w:body>{toc}{heading}<w:tbl>{rows}</w:tbl>{unlinked}<w:tbl>{rows}</w:tbl></w:body></w:document>"#
        );
        let document = roxmltree::Document::parse(&body).unwrap();
        let mut fields = Vec::new();
        let reading =
            ahb_read_with_origins(&document, false, &mut fields, &mut Vec::new()).unwrap();
        let offsets = |markup: &str| {
            body.match_indices(markup)
                .map(|(offset, _)| offset)
                .collect::<Vec<_>>()
        };
        let x = offsets("<w:t>X</w:t>");
        let optional = offsets("<w:t>S</w:t>");
        let codes = offsets("<w:t>ACE</w:t>");
        let mut expected = Vec::new();
        for (case, byte) in [x[0], optional[0], x[1], optional[1]]
            .into_iter()
            .enumerate()
        {
            expected.push((case, 0, 0, 1, byte, codes[case]));
        }
        let inventory = |fields: &[Value]| {
            fields
                .iter()
                .map(|field| {
                    assert_eq!(field["text_nodes"].as_array().unwrap().len(), 1);
                    let number = |v: &Value| v.as_u64().unwrap() as usize;
                    (
                        number(&field["case_index"]),
                        number(&field["element_index"]),
                        number(&field["first_operand"]),
                        number(&field["operand_count"]),
                        number(&field["text_nodes"][0]["xml"][0]),
                        number(&field["code_nodes"][0]["xml"][0]),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(inventory(&fields), expected);
        check_origins(&reading, &fields);
        validate_operand_paths(&reading, &fields).unwrap();
        assert!(
            validate_operand_paths(&reading, &fields[1..])
                .unwrap_err()
                .contains("missing Word source")
        );
        let mut duplicate = fields.clone();
        duplicate.push(fields[0].clone());
        assert!(
            validate_operand_paths(&reading, &duplicate)
                .unwrap_err()
                .contains("XML byte")
        );
        let mut shifted = fields.clone();
        shifted[0]["operand_paths"][0] = fields[1]["operand_paths"][0].clone();
        assert!(validate_operand_paths(&reading, &shifted).is_err());
        assert_eq!(fields[0]["code_spans"], json!([[0, 0, 3]]));
        let mut wrong = fields.clone();
        wrong[0]["text_nodes"] = fields[2]["text_nodes"].clone();
        assert_ne!(inventory(&wrong), expected);
        assert_ne!(inventory(&fields[1..]), expected);
        wrong = fields.clone();
        wrong.push(fields[0].clone());
        assert_ne!(inventory(&wrong), expected);
        assert_eq!(reading["anwendungsfaelle"][1]["chapter"], "3.1 Requests");
        assert!(reading["anwendungsfaelle"][2].get("chapter").is_none());
        for malformed in ["SG2 RFF 115", "SG2 RFF 11X3", "SG2 RFF 1153 extra", "SG3"] {
            let input = body.replace("SG2 RFF 1153", malformed);
            let doc = roxmltree::Document::parse(&input).unwrap();
            let reason = ahb_read(&doc, false).unwrap_err();
            assert!(reason.contains("XML byte"), "{reason}");
        }
        // A readable table must not hide a second case table whose columns are unreadable.
        for (cells, reason) in [
            (
                cell(100, "EDIFACT Struktur"),
                "expected two outer header cells",
            ),
            (
                format!("{}{}", cell(100, "EDIFACT Struktur"), nested(400, "")),
                "empty case header",
            ),
            (
                format!("{}{}", cell(0, "EDIFACT Struktur"), nested(400, &header)),
                "missing or zero structure-column width",
            ),
        ] {
            let broken = format!("<w:tbl><w:tr>{cells}</w:tr></w:tbl>");
            let document = xml.replace("</w:document>", &format!("{broken}</w:document>"));
            let position = document.find(&broken).unwrap();
            let document = roxmltree::Document::parse(&document).unwrap();
            assert_eq!(
                ahb_read(&document, false).unwrap_err(),
                format!("Word case table at XML byte {position}: {reason}")
            );
        }
        for (invalid, reason) in [
            (header.replace("Beschreibung", "unknown"), "no Beschreibung"),
            (
                header.replace("Bedingung", "unknown"),
                "no condition column",
            ),
            (
                header.replace("Case A", "").replace("Case B", ""),
                "no case columns",
            ),
        ] {
            let document = xml.replace(&header, &invalid);
            let position = document.find("<w:tbl>").unwrap();
            let document = roxmltree::Document::parse(&document).unwrap();
            assert_eq!(
                ahb_read(&document, false).unwrap_err(),
                format!("Word case table at XML byte {position}: {reason}")
            );
        }
        for (cells, reason) in [
            (cell(100, "SG2 RFF 00004"), "missing case cells"),
            (
                format!("{}{}", cell(100, "SG2"), cell(u32::MAX, "Muss")),
                "column widths overflow",
            ),
        ] {
            let row = format!("<w:tr>{cells}</w:tr>");
            let broken = xml.replace(
                "</w:tbl></w:document>",
                &format!("{row}</w:tbl></w:document>"),
            );
            let position = broken.find(&row).unwrap();
            let document = roxmltree::Document::parse(&broken).unwrap();
            assert_eq!(
                ahb_read(&document, false).unwrap_err(),
                format!("Word case row at XML byte {position}: {reason}")
            );
        }
        let shifted = header.replacen(r#"w:w="100""#, r#"w:w="125""#, 1);
        let repeated = format!(
            "<w:tr>{}{}</w:tr>",
            cell(100, "EDIFACT Struktur"),
            nested(400, &format!("{shifted}{pids}"))
        );
        let document = xml.replace(&rows, &format!("{rows}{repeated}"));
        let position = document.find(&repeated).unwrap();
        let document = roxmltree::Document::parse(&document).unwrap();
        assert_eq!(
            ahb_read(&document, false).unwrap_err(),
            format!("changed case header inside Word table at XML byte {position}")
        );
        let missing = xml.replace("Prüfidentifikator", "");
        let missing = roxmltree::Document::parse(&missing).unwrap();
        assert!(ahb_read(&missing, false).is_err());
        assert!(ahb_read(&missing, true).is_ok());
        let invalid = xml.replace("21004", "999");
        assert!(ahb_read(&roxmltree::Document::parse(&invalid).unwrap(), false).is_err());
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let ahb = ahb_read(&doc, false).unwrap();
        let cases = ahb["anwendungsfaelle"].as_array().unwrap();
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0]["rows"][0]["before"], "00004");
        assert_eq!(
            cases[0]["elements"][0]["operands"][0],
            json!({"code":"ACE","operand":"X"})
        );
        assert_eq!(cases[1]["elements"].as_array().unwrap().len(), 1);
        assert_eq!(cases[1]["elements"][0]["occurrence"], 1);
        assert!(cases[0]["elements"][0].get("occurrence").is_none());
        assert_eq!(ahb["conditions"]["7"], "A required reference");
        let split = xml.replace(">X<", ">M [2] ∧ [506] S [3] ∧ [506]<");
        let split = roxmltree::Document::parse(&split).unwrap();
        let split = ahb_read(&split, false).unwrap();
        assert_eq!(
            split["anwendungsfaelle"][0]["elements"][0]["operands"],
            json!([{"code":"ACE","operand":"M [2] ∧ [506]"},{"code":"ACE","operand":"S [3] ∧ [506]"}])
        );
        let ambiguous = xml.replace(">X<", ">M [2] ∧ S [3]<");
        let ambiguous = roxmltree::Document::parse(&ambiguous).unwrap();
        let reason = ahb_read(&ambiguous, false).unwrap_err();
        assert!(
            reason.contains("XML byte") && reason.contains("SG2 RFF 1153"),
            "{reason}"
        );
        let page_break = format!(
            "<w:tr>{}{}</w:tr><w:tr>{}{}{}</w:tr>",
            cell(100, "EDIFACT Struktur"),
            nested(400, &format!("{header}{pids}")),
            cell(100, ""),
            cell(300, ""),
            cell(100, "continued")
        );
        let marker = "[7] A required reference</w:t></w:r></w:p></w:tc></w:tr>";
        let continued = xml.replace(marker, &format!("{marker}{page_break}"));
        let doc = roxmltree::Document::parse(&continued).unwrap();
        assert_eq!(
            ahb_read(&doc, false).unwrap()["conditions"]["7"],
            "A required reference continued"
        );
        let changed = xml.replace(">X<", ">M<");
        let changed = roxmltree::Document::parse(&changed).unwrap();
        let mut differences = Vec::new();
        diff(
            "/ahb",
            &ahb,
            &ahb_read(&changed, false).unwrap(),
            &mut differences,
        );
        assert_eq!(differences.len(), 1);
        assert_eq!(
            differences[0]["path"],
            "/ahb/anwendungsfaelle/0/elements/0/operands/0/operand"
        );
    }

    #[test]
    #[ignore = "requires the local BDEW Word mirror"]
    fn word_editions_preserve_columns_continuations_and_alternatives() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mirror = root.join("regulatories/bdew-mako");
        let profiles = root.join("crates/edi-energy/profiles");
        let sources = read_json(&profiles.join("sources.json")).unwrap();
        for (edition, file) in [
            (
                "partin/fv20261001",
                "PARTIN_AHB_1.1_-_informatorische_Lesefassung.docx",
            ),
            (
                "mscons/fv20260401",
                "MSCONS_AHB_3.1g_-_informatorische_Lesefassung_-_konsolidierte_Lesefassung_mit_Fehlerkorrekturen_Stand_02.03.2026.docx",
            ),
            (
                "aperak/fv20251001",
                "APERAK_AHB_1.0_-_informatorische_Lesefassung_-_konsolidierte_Lesefassung_mit_Fehlerkorrekturen_Stand_30.09.2025.docx",
            ),
            (
                "comdis/fv20260401",
                "COMDIS_AHB_1.0h_-_informatorische_Lesefassung.docx",
            ),
            (
                "iftsta/fv20251001",
                "IFTSTA_AHB_2.0h_-_informatorische_Lesefassung_-_konsolidierte_Lesefassung_mit_Fehlerkorrekturen_Stand_23.06.2025.docx",
            ),
            (
                "invoic/fv20260401",
                "INVOIC_AHB_1.0a_-_informatorische_Lesefassung.docx",
            ),
            (
                "ordchg/fv20250401",
                "ORDCHG_AHB_1.0a_-_informatorische_Lesefassung.docx",
            ),
            (
                "quotes/fv20251001",
                "QUOTES_AHB_1.1_-_informatorische_Lesefassung.docx",
            ),
            (
                "remadv/fv20260401",
                "REMADV_AHB_1.0a_-_informatorische_Lesefassung.docx",
            ),
            (
                "reqote/fv20251001",
                "REQOTE_AHB_1.1_-_informatorische_Lesefassung.docx",
            ),
        ] {
            let source = &sources["profiles"][edition];
            let (input, _) = xml(
                &mirror.join(file),
                &mirror.join("manifest.json"),
                source["ahb"].as_str().unwrap(),
            )
            .unwrap();
            let document = roxmltree::Document::parse(&input).unwrap();
            let mut origins = Vec::new();
            let reading = ahb_read_with_origins(
                &document,
                source["pid_exempt"].as_bool().unwrap_or(false),
                &mut origins,
                &mut Vec::new(),
            )
            .unwrap();
            let binding = read_json(&profiles.join(edition).join("ahb.json")).unwrap();
            if edition == "ordchg/fv20250401" {
                assert_eq!(reading["conditions"]["940"], binding["conditions"]["940"]);
                assert!(
                    reading["conditions"]["940"]
                        .as_str()
                        .unwrap()
                        .ends_with("Ziffern folgen")
                );
            }
            let actual = reading["anwendungsfaelle"].as_array().unwrap();
            if edition == "iftsta/fv20251001" {
                let case = actual.iter().find(|c| c["pid"] == 21011).unwrap();
                let reason_list = case["elements"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["nr"] == "00021" && e["de"] == "1131")
                    .unwrap();
                assert_eq!(
                    reason_list["operands"],
                    json!([
                        {"code":"G_0055","operand":"X [493]"}, {"code":"S_0057","operand":"X [492]"}
                    ])
                );
            }
            if edition == "invoic/fv20260401" {
                for case in actual {
                    let association = case["elements"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|e| e["nr"] == "00003" && e["de"] == "0057")
                        .unwrap();
                    assert_eq!(
                        association["operands"],
                        json!([{"code":"2.8e","operand":"X"}])
                    );
                }
            }
            if edition == "remadv/fv20260401" {
                // REMADV AHB 1.0a ch. 3.1.2 p. 17. Both editions must retain the entire XOR.
                use edi_energy::profile::conditions::Status;
                assert_eq!(
                    reading["conditions"]["517"],
                    "Hinweis: Wenn in dieser SG5 in AJT DE4465 ein Code aus Cluster Ablehnung auf Summenebene verwendet wird, ist diese SG7 so oft zu wiederholen, bis alle Fehler der Summenebene genannt sind."
                );
                let body = children(document.root_element(), "body").next().unwrap();
                let table = children(body, "tbl").nth(3).unwrap();
                let row = children(table, "tr").nth(86).unwrap();
                let cell = children(row, "tc").nth(1).unwrap();
                // The first printed run is the description; the eight remaining runs belong to 33003.
                let printed: Vec<_> = cell
                    .descendants()
                    .filter(|n| is(*n, "t"))
                    .skip(1)
                    .map(|n| {
                        json!({"xml":[n.range().start,n.range().end],"text":n.text().unwrap(),
                            "ancestors":[table.range().start,row.range().start,cell.range().start,
                                n.ancestors().find(|p| is(*p,"p")).unwrap().range().start]})
                    })
                    .collect();
                assert_eq!(printed.len(), 8);
                let case = actual.iter().position(|c| c["pid"] == 33003).unwrap();
                let element = actual[case]["elements"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .position(|e| e["nr"] == "00017" && e["de"] == "4465")
                    .unwrap();
                let evidence: Vec<_> = origins
                    .iter()
                    .filter(|f| f["case_index"] == case && f["element_index"] == element)
                    .collect();
                assert_eq!(evidence.len(), 1);
                assert_eq!(evidence[0]["text_nodes"], json!(printed));
                let expected = Status::parse(REMADV_33003_AJT).unwrap();
                for cases in [actual, binding["anwendungsfaelle"].as_array().unwrap()] {
                    let case = cases.iter().find(|c| c["pid"] == 33003).unwrap();
                    let group = case["rows"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|r| r["group"] == "SG7" && r["before"] == "00017")
                        .unwrap();
                    assert_eq!(
                        Status::parse(group["status"][0].as_str().unwrap()).unwrap(),
                        Status::parse("Muss [517] ⊻ [518] ⊻ [519] ⊻ [520] ⊻ [521] ⊻ [535] ⊻ [537]")
                            .unwrap()
                    );
                    let element = case["elements"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|e| e["nr"] == "00017" && e["de"] == "4465")
                        .unwrap();
                    assert_eq!(
                        Status::parse(element["operands"][0]["operand"].as_str().unwrap()).unwrap(),
                        expected
                    );
                }
            }
            if edition == "partin/fv20261001" {
                // PARTIN AHB 1.1 ch. 5.1 p. 13, PID 37000.
                let case = actual.iter().find(|c| c["pid"] == 37000).unwrap();
                let element = case["elements"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["nr"] == "00011" && e["de"] == "3251")
                    .unwrap();
                assert_eq!(
                    element["operands"],
                    json!([{"operand":"M [2] ∧ [506]"},{"operand":"S [3] ∧ [506]"}])
                );
            }
            if edition == "mscons/fv20260401" {
                // MSCONS AHB 3.1g ch. 6.3.7 p. 33, PID 13019.
                let case = actual.iter().find(|c| c["pid"] == 13019).unwrap();
                let row = case["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["group"] == "SG1" && r["before"] == "00006")
                    .unwrap();
                assert_eq!(
                    row["status"],
                    json!(["Soll [1] ∧ [68]", "Muss [35] ∧ ([38] ⊻ [113])"])
                );
            }
            let expected = binding["anwendungsfaelle"].as_array().unwrap();
            assert!(
                actual
                    .iter()
                    .map(|case| &case["pid"])
                    .eq(expected.iter().map(|case| &case["pid"])),
                "{edition}"
            );
            for case in actual {
                assert!(
                    !case["elements"].as_array().unwrap().is_empty(),
                    "{edition}: {}",
                    case["pid"]
                );
                if edition == "comdis/fv20260401" && case["pid"] == 29002 {
                    // COMDIS AHB 1.0h pp. 7–8 divides DOC 1001 between two pages.
                    let document_kind = case["elements"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|e| e["nr"] == "00010" && e["de"] == "1001")
                        .unwrap();
                    assert_eq!(
                        document_kind["operands"],
                        json!([{"code":"Z41","operand":"X"},{"code":"Z42","operand":"X"}])
                    );
                }
                if edition == "invoic/fv20260401" {
                    // The final shared segment follows the physical table breaks for all eleven cases.
                    assert!(
                        case["rows"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|r| r["nr"] == "00063"),
                        "{}",
                        case["pid"]
                    );
                }
            }
        }
    }

    fn reconstruct(nodes: &Value, spans: &Value) -> String {
        let mut value = String::new();
        for span in spans.as_array().unwrap() {
            let [node, start, end]: [usize; 3] = serde_json::from_value(span.clone()).unwrap();
            let text = nodes[node]["text"].as_str().unwrap();
            assert!(start < end && end <= text.chars().count());
            value.extend(
                text.chars()
                    .take(end)
                    .skip(start)
                    .filter(|c| !c.is_whitespace()),
            );
        }
        value
    }

    fn check_status_origins(ahb: &Value, fields: &[Value]) {
        let mut paths = BTreeSet::new();
        for field in fields {
            let origins = field["status_paths"].as_array().unwrap();
            assert_eq!(
                field["status_spans"].as_array().unwrap().len(),
                origins.len()
            );
            for (i, path) in origins.iter().enumerate() {
                let path = path.as_str().unwrap();
                assert!(paths.insert(path));
                let status = ahb.pointer(path).unwrap().as_str().unwrap();
                assert_eq!(
                    reconstruct(&field["text_nodes"], &field["status_spans"][i]),
                    status.split_whitespace().collect::<String>(),
                    "{path}"
                );
            }
        }
        // Single Muss/Kann rows can come from the Word MIG. Only the AHB
        // supplies predicates or several alternatives at one position.
        for (case, column) in ahb["anwendungsfaelle"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
        {
            for (row, entry) in column["rows"].as_array().unwrap().iter().enumerate() {
                let statuses = entry["status"].as_array().unwrap();
                for (i, value) in statuses.iter().enumerate() {
                    if statuses.len() > 1 || (value != "Muss" && value != "Kann") {
                        assert!(paths.contains(
                            format!("/anwendungsfaelle/{case}/rows/{row}/status/{i}").as_str()
                        ));
                    }
                }
            }
        }
    }

    fn check_origins(ahb: &Value, fields: &[Value]) {
        let cases = ahb["anwendungsfaelle"].as_array().unwrap();
        let mut paths = BTreeSet::new();
        for field in fields {
            let origins = field["operand_paths"].as_array().unwrap();
            assert_eq!(field["operand_count"], origins.len());
            assert_eq!(
                field["operand_spans"].as_array().unwrap().len(),
                origins.len()
            );
            for (alternative, path) in origins.iter().enumerate() {
                let path = path.as_str().unwrap();
                assert!(paths.insert(path), "duplicate Word origin {path}");
                let index = field["first_operand"].as_u64().unwrap() as usize + alternative;
                let owner = format!(
                    "/anwendungsfaelle/{}/elements/{}",
                    field["case_index"], field["element_index"]
                );
                assert_eq!(path, format!("{owner}/operands/{index}"));
                let element = ahb.pointer(&owner).unwrap();
                assert_eq!(field["nr"], element["nr"]);
                assert_eq!(field["de"], element["de"]);
                assert_eq!(
                    field["occurrence"],
                    element["occurrence"].as_u64().unwrap_or_default()
                );
                let operand = ahb.pointer(path).unwrap();
                let compact = |text: &str| text.split_whitespace().collect::<String>();
                assert_eq!(
                    reconstruct(&field["text_nodes"], &field["operand_spans"][alternative]),
                    compact(operand["operand"].as_str().unwrap()),
                    "{path}"
                );
                if let Some(code) = operand["code"].as_str() {
                    assert_eq!(
                        reconstruct(&field["code_nodes"], &field["code_spans"]),
                        compact(code),
                        "{path}"
                    );
                } else {
                    assert!(field.get("code_nodes").is_none() && field.get("code_spans").is_none());
                }
            }
        }
        let count: usize = cases
            .iter()
            .flat_map(|case| case["elements"].as_array().unwrap())
            .map(|element| element["operands"].as_array().unwrap().len())
            .sum();
        assert_eq!(paths.len(), count, "every operand needs exactly one origin");
    }

    // A snapshot pins structural drift only. PDF review is a separate decision.
    fn baselines() -> BTreeMap<String, (usize, String)> {
        serde_json::from_str(include_str!("docx_profiles/differences.json")).unwrap()
    }

    fn fingerprint(differences: &[Value]) -> (usize, String) {
        use sha2::{Digest as _, Sha256};
        let digest = Sha256::digest(serde_json::to_vec(differences).unwrap());
        (differences.len(), hex::encode(digest))
    }

    #[test]
    fn word_comparison_covers_every_edition_and_detects_replaced_differences() {
        let sources = read_json(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../crates/edi-energy/profiles/sources.json"),
        )
        .unwrap();
        let editions = sources["profiles"].as_object().unwrap();
        let pins = baselines();
        assert_eq!(
            pins.keys().collect::<BTreeSet<_>>(),
            editions.keys().collect::<BTreeSet<_>>()
        );
        let delta = json!({"path":"/ahb/conditions/1","pdf":"a","word":"b"});
        assert_ne!(fingerprint(&[]), fingerprint(std::slice::from_ref(&delta)));
        let replacement = json!({"path":"/ahb/conditions/1","pdf":"a","word":"c"});
        assert_ne!(fingerprint(&[delta]), fingerprint(&[replacement]));
    }

    #[test]
    #[ignore = "requires the local BDEW Word mirror"]
    fn mirrored_word_inputs_write_typed_profiles_and_report_differences() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let sources = read_json(&root.join("crates/edi-energy/profiles/sources.json")).unwrap();
        let mirror = root.join("regulatories/bdew-mako");
        let pins = baselines();
        for (key, source) in sources["profiles"].as_object().unwrap() {
            let profile = key.as_str();
            let kind = crate::import_profiles::profile_directory(profile)
                .unwrap()
                .0
                .to_ascii_uppercase();
            let binding = root.join("crates/edi-energy/profiles").join(profile);
            let before =
                ["mig.json", "ahb.json"].map(|name| std::fs::read(binding.join(name)).unwrap());
            let [mig, ahb] = ["mig", "ahb"].map(|kind| {
                let pdf = source[kind].as_str().unwrap();
                let (name, _) =
                    crate::sync_regulatories::word_edition(&mirror.join("manifest.json"), pdf)
                        .unwrap();
                mirror.join(name)
            });
            let out = temp.path().join(profile.replace('/', "-"));
            let args = [
                "--from-docx".to_owned(),
                "--profile".into(),
                profile.into(),
                "--mig-docx".into(),
                mig.display().to_string(),
                "--ahb-docx".into(),
                ahb.display().to_string(),
                "--output".into(),
                out.display().to_string(),
            ];
            let result = run(root, &args);
            assert!(out.join("diff.json").exists(), "{profile}: {result:?}");
            let mig = read_json(&out.join("mig.json")).unwrap();
            let ahb = read_json(&out.join("ahb.json")).unwrap();
            let origins = read_json(&out.join("word-origins.json")).unwrap();
            assert_eq!(origins["source"], ahb["source"]);
            check_status_origins(&ahb, origins["status_fields"].as_array().unwrap());
            check_origins(&ahb, origins["element_operand_fields"].as_array().unwrap());
            if kind == "MSCONS" {
                let binding: Value = serde_json::from_slice(&before[0]).unwrap();
                assert_eq!(mig["envelope"], binding["envelope"]);
                assert_eq!(mig["envelope"][0]["tag"], "UNB");
                assert_eq!(mig["envelope"][1]["tag"], "UNZ");
            }
            let mig: edi_energy::profile::model::MigProfile = serde_json::from_value(mig).unwrap();
            let ahb: edi_energy::profile::model::AhbProfile = serde_json::from_value(ahb).unwrap();
            if kind == "ORDCHG" {
                assert_eq!(
                    ahb.conditions.get("1").map(String::as_str),
                    Some("MP-ID nur aus Sparte Strom")
                );
            }
            assert!(!mig.segments().is_empty());
            let expected: edi_energy::profile::model::AhbProfile =
                serde_json::from_slice(&before[1]).unwrap();
            assert!(
                ahb.anwendungsfaelle
                    .iter()
                    .map(|case| case.pid)
                    .eq(expected.anwendungsfaelle.iter().map(|case| case.pid))
            );
            assert!(
                ahb.anwendungsfaelle
                    .iter()
                    .all(|c| !c.rows.is_empty() && !c.elements.is_empty())
            );
            let report = read_json(&out.join("diff.json")).unwrap();
            assert_eq!(result.is_ok(), report["difference_count"] == 0);
            assert_eq!(report["verdict_differences"], json!([]), "{profile}");
            assert_eq!(report["incomplete_cases"], json!([]), "{profile}");
            assert_eq!(
                report["generated_cases"],
                expected.anwendungsfaelle.len(),
                "{profile}"
            );
            let differences = report["differences"].as_array().unwrap();
            assert_eq!(
                fingerprint(differences),
                pins[profile],
                "{profile}: {differences:#?}"
            );
            if kind == "MSCONS" {
                for id in ["95", "96"] {
                    assert_eq!(ahb.conditions.get(id), Some(&expected.conditions[id]));
                }
            }
            if profile == "invoic/fv20260401" {
                let row = ahb.anwendungsfaelle[1]
                    .rows
                    .iter()
                    .find(|r| r.nr.as_deref() == Some("00059"))
                    .expect("the optional MOA has marked elements");
                assert_eq!(row.status, ["Kann"]);
            }
            if kind == "INVOIC" {
                assert!(report["differences"].as_array().unwrap().iter().all(|d| {
                    !d["path"]
                        .as_str()
                        .unwrap()
                        .starts_with("/mig/structure/0/elements/1/components/4/")
                }));
            }
            if matches!(profile, "comdis/fv20260401" | "ordchg/fv20250401") {
                assert_eq!(report["differences"], json!([]), "{profile}");
            }
            if kind == "COMDIS" {
                assert_eq!(ahb.packages.get("1P").map(String::as_str), Some(""));
            }
            if profile == "aperak/fv20261001" {
                // MIG 2.2 pp. 12 and 16 print two NAD alternatives and a single FTX before the commentary.
                let expected: edi_energy::profile::model::MigProfile =
                    serde_json::from_slice(&before[0]).unwrap();
                for segment in expected
                    .segments()
                    .into_iter()
                    .filter(|s| matches!(s.tag.as_str(), "NAD" | "FTX"))
                {
                    let actual = mig
                        .segments()
                        .into_iter()
                        .find(|s| s.nr == segment.nr)
                        .unwrap();
                    assert_eq!(actual.example, segment.example, "segment {}", segment.nr);
                }
            }
            assert_eq!(report["adjudicated"], false);
            assert!(!report["limitations"].as_array().unwrap().is_empty());
            for (name, bytes) in ["mig.json", "ahb.json"].into_iter().zip(before) {
                use sha2::{Digest as _, Sha256};
                assert_eq!(
                    report["binding_profile_sha256"][name.trim_end_matches(".json")],
                    hex::encode(Sha256::digest(&bytes))
                );
                assert_eq!(std::fs::read(binding.join(name)).unwrap(), bytes);
            }
            let evidence = std::fs::read(out.join("diff.json")).unwrap();
            assert!(
                run(root, &args)
                    .unwrap_err()
                    .contains("new scratch directory")
            );
            assert_eq!(std::fs::read(out.join("diff.json")).unwrap(), evidence);
            eprintln!(
                "{profile}: {} segments, {} cases, {} conditions, {} raw differences",
                mig.segments().len(),
                ahb.anwendungsfaelle.len(),
                ahb.conditions.len(),
                report["difference_count"]
            );
        }
    }

    #[test]
    fn scratch_rejects_workspace_and_symlink_destinations() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        assert!(scratch(root.path(), outside.path()).is_err());
        assert!(scratch(root.path(), &root.path().join("new")).is_err());
        assert!(scratch(root.path(), &root.path().join("a/../new")).is_err());
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(root.path(), outside.path().join("link")).unwrap();
            assert!(scratch(root.path(), &outside.path().join("link/new")).is_err());
        }
    }

    #[test]
    fn missing_tables_and_layouts_refuse_extraction() {
        let xml = format!(r#"<w:document xmlns:w="{W}"/>"#);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert!(mig_read(&doc).unwrap_err().contains("Nachrichtenstruktur"));
        assert!(ahb_read(&doc, false).unwrap_err().contains("no populated"));
        let xml = format!(
            r#"<w:document xmlns:w="{W}"><w:tbl><w:tr>{}</w:tr><w:tr>{}</w:tr></w:tbl></w:document>"#,
            cell(100, "Status Ebene Inhalt"),
            cell(100, "0001 00001 BGM M M 1 1 0 Message")
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert!(mig_read(&doc).unwrap_err().contains("missing Word layout"));
        let envelope_header = |status| {
            format!(
                "<w:tr>{}{}{}{}</w:tr>",
                cell(100, "0000 00001"),
                cell(100, "UNB"),
                cell(100, status),
                cell(100, "Envelope")
            )
        };
        for (headers, expected) in [
            (envelope_header("M"), "invalid Word envelope layout"),
            (
                envelope_header("M 1 M 1 0"),
                "conflicting structure and envelope tags",
            ),
            (
                format!(
                    "{}{}",
                    envelope_header("M 1 M 1 0"),
                    envelope_header("M 1 M 2 0")
                ),
                "conflicting Word envelope headers",
            ),
        ] {
            let input = xml.replace(
                "</w:document>",
                &format!("<w:tbl>{headers}</w:tbl></w:document>"),
            );
            assert!(
                mig_read(&roxmltree::Document::parse(&input).unwrap())
                    .unwrap_err()
                    .contains(expected)
            );
        }
    }

    #[test]
    fn verdicts_follow_the_same_wire_and_ignore_editorial_differences() {
        use edi_energy::profile::Profile;
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/edi-energy/profiles/comdis/fv20260401");
        let mig = std::fs::read_to_string(dir.join("mig.json")).unwrap();
        let ahb = std::fs::read_to_string(dir.join("ahb.json")).unwrap();
        let published = Profile::from_json(&mig, &ahb).unwrap();
        let mut reading: Value = serde_json::from_str(&ahb).unwrap();
        reading["anwendungsfaelle"][0]["name"] = json!("Another label");
        let compare = |reading: &Value| {
            compare_verdicts(
                &published,
                &Profile::from_json(&mig, &reading.to_string()).unwrap(),
            )
        };
        assert!(compare(&reading).differences.is_empty());
        // COMDIS AHB 1.0h ch. 9 p. 6 assigns BGM 456 to 29001 and 739 to 29002.
        let rule = reading["anwendungsfaelle"][0]["elements"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|e| e["nr"] == "00002" && e["de"] == "1001")
            .unwrap();
        rule["operands"] = json!([{"code":"739","operand":"X"}]);
        reading["anwendungsfaelle"]
            .as_array_mut()
            .unwrap()
            .reverse();
        let comparison = compare(&reading);
        assert!(comparison.incomplete.is_empty());
        assert_eq!(comparison.cases.len(), 2);
        assert_eq!(comparison.cases[0]["word_case_index"], 1);
        assert!(comparison.cases[0]["pdf_allows_send"].as_bool().unwrap());
        assert!(!comparison.cases[0]["word_allows_send"].as_bool().unwrap());
        assert_eq!(
            comparison.cases[0]["message_sha256"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
        let mut differences = comparison.differences;
        assert_eq!(differences.len(), 1);
        assert_eq!(differences[0]["pid"], 29001);
        assert_eq!(differences[0]["pdf_blockers"], json!([]));
        assert!(
            differences[0]["word_blockers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|issue| issue["segment"] == "BGM")
        );
        locate_verdicts(
            &mut differences,
            "Prüfidentifikator 29002\nBGM 00002 Muss\n\x0cPrüfidentifikator 29001\nBGM 00002 Muss\nEDIFACT Struktur\nPrüfidentifikator 29002\nDOC 00010 Muss",
        );
        assert_eq!(
            differences[0]["word_blockers"][0]["ahb_segment_pages"],
            json!([2])
        );
        reading["anwendungsfaelle"]
            .as_array_mut()
            .unwrap()
            .remove(1);
        let incomplete = compare(&reading);
        assert_eq!(incomplete.cases.len(), 1);
        assert_eq!(incomplete.incomplete[0]["case"]["pid"], 29001);
    }

    #[test]
    fn the_condition_controls_the_send_decision() {
        use edi_energy::profile::Profile;
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/edi-energy/profiles/comdis/fv20260401");
        let mig = std::fs::read_to_string(dir.join("mig.json")).unwrap();
        let ahb = std::fs::read_to_string(dir.join("ahb.json")).unwrap();
        let mut reading: Value = serde_json::from_str(&ahb).unwrap();
        let condition = "[42]";
        let row = reading["anwendungsfaelle"][0]["rows"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|r| r["nr"] == "00005")
            .unwrap();
        row["status"] = json!([format!("Muss {condition}")]);
        reading["conditions"]["42"] = json!("Wenn BGM+456 vorhanden");
        let published = Profile::from_json(&mig, &reading.to_string()).unwrap();
        reading["conditions"]["42"] = json!("Wenn BGM+739 vorhanden");
        let word = Profile::from_json(&mig, &reading.to_string()).unwrap();
        let wire = published.skeleton(
            &published.anwendungsfaelle()[0],
            &edi_energy::profile::SkeletonParties::default(),
        );
        let pid = edi_energy::Pruefidentifikator::new(29001).ok();
        assert!(
            word.validate(&wire, pid)
                .iter()
                .any(edi_energy::profile::validate::bars_sending),
            "{:?}",
            word.validate(&wire, pid)
        );
        let compared = compare_verdicts(&published, &word);
        assert_eq!(compared.differences.len(), 1, "{:?}", compared.cases);
        assert_eq!(compared.differences[0]["pid"], 29001);
        assert!(
            compared.differences[0]["word_blockers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|issue| issue["segment"] == "CUX")
        );
    }

    #[test]
    fn agreements_retain_blockers_and_advisories_do_not_block() {
        use edi_energy::profile::{Profile, SkeletonParties, validate::bars_sending};
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/edi-energy/profiles/comdis/fv20260401");
        let mig = std::fs::read_to_string(dir.join("mig.json")).unwrap();
        let ahb = std::fs::read_to_string(dir.join("ahb.json")).unwrap();
        let baseline = Profile::from_json(&mig, &ahb).unwrap();
        let wire = baseline.skeleton(&baseline.anwendungsfaelle()[0], &SkeletonParties::default());
        let issues = baseline.validate(&wire, edi_energy::Pruefidentifikator::new(29001).ok());
        assert!(
            issues
                .iter()
                .any(|i| !bars_sending(i) && i.context_get("nr") == Some("00012")),
            "{issues:?}"
        );
        let mut reading: Value = serde_json::from_str(&ahb).unwrap();
        for condition in ["23", "24", "492"] {
            reading["conditions"][condition] = json!("An unread prerequisite");
        }
        let advisory = Profile::from_json(&mig, &reading.to_string()).unwrap();
        let other_issues =
            advisory.validate(&wire, edi_energy::Pruefidentifikator::new(29001).ok());
        assert_ne!(issues, other_issues);
        assert!(other_issues.iter().all(|i| !bars_sending(i)));
        let result = compare_verdicts(&baseline, &advisory);
        assert!(result.incomplete.is_empty() && result.differences.is_empty());

        let mut impossible: Value = serde_json::from_str(&ahb).unwrap();
        let element = impossible["anwendungsfaelle"][0]["elements"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|e| e["nr"] == "00002" && e["de"] == "1001")
            .unwrap();
        element["operands"] = json!([{"code":"999","operand":"X"}]);
        let blocked = Profile::from_json(&mig, &impossible.to_string()).unwrap();
        let mut changed = impossible;
        changed["anwendungsfaelle"][0]["rows"]
            .as_array_mut()
            .unwrap()
            .retain(|r| r["nr"] != "00005");
        let other = Profile::from_json(&mig, &changed.to_string()).unwrap();
        let result = compare_verdicts(&blocked, &other);
        assert!(
            result.differences.is_empty() && result.incomplete.is_empty(),
            "{:?}",
            result.differences
        );
        let row = &result.cases[0];
        assert_eq!(row["pdf_allows_send"], false);
        assert_ne!(row["pdf_blockers"], row["word_blockers"]);
    }

    #[test]
    fn ambiguous_named_columns_stay_incomplete_after_reordering() {
        use edi_energy::profile::Profile;
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/edi-energy/profiles/aperak/fv20261001");
        let mig = std::fs::read_to_string(dir.join("mig.json")).unwrap();
        let ahb = std::fs::read_to_string(dir.join("ahb.json")).unwrap();
        let mut reading: Value = serde_json::from_str(&ahb).unwrap();
        let cases = reading["anwendungsfaelle"].as_array_mut().unwrap();
        cases.reverse();
        let source = Profile::from_json(&mig, &ahb).unwrap();
        let compare = |v: &Value| {
            compare_verdicts(&source, &Profile::from_json(&mig, &v.to_string()).unwrap())
        };
        let matched = compare(&reading);
        assert!(matched.incomplete.is_empty());
        assert_eq!(matched.cases[0]["word_case_index"], 1);
        let same = reading["anwendungsfaelle"][0].clone();
        reading["anwendungsfaelle"][1] = same;
        assert_eq!(compare(&reading).incomplete.len(), 2);
    }

    #[test]
    fn repeated_pid_columns_match_their_distinct_names() {
        use edi_energy::profile::Profile;
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/edi-energy/profiles/comdis/fv20260401");
        let mig = std::fs::read_to_string(dir.join("mig.json")).unwrap();
        let mut reading = read_json(&dir.join("ahb.json")).unwrap();
        let mut second = reading["anwendungsfaelle"][0].clone();
        second["name"] = json!("Second column");
        reading["anwendungsfaelle"][1] = second;
        let binding = Profile::from_json(&mig, &reading.to_string()).unwrap();
        reading["anwendungsfaelle"]
            .as_array_mut()
            .unwrap()
            .reverse();
        let word = Profile::from_json(&mig, &reading.to_string()).unwrap();
        let result = compare_verdicts(&binding, &word);
        assert!(result.incomplete.is_empty(), "{:?}", result.incomplete);
        assert_eq!(result.cases[0]["word_case_index"], 1);
        assert_eq!(result.cases[1]["word_case_index"], 0);
    }

    #[test]
    #[ignore = "requires the publisher Word mirror"]
    fn a_missing_pdf_preserves_the_full_comparison() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let profiles = Path::new("crates/edi-energy/profiles");
        let edition = "comdis/fv20260401";
        let copy = |relative: &Path| {
            let target = workspace.path().join(relative);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::copy(root.join(relative), target).unwrap();
        };
        copy(&profiles.join("sources.json"));
        copy(&profiles.join(edition).join("mig.json"));
        copy(Path::new("regulatories/bdew-mako/manifest.json"));
        let relative = profiles.join(edition).join("ahb.json");
        let mut ahb = read_json(&root.join(&relative)).unwrap();
        let codes = ahb["anwendungsfaelle"][0]["elements"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|e| e["nr"] == "00002" && e["de"] == "1001")
            .unwrap();
        codes["operands"] = json!([{"code":"739","operand":"X"}]);
        write_json(&workspace.path().join(relative), &ahb).unwrap();
        let mirror = root.join("regulatories/bdew-mako");
        let out = scratch.path().join("report");
        let args = [
            "--from-docx".into(),
            "--profile".into(),
            edition.into(),
            "--mig-docx".into(),
            mirror
                .join("COMDIS_MIG_1.0g_-_informatorische_Lesefassung.docx")
                .display()
                .to_string(),
            "--ahb-docx".into(),
            mirror
                .join("COMDIS_AHB_1.0h_-_informatorische_Lesefassung.docx")
                .display()
                .to_string(),
            "--output".into(),
            out.display().to_string(),
        ];
        assert!(run(workspace.path(), &args).is_err());
        let report = read_json(&out.join("diff.json")).unwrap();
        assert!(report["source_review"]["lookup_error"].is_string());
        assert_eq!(report["case_verdicts"].as_array().unwrap().len(), 2);
        assert!(report["difference_count"].as_u64().unwrap() > 0);
        assert_eq!(report["incomplete_cases"], json!([]));
        assert_eq!(report["verdict_differences"][0]["pid"], 29001);
        assert_eq!(
            report["verdict_differences"][0]["word_blockers"][0]["page_status"],
            "unlocated"
        );
    }

    #[test]
    fn page_lookup_requires_readable_bytes_with_the_binding_digest() {
        use sha2::{Digest as _, Sha256};
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("regulatories/bdew-mako");
        std::fs::create_dir_all(&dir).unwrap();
        let mut source: edi_energy::profile::model::Source =
            serde_json::from_value(json!({"file":"test.pdf"})).unwrap();
        assert!(
            binding_page_text(root.path(), &source)
                .unwrap_err()
                .contains("document mirror")
        );
        std::fs::write(dir.join("test.pdf"), b"unreadable").unwrap();
        assert!(
            binding_page_text(root.path(), &source)
                .unwrap_err()
                .contains("digest mismatch")
        );
        source.sha256 = Some(hex::encode(Sha256::digest(b"unreadable")));
        assert!(binding_page_text(root.path(), &source).is_err());
    }

    #[test]
    fn differences_report_missing_and_changed_fields() {
        let mut differences = Vec::new();
        diff(
            "/ahb",
            &json!({"rows":[{"status":"Muss"}]}),
            &json!({"rows":[{"status":"Kann"},{}]}),
            &mut differences,
        );
        assert_eq!(differences.len(), 2);
        assert_eq!(differences[0]["path"], "/ahb/rows/0/status");
        diff(
            "",
            &json!({"only_pdf":1}),
            &json!({"only_word":2}),
            &mut differences,
        );
        assert_eq!(differences.len(), 4);
    }

    #[test]
    fn missing_null_fields_and_pointer_tokens_remain_visible() {
        let mut differences = Vec::new();
        diff("", &json!({"a/~":null}), &json!({}), &mut differences);
        assert_eq!(differences.len(), 1);
        assert_eq!(differences[0]["path"], "/a~1~0");
        assert_eq!(differences[0]["pdf_present"], true);
        assert_eq!(differences[0]["word_present"], false);
        differences.clear();
        diff("", &json!([]), &json!([null]), &mut differences);
        assert_eq!(differences.len(), 1);
        assert_eq!(differences[0]["path"], "/0");
        assert_eq!(differences[0]["pdf_present"], false);
        assert_eq!(differences[0]["word_present"], true);
    }

    #[test]
    fn split_runs_preserve_words_and_paragraph_boundaries() {
        let xml = format!(
            r#"<w:tc xmlns:w="{W}"><w:p><w:r><w:t>Prüf</w:t></w:r><w:r><w:t>identifikator</w:t></w:r></w:p><w:p><w:r><w:t>21000</w:t></w:r></w:p></w:tc>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert_eq!(text(doc.root_element()), "Prüfidentifikator 21000");
    }
}
