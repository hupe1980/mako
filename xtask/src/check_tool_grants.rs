//! Guard: every agent tool grant matches a real MCP tool, and says the truth
//! about whether it mutates.
//!
//! An `agentd` manifest grants `tool://einsd/get_plant` with a `mutates` flag
//! and, when it mutates, `requires_approval: true`. Both facts are *restated*
//! from the server side, where the tool is declared with rmcp's
//! `read_only_hint` and `read_meta()`. Two statements of one fact drift, and both
//! directions of drift are silent:
//!
//! * **A read declared mutating** stops for a human on every call, so the
//!   specialist cannot look anything up without an approval that no worklist
//!   would ever show.
//! * **A mutation declared read-only** is dispatched unattended, which is the
//!   same mistake with the consequences reversed.
//! * **A grant naming no tool at all** fails at the first call, inside a run,
//!   as a message to the model rather than as a deployment error.
//! * **A mutating grant on a `tool-calling` agent** can never be dispatched at
//!   all: the arguments come from a model completion, agentplane labels every
//!   completion untrusted, and its taint gate refuses a mutating sink with
//!   untrusted arguments — *after* a human has approved the call. 108 grants
//!   across 27 manifests were in this state, each reading as an ability the
//!   agent did not have.
//! * **Any grant to a mutating tool while the recorded posture is advisory.**
//!   The AI Act Annex III position rests on the agent plane reaching no
//!   mutating tool, so the first such grant — approved, `planned`, and
//!   declared correctly or not — is refused, naming the page that records the
//!   posture, until the posture and the classification change together.
//!
//! The server's annotation is the authority: it sits beside the code that does
//! or does not write. This check makes the manifests agree with it.
//!
//! ## Documented counts, and the files that carry them
//!
//! The same walk answers a second question: whether the tool, prompt, grant and
//! specialist counts stated across the docs still match the source. Each claim
//! names a file and the phrase that file must contain, and the two halves are
//! read differently. A file the repository **tracks** must be readable — a
//! claim behind a path that no longer resolves passes forever, so a read error
//! is a finding. A file the repository does not track may be absent from a
//! checkout, so its claims are skipped and the skip is *printed*: a silent skip
//! and a pass look identical on a CI log.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Check every grant in every specialist manifest.
///
/// Returns `true` when all of them resolve and agree.
pub fn run(workspace_root: &Path) -> bool {
    let tools = mcp_tools(workspace_root);
    if tools.is_empty() {
        eprintln!("check-tool-grants: found no MCP tool declarations — has the layout changed?");
        return false;
    }
    if let Err(error) = check_contracts(workspace_root, &tools) {
        eprintln!("check-tool-grants: {error}");
        return false;
    }
    if !inventory_matches_the_docs(workspace_root, &tools) {
        return false;
    }

    let agents = workspace_root.join("services/agentd/agents");
    let Ok(entries) = std::fs::read_dir(&agents) else {
        eprintln!(
            "check-tool-grants: no manifests at {} — has the layout changed?",
            agents.display()
        );
        return false;
    };

    // agentd's own tools are compiled in rather than served over MCP, so they
    // resolve a grant without counting towards the services' MCP surface.
    let in_process = in_process_tools(workspace_root);
    if in_process.is_empty() {
        eprintln!("check-tool-grants: no tool declared in {IN_PROCESS} — has the layout changed?");
        return false;
    }
    let mut resolvable = tools.clone();
    resolvable.extend(in_process);

    let mut findings = Findings::default();
    let mut grants = 0usize;

    let mut files: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "yaml"))
        .collect();
    files.sort();

    for file in files {
        let Ok(src) = std::fs::read_to_string(&file) else {
            continue;
        };
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        grants += check_manifest(&mut findings, &name, &src, &resolvable, POSTURE);
    }

    let failures = findings.len();
    if failures == 0 {
        println!(
            "check-tool-grants: {grants} grants across the specialist manifests resolve and \
             agree with the servers' own read-only hints; none reaches a mutating tool while \
             the recorded posture is {POSTURE:?}"
        );
        return true;
    }

    for line in findings.lines() {
        eprintln!("  {line}");
    }
    eprintln!(
        "\ncheck-tool-grants: {failures} problem(s). The server's \
         a read requires both read_meta() and read_only_hint = true; fix the manifest to match, or fix \
         the annotation if the tool was mis-declared."
    );
    false
}

/// What the agent plane may do with a grant, as recorded beside the AI Act
/// Annex III classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Posture {
    /// No grant reaches a mutating tool: the plane reads, drafts and proposes,
    /// and a human acts.
    Advisory,
    /// A grant may reach a mutating tool, subject to the approval and
    /// `planned` rules every mutating grant meets anyway.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "no recorded classification admits dispatch; the tests construct it to \
                      prove the refusal comes from the posture alone"
        )
    )]
    Dispatching,
}

/// The posture in force.
///
/// It changes only together with the Annex III classification recorded on
/// [`DETERMINATION`]: an advisory plane is what Art. 6(1a) of Regulation (EU)
/// 2024/1689, as inserted by Regulation (EU) 2026/1744, describes, and a
/// dispatching one must first be tested against Art. 6(1b). Keying the rule on
/// the server's annotation rather than on the manifest's `mutates` flag means a
/// grant mis-declared `mutates: false` cannot widen the posture either.
const POSTURE: Posture = Posture::Advisory;

/// The page that records the posture and the Annex III classification.
const DETERMINATION: &str = "site/content/docs/compliance/eu-regulations.md";

/// The section of [`DETERMINATION`] a refusal points at.
const DETERMINATION_SECTION: &str = "the-agent-plane-is-advisory";

/// Every finding, by the rule that produced it.
#[derive(Default)]
struct Findings {
    missing: Vec<String>,
    wrong: Vec<String>,
    unapproved: Vec<String>,
    unreachable: Vec<String>,
    beyond_posture: Vec<String>,
}

impl Findings {
    fn len(&self) -> usize {
        self.missing.len()
            + self.wrong.len()
            + self.unapproved.len()
            + self.unreachable.len()
            + self.beyond_posture.len()
    }

    fn lines(&self) -> impl Iterator<Item = &String> {
        self.missing
            .iter()
            .chain(&self.wrong)
            .chain(&self.unapproved)
            .chain(&self.unreachable)
            .chain(&self.beyond_posture)
    }
}

/// Check one manifest's grants against the server inventory and the recorded
/// posture, returning how many grants it holds.
fn check_manifest(
    findings: &mut Findings,
    name: &str,
    src: &str,
    tools: &BTreeMap<String, bool>,
    posture: Posture,
) -> usize {
    // `planned` is the only shape that can dispatch a mutating call: its
    // step arguments are `$input/…` references the runtime resolves, so
    // they keep the run input's labels. A tool-calling agent's arguments
    // come out of a model completion, which agentplane labels untrusted by
    // construction, and the taint gate refuses a mutating sink with
    // untrusted arguments — after the human approved it, which is worse
    // than refusing before.
    let Some((planned, manifest_grants)) = parse_manifest(src) else {
        findings.missing.push(format!(
            "{name}: not loadable as an agentplane manifest — the runtime would refuse it, \
             so its grants cannot be checked"
        ));
        return 0;
    };

    let count = manifest_grants.len();
    for grant in manifest_grants {
        let key = format!("{}/{}", grant.server, grant.tool);
        // agentplane's ToolId refuses `-` in a server component (hyphens
        // are reserved so the model-facing wire rendering stays injective),
        // so a hyphenated service directory would be granted with an
        // underscore. The inventory is keyed by directory name;
        // fall back to the hyphen spelling before calling a grant missing.
        let dir_key = format!("{}/{}", grant.server.replace('_', "-"), grant.tool);
        let Some(read_only) = tools.get(&key).or_else(|| tools.get(&dir_key)) else {
            findings
                .missing
                .push(format!("{name}: tool://{key} — no MCP server declares it"));
            continue;
        };
        let mutating = !read_only;
        let expected = if *read_only {
            "read"
        } else {
            "act-with-approval"
        };
        if let Some(level) = grant.reviewed_authority.as_deref()
            && level != expected
        {
            findings.wrong.push(format!(
                "{name}: tool://{key} pins reviewed_authority {level:?}, expected {expected:?}"
            ));
        }
        if grant.mutates != mutating {
            findings.wrong.push(format!(
                "{name}: tool://{key} declares mutates: {}, but the server declares it {}",
                grant.mutates,
                if *read_only { "read-only" } else { "mutating" }
            ));
        }
        if mutating && !grant.requires_approval {
            findings.unapproved.push(format!(
                "{name}: tool://{key} changes the world and asks nobody"
            ));
        }
        if mutating && !planned {
            findings.unreachable.push(format!(
                "{name}: tool://{key} is mutating, but this agent is `tool-calling` — the \
                 call can never be dispatched (model-written arguments are untrusted, and \
                 the taint gate refuses them). Move the agent to `execution.kind: planned` \
                 or drop the grant."
            ));
        }
        if mutating && posture == Posture::Advisory {
            findings.beyond_posture.push(format!(
                "{name}: tool://{key} is mutating, and the recorded posture is advisory — the \
                 AI Act Annex III position rests on no grant reaching a mutating tool \
                 ({DETERMINATION}#{DETERMINATION_SECTION}). Record the Annex III \
                 classification there and change `POSTURE` with it before granting one."
            ));
        }
    }
    count
}

/// The two facts this check reads out of a specialist manifest.
///
/// Parsed as YAML rather than scanned line by line, because both facts are
/// **structural**: `kind` decides whether a mutating grant is dispatchable at
/// all, and `mutates` / `requires_approval` belong to one grant each. A scanner
/// reads `kind: planned` wherever it appears — including inside a block-scalar
/// prompt — and attributes a `mutates:` line to whichever `- ref:` it saw last,
/// whatever the nesting. Either way a `tool-calling` agent can read as `planned`
/// and pass with a grant the runtime's taint gate will always refuse, which is
/// exactly the drift this check exists to catch.
///
/// Only the fields the check uses are named; everything else in the manifest is
/// ignored, so a manifest gaining a field does not break the parse.
#[derive(serde::Deserialize)]
struct Manifest {
    #[serde(default)]
    spec: Spec,
}

#[derive(serde::Deserialize, Default)]
struct Spec {
    #[serde(default)]
    execution: Execution,
    #[serde(default)]
    tools: Vec<ToolGrant>,
}

#[derive(serde::Deserialize, Default)]
struct Execution {
    /// `planned` or `tool-calling`.
    #[serde(default)]
    kind: String,
}

#[derive(serde::Deserialize)]
struct ToolGrant {
    #[serde(rename = "ref")]
    reference: String,
    // Agentplane treats an unspecified grant as mutating.
    #[serde(default = "default_mutates")]
    mutates: bool,
    reviewed_authority: Option<String>,
    #[serde(default)]
    requires_approval: bool,
}

fn default_mutates() -> bool {
    true
}

/// One `tool://server/tool` grant, resolved.
struct Grant {
    server: String,
    tool: String,
    mutates: bool,
    reviewed_authority: Option<String>,
    requires_approval: bool,
}

/// A manifest's execution kind and its tool grants.
///
/// A file that does not parse yields `None`: `agentplane` would refuse to load
/// it, so there is nothing here to check and passing it silently would be the
/// worse answer.
fn parse_manifest(src: &str) -> Option<(bool, Vec<Grant>)> {
    let manifest: Manifest = serde_saphyr::from_str(src).ok()?;
    let planned = manifest.spec.execution.kind == "planned";
    let grants = manifest
        .spec
        .tools
        .into_iter()
        .filter_map(|g| {
            let rest = g.reference.strip_prefix("tool://")?;
            let (server, tool) = rest.split_once('/')?;
            Some(Grant {
                server: server.to_owned(),
                tool: tool.to_owned(),
                mutates: g.mutates,
                reviewed_authority: g.reviewed_authority,
                requires_approval: g.requires_approval,
            })
        })
        .collect();
    Some((planned, grants))
}

/// Check the integrated role set, including tools outside the advisory manifests.
#[must_use = "unverified tools must fail the grant check"]
fn check_contracts(
    root: &Path,
    tools: &BTreeMap<String, bool>,
) -> Result<(), Box<dyn std::error::Error>> {
    let services: BTreeSet<_> = tools
        .keys()
        .filter_map(|key| key.split_once('/').map(|(svc, _)| svc))
        .collect();
    let mut served = BTreeSet::new();
    let mut twins = 0;
    for service in services {
        let dir = root.join("services").join(service);
        let snapshot: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(dir.join("mcp.snapshot.json"))?)?;
        let document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("openapi.json"))?)?;
        let mut levels = BTreeMap::new();
        for entry in &snapshot {
            let name = entry["name"]
                .as_str()
                .ok_or_else(|| format!("{service}: tool without a name"))?;
            let key = format!("{service}/{name}");
            let read = tools
                .get(&key)
                .ok_or_else(|| format!("{key}: absent from router inventory"))?;
            let level = if *read { "read" } else { "act-with-approval" };
            if !(entry["_meta"]["x-mcp"]["level"] == level
                && entry["annotations"]["readOnlyHint"] == *read)
            {
                return Err(format!("{key}: snapshot disagrees with routed authority").into());
            }
            if !served.insert(key) {
                return Err(format!("{service}: duplicate tool {name}").into());
            }
            levels.insert(name, level);
        }
        twins += check_twins(service, &document, &levels)?;
    }
    for key in tools.keys() {
        if !served.contains(key) {
            return Err(format!("{key}: missing integrated tool snapshot").into());
        }
    }
    println!(
        "check-tool-grants: {} served tools, {twins} OpenAPI twins checked",
        served.len()
    );
    Ok(())
}

#[must_use = "inconsistent operation authority must fail the grant check"]
fn check_twins(
    service: &str,
    doc: &serde_json::Value,
    levels: &BTreeMap<&str, &str>,
) -> Result<usize, Box<dyn std::error::Error>> {
    let mut seen = BTreeSet::new();
    for (path, item) in doc["paths"]
        .as_object()
        .ok_or_else(|| format!("{service}: missing paths"))?
    {
        for method in [
            "get", "post", "put", "patch", "delete", "head", "options", "trace",
        ] {
            let operation = &item[method];
            let Some(meta) = operation.get("x-mcp") else {
                if let Some(id) = operation["operationId"].as_str() {
                    if levels.contains_key(id) {
                        return Err(
                            format!("{service}: {method} {path} needs x-mcp for {id}").into()
                        );
                    }
                }
                continue;
            };
            let name = meta["tool"]
                .as_str()
                .ok_or_else(|| format!("{service}: missing MCP name on {path}"))?;
            // A manual read may POST sensitive criteria to keep them out of URLs.
            let level = if method == "get"
                || (method == "post" && meta["manual"] == true && meta["level"] == "read")
            {
                "read"
            } else {
                "act-with-approval"
            };
            if !(levels.get(name) == Some(&level) && meta["level"] == level) {
                return Err(format!("{service}: {method} {path} disagrees with {name}").into());
            }
            if !seen.insert(name) {
                return Err(format!("{service}: duplicate REST twin for {name}").into());
            }
        }
    }
    Ok(seen.len())
}

/// `server/tool` → whether the server declares it read-only.
///
/// Read from the `#[tool(...)]` attributes themselves rather than from a
/// generated inventory: a checked-in inventory is a third statement of the same
/// fact, and it would go stale between regenerations.
fn mcp_tools(workspace_root: &Path) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    let services = workspace_root.join("services");
    let Ok(entries) = std::fs::read_dir(&services) else {
        return out;
    };
    for entry in entries.flatten() {
        let service = entry.file_name().to_string_lossy().into_owned();
        let sources = server_sources(&entry.path());
        if sources
            .iter()
            .any(|(_, src)| src.contains("mcp::read_tools::register("))
        {
            let path = entry.path().join("openapi.json");
            let doc: serde_json::Value = serde_json::from_slice(
                &std::fs::read(&path)
                    .expect("generated reads require a committed OpenAPI document"),
            )
            .expect("valid service OpenAPI");
            for item in doc["paths"].as_object().expect("OpenAPI paths").values() {
                if item.pointer("/get/x-mcp/manual") == Some(&serde_json::Value::Bool(true)) {
                    continue;
                }
                if let Some(name) = item
                    .pointer("/get/x-mcp/tool")
                    .and_then(serde_json::Value::as_str)
                {
                    assert_eq!(
                        item.pointer("/get/x-mcp/level")
                            .and_then(serde_json::Value::as_str),
                        Some("read")
                    );
                    out.insert(format!("{service}/{name}"), true);
                }
            }
        }
        for (path, src) in sources {
            // A `#[tool(…)]` outside the `#[tool_router]` impl is unreachable:
            // `rmcp` builds the router from that block alone, so the tool is
            // absent from `list_tools` and refused by `call_tool` while a
            // manifest granting it still looks satisfied. Fail here rather than
            // certify a surface no client can call.
            let ToolDeclarations { routed, misplaced } = declarations(&src);
            assert!(
                misplaced.is_empty(),
                "{}: {} declared `#[tool(…)]` outside the `#[tool_router]` impl — \
                 rmcp never registers those, so `list_tools` omits them and \
                 `call_tool` rejects them: {}",
                path.display(),
                misplaced.len(),
                misplaced.join(", "),
            );
            for (tool, read_only) in routed {
                out.insert(format!("{service}/{tool}"), read_only);
            }
        }
    }
    out
}

/// Where agentd declares the tools it serves itself, `tool://agentd/…`.
const IN_PROCESS: &str = "services/agentd/src/plane/quellen.rs";

/// agentd's compiled-in tools, from their `Werkzeug { name, read_only }`
/// declarations — the server's own statement, as `read_only_hint` is for a
/// service.
fn in_process_tools(workspace_root: &Path) -> BTreeMap<String, bool> {
    let src = std::fs::read_to_string(workspace_root.join(IN_PROCESS)).unwrap_or_default();
    in_process_tools_in(&src)
}

fn in_process_tools_in(src: &str) -> BTreeMap<String, bool> {
    let re = regex::Regex::new(r#"Werkzeug\s*\{\s*name:\s*"(\w+)",\s*read_only:\s*(true|false)"#)
        .expect("werkzeug");
    re.captures_iter(src)
        .map(|c| (format!("agentd/{}", &c[1]), &c[2] == "true"))
        .collect()
}

/// Include a module router only when the server mounts it, regardless of filename.
fn server_sources(service_dir: &Path) -> Vec<(std::path::PathBuf, String)> {
    let mut out = Vec::new();
    for tail in ["src/mcp_server.rs", "src/api/mcp_server.rs"] {
        let path = service_dir.join(tail);
        if let Ok(src) = std::fs::read_to_string(&path) {
            out.push((path, src));
        }
    }
    if out.is_empty() {
        return out;
    }
    let server: String = out.iter().map(|(_, s)| s.as_str()).collect();
    let mut sources = Vec::new();
    crate::check_workflow_purity::walk_rs(&service_dir.join("src"), &mut sources);
    let mut extra: Vec<_> = sources
        .into_iter()
        .filter(|path| !out.iter().any(|(main, _)| main == path))
        .filter_map(|p| std::fs::read_to_string(&p).ok().map(|src| (p, src)))
        .filter(|(_, src)| {
            declared_routers(src)
                .iter()
                .any(|name| server.contains(&format!("Self::{name}()")))
        })
        .collect();
    extra.sort();
    out.extend(extra);
    out
}

/// The router names a module declares with `#[tool_router(router = …)]` or
/// `#[prompt_router(router = "…")]`.
fn declared_routers(src: &str) -> Vec<String> {
    src.lines()
        .map(str::trim_start)
        .filter_map(|line| line.strip_prefix("#["))
        .map(|line| line.strip_prefix("rmcp::").unwrap_or(line))
        .filter(|line| line.starts_with("tool_router(") || line.starts_with("prompt_router("))
        .filter_map(|l| {
            let rest = &l[l.find("router =")? + "router =".len()..];
            let name: String = rest
                .trim_start()
                .trim_start_matches('"')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            (!name.is_empty()).then_some(name)
        })
        .collect()
}

/// How many MCP **prompts** each service publishes.
///
/// A context grant is not a tool grant, so `check-tool-grants` would not
/// naturally count these — but they are the other half of what a specialist is
/// given, they are stated in 26 manifest comments and across the docs, and
/// nothing else regenerates the figure.
fn prompts_per_service(workspace_root: &Path) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    let services = workspace_root.join("services");
    let Ok(entries) = std::fs::read_dir(&services) else {
        return out;
    };
    for entry in entries.flatten() {
        let here: usize = server_sources(&entry.path())
            .iter()
            .map(|(_, src)| src.matches("#[prompt(").count())
            .sum();
        if here > 0 {
            out.insert(entry.file_name().to_string_lossy().into_owned(), here);
        }
    }
    out
}

/// Every `tool://` grant across the specialist manifests.
///
/// Counted from the files rather than passed in from the caller's own loop, so
/// the documented figure and the checked figure come from one reading of the
/// same directory.
fn grant_count(workspace_root: &Path) -> usize {
    let dir = workspace_root.join("services/agentd/agents");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .map(|src| parse_manifest(&src).map_or(0, |(_, grants)| grants.len()))
        .sum()
}

/// `1 prompt`, `6 prompts` — the README card's spelling of a prompt count.
fn prompt_phrase(n: usize) -> String {
    if n == 1 {
        "1 prompt".to_owned()
    } else {
        format!("{n} prompts")
    }
}

/// How many MCP tools and prompts each individual service exposes, as its own
/// docs state it.
///
/// A service's tool count is the first thing an integrator reads about it, and
/// it appears in as many as five places per service — the README's service
/// table, the landing diagram, the service page, its own README and the Copilot
/// instructions — none of which is generated. The platform total does not catch
/// these: adding a tool to one service while removing one from another leaves it
/// unmoved, so every per-service figure can be wrong with the headline right.
///
/// One entry per sentence that states a number, spelled as it is written there,
/// so a mismatch names the file and the phrase. A service whose docs state no
/// count has no entry and needs none.
fn per_service_claims(
    tools: &BTreeMap<String, bool>,
    prompts: &BTreeMap<String, usize>,
) -> Vec<(&'static str, String)> {
    let t = |service: &str| {
        tools
            .keys()
            .filter(|id| id.split('/').next() == Some(service))
            .count()
    };
    let p = |service: &str| prompts.get(service).copied().unwrap_or(0);

    let (accountingd, billingd, edmd, einsd) =
        (t("accountingd"), t("billingd"), t("edmd"), t("einsd"));
    let (invoicd, makod, marktd) = (t("invoicd"), t("makod"), t("marktd"));
    let (netzbilanzd, processd) = (t("netzbilanzd"), t("processd"));
    let (productd, vertragd) = (t("productd"), t("vertragd"));

    let (p_edmd, p_einsd) = (p("edmd"), p("einsd"));
    let (p_productd, p_vertragd) = (p("productd"), p("vertragd"));

    vec![
        // ── README service table ──
        //
        // The table is a one-line index, so each claim is pinned by the row's
        // own wording rather than by a bare count: `· 7 MCP tools` alone would
        // match any row whose service happens to expose seven.
        (
            "README.md",
            format!("REMADV/COMDIS lifecycle · {invoicd} MCP tools"),
        ),
        (
            "README.md",
            format!("issues the INVOIC · {netzbilanzd} MCP tools"),
        ),
        (
            "README.md",
            format!("Ablesesteuerung, tiered store · {edmd} MCP tools"),
        ),
        (
            "README.md",
            format!("EPEX and BEHG price series · {productd} MCP tools"),
        ),
        (
            "README.md",
            format!("Kunde on one side · {vertragd} MCP tools"),
        ),
        (
            "README.md",
            format!("EEG/KWKG settlement · {einsd} MCP tools + {p_einsd} prompts"),
        ),
        (
            "README.md",
            format!("EN 16931, Abschlagspläne · {billingd} MCP tools"),
        ),
        // ── Landing diagrams ──
        (
            "site/content/docs/architecture/_index.md",
            format!("PEPPOL UBL<br/>{billingd} MCP tools"),
        ),
        (
            "site/content/docs/services/_index.md",
            format!("OIDC→MaLo · {vertragd} MCP tools"),
        ),
        // ── Service index table ──
        (
            "site/content/docs/services/_index.md",
            format!("{netzbilanzd}-tool MCP serve"),
        ),
        (
            "site/content/docs/services/_index.md",
            format!("{edmd}-tool MCP serve"),
        ),
        (
            "site/content/docs/services/_index.md",
            format!("{einsd}-tool MCP serve"),
        ),
        // ── Service pages ──
        (
            "site/content/docs/services/makod.md",
            format!("`makod` ships **{makod} MCP tools**"),
        ),
        (
            "site/content/docs/services/einsd.md",
            format!("**{einsd} tools:**"),
        ),
        (
            "site/content/docs/services/einsd.md",
            format!("**{p_einsd} prompts:**"),
        ),
        (
            "site/content/docs/services/accountingd.md",
            format!("`accountingd` exposes **{accountingd} tools** at `/mcp`"),
        ),
        (
            "site/content/docs/services/marktd.md",
            format!("**Tools ({marktd})**, every one a read"),
        ),
        (
            "site/content/docs/services/productd.md",
            format!("**{productd} read-only tools** and **{p_productd} prompts**."),
        ),
        (
            "site/content/docs/services/vertragd.md",
            format!("{vertragd} read-only tools and {p_vertragd} prompts at `/mcp`"),
        ),
        // ── Service READMEs ──
        //
        // Every service README opens with the same card, whose MCP row is
        // spelled one way, so one format pins all eleven servers.
        (
            "services/accountingd/README.md",
            format!(
                "| **MCP** | {accountingd} tools, {} at `/mcp` |",
                prompt_phrase(p("accountingd"))
            ),
        ),
        (
            "services/billingd/README.md",
            format!(
                "| **MCP** | {billingd} tools, {} at `/mcp` |",
                prompt_phrase(p("billingd"))
            ),
        ),
        (
            "services/edmd/README.md",
            format!(
                "| **MCP** | {edmd} tools, {} at `/mcp` |",
                prompt_phrase(p("edmd"))
            ),
        ),
        (
            "services/einsd/README.md",
            format!(
                "| **MCP** | {einsd} tools, {} at `/mcp` |",
                prompt_phrase(p("einsd"))
            ),
        ),
        (
            "services/invoicd/README.md",
            format!(
                "| **MCP** | {invoicd} tools, {} at `/mcp` |",
                prompt_phrase(p("invoicd"))
            ),
        ),
        (
            "services/makod/README.md",
            format!(
                "| **MCP** | {makod} tools, {} at `/mcp` |",
                prompt_phrase(p("makod"))
            ),
        ),
        (
            "services/marktd/README.md",
            format!(
                "| **MCP** | {marktd} tools, {} at `/mcp` |",
                prompt_phrase(p("marktd"))
            ),
        ),
        (
            "services/netzbilanzd/README.md",
            format!(
                "| **MCP** | {netzbilanzd} tools, {} at `/mcp` |",
                prompt_phrase(p("netzbilanzd"))
            ),
        ),
        (
            "services/processd/README.md",
            format!(
                "| **MCP** | {processd} tools, {} at `/mcp` |",
                prompt_phrase(p("processd"))
            ),
        ),
        (
            "services/productd/README.md",
            format!(
                "| **MCP** | {productd} tools, {} at `/mcp` |",
                prompt_phrase(p("productd"))
            ),
        ),
        (
            "services/vertragd/README.md",
            format!(
                "| **MCP** | {vertragd} tools, {} at `/mcp` |",
                prompt_phrase(p("vertragd"))
            ),
        ),
        // ── Copilot instructions ──
        // ── Concept docs ──
        ("concepts/EDMD.md", format!("MCP server ({edmd} tools)")),
        (
            "concepts/EDMD.md",
            format!("exposes **{edmd} tools** and {p_edmd} prompts"),
        ),
    ]
}

/// The documented size of the agent surface, checked against the source.
///
/// `README.md`, the landing page and `concepts/MARKET_LANDSCAPE.md` each state
/// how many services expose an MCP server and how many tools they add up to.
/// Those are the numbers a reader uses to decide whether the platform is worth
/// looking at, and nothing regenerates them — an unguarded count drifts the
/// moment a service gains or loses a server.
///
/// Checked here rather than in a command of its own because this file already
/// walks every `#[tool(...)]` in the workspace; a second walker would be a
/// second definition of "an MCP tool" waiting to disagree with this one.
fn inventory_matches_the_docs(workspace_root: &Path, tools: &BTreeMap<String, bool>) -> bool {
    let services: BTreeSet<&str> = tools.keys().filter_map(|id| id.split('/').next()).collect();
    let total = tools.len();
    let serving = services.len();
    let all_services = std::fs::read_dir(workspace_root.join("services"))
        .map(|e| e.flatten().filter(|e| e.path().is_dir()).count())
        .unwrap_or(0);
    let agents = specialist_count(workspace_root);
    let grants = grant_count(workspace_root);
    let per_service_prompts = prompts_per_service(workspace_root);
    let prompts: usize = per_service_prompts.values().sum();
    let prompt_servers = per_service_prompts.len();

    // One phrase per place, spelled as it is written there, so a mismatch names
    // the file and the sentence rather than a number to hunt for. The list is
    // long because the number genuinely appears in that many places, and that is
    // the argument for the check rather than against it.
    //
    // **Totals only.** `26 advisory specialists`, `14 specialists` with triage
    // rules and `21 specialists` are real numbers about parts of the set; they
    // move for different reasons and are not covered here.
    //
    // The *per-service* counts are covered, though — see [`per_service_claims`].
    // A total cannot stand in for them: adding a tool to one service and removing
    // one from another leaves it unmoved.
    let mut claims: Vec<(&str, String)> = vec![
        // ── How many MCP tools the platform exposes ──
        (
            "README.md",
            format!(
                "{serving} of the {all_services} services expose an MCP server — **{total} tools**"
            ),
        ),
        (
            "site/templates/index.html",
            format!("agent plane over the platform's {total} MCP tools"),
        ),
        (
            "site/content/docs/services/agentd.md",
            format!("MCP Tools — {serving} services, {total} tools"),
        ),
        (
            "concepts/MARKET_LANDSCAPE.md",
            format!(
                "over the {total} MCP tools the other services expose ({serving} of {all_services})"
            ),
        ),
        // ── How many tools the specialists are actually granted ──
        //
        // The number that says whether least privilege is real. It went from
        // 904 (every specialist holding the whole read surface of every server
        // it touched) to a set each procedure names, and a figure that drifts
        // back up unnoticed is how the old shape returns.
        (
            "services/agentd/README.md",
            format!("{grants} grants across {agents} manifests"),
        ),
        (
            "services/agentd/policy/agentd.cedar",
            format!("// {grants} granted tools one by one."),
        ),
        (
            "site/content/docs/services/agentd.md",
            format!("{grants} grants across {agents} manifests"),
        ),
        (
            "concepts/AGENTD.md",
            format!("{grants} grants across {agents} manifests"),
        ),
        (
            "concepts/AIFIRST.md",
            format!("{grants} grants across {agents} manifests"),
        ),
        (
            "concepts/AIFIRST.md",
            format!("{serving} services, {total} tools"),
        ),
        // ── How many step-by-step prompts a specialist may be granted ──
        (
            "services/agentd/README.md",
            format!("publish {prompts} step-by-step prompts across {prompt_servers} servers"),
        ),
        (
            "services/agentd/agents/mako-agent.yaml",
            format!("publish {prompts} step-by-step prompts across {prompt_servers} servers"),
        ),
        (
            "site/content/docs/services/agentd.md",
            format!("publish {prompts} step-by-step prompts across {prompt_servers} servers"),
        ),
        // ── How many specialists agentd ships ──
        //
        // `agentd`'s own suite asserts this count too, which fails when a
        // manifest is added — but that only forces somebody to edit the assert.
        // Nothing made them edit the twelve sentences that also state it.
        (
            "README.md",
            format!("governed consumer: {agents} specialists"),
        ),
        ("README.md", format!("agentd<br/>{agents} specialists")),
        ("README.md", format!("agent plane — {agents} specialists")),
        (
            "site/templates/index.html",
            format!("Its {agents} declarative specialists"),
        ),
        (
            "site/content/docs/services/agentd.md",
            format!("operator guide: {agents} specialist manifests"),
        ),
        (
            "site/content/docs/services/agentd.md",
            format!("All {agents} specialists declare"),
        ),
        (
            "site/content/docs/services/agentd.md",
            format!("MANIFEST[\"{agents} manifests"),
        ),
        (
            "site/content/docs/services/agentd.md",
            format!("one of the {agents} manifests"),
        ),
        (
            "services/agentd/README.md",
            format!("| {agents} manifests in"),
        ),
        (
            "services/agentd/README.md",
            format!("All {agents} specialists declare"),
        ),
    ];
    claims.extend(per_service_claims(tools, &per_service_prompts));

    // A claim splits by whether its file is in the repository. A tracked file
    // that cannot be read is a *finding*: the claim it carries then checks
    // nothing, silently, for as long as the path stays wrong — a renamed page
    // retires its own guard. An untracked one is normally absent, so it is
    // skipped — but announced, because a claim skipped in silence reads exactly
    // like a claim that passed.
    let (optional, required): (Vec<_>, Vec<_>) =
        claims.into_iter().partition(|(file, _)| is_untracked(file));

    let mut stale = Vec::new();
    let mut skipped_files: Vec<&str> = Vec::new();
    let mut skipped_claims = 0usize;
    for (file, expected) in &required {
        match std::fs::read_to_string(workspace_root.join(file)) {
            Ok(src) if src.contains(expected.as_str()) => {}
            Ok(_) => stale.push(format!("{file}: expected to contain \"{expected}\"")),
            Err(e) => stale.push(format!(
                "{file}: cannot be read ({e}) — the claim \"{expected}\" is checked by nothing"
            )),
        }
    }
    for (file, expected) in &optional {
        match std::fs::read_to_string(workspace_root.join(file)) {
            Ok(src) if src.contains(expected.as_str()) => {}
            Ok(_) => stale.push(format!("{file}: expected to contain \"{expected}\"")),
            Err(_) => {
                skipped_claims += 1;
                skipped_files.push(*file);
            }
        }
    }
    if skipped_claims > 0 {
        skipped_files.sort_unstable();
        skipped_files.dedup();
        println!(
            "check-tool-grants: {skipped_claims} documented claim(s) not checked — \
             {} file(s) absent from this checkout: {}",
            skipped_files.len(),
            skipped_files.join(", ")
        );
    }

    if stale.is_empty() {
        println!(
            "check-tool-grants: {total} MCP tools across {serving} of {all_services} services, \
             {agents} specialists holding {grants} grants, {prompts} MCP prompts across \
             {prompt_servers} servers, as documented"
        );
        return true;
    }
    eprintln!(
        "check-tool-grants: the documented size of the agent surface no longer matches the \
         source. {total} tools across {serving} of {all_services} services, and {agents} \
         specialists, are declared.\n  {}",
        stale.join("\n  ")
    );
    false
}

/// Whether a documented claim lives in a file the repository does not track.
///
/// Only these may go unchecked when the file is missing. Everything else is in
/// git, so a read error means the path is wrong — and a claim behind a wrong
/// path passes forever.
fn is_untracked(file: &str) -> bool {
    file.starts_with("concepts/")
}

/// How many specialists this workspace ships, counted from the manifests.
///
/// The directory rather than the embedded `manifests![]` list, because an
/// `agentd` test already pins those two to each other — so counting either one
/// here answers the same question, and the directory needs no Rust to read.
/// Role-scoped builds compile fewer, but the manifests on disk are not
/// role-gated and the docs describe the default build.
fn specialist_count(workspace_root: &Path) -> usize {
    std::fs::read_dir(workspace_root.join("services/agentd/agents"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().extension().is_some_and(|ext| ext == "yaml"))
                .count()
        })
        .unwrap_or(0)
}

/// rmcp registers methods on a tool router. A similarly named prompt impl
/// or an example in a description cannot grant access.
#[derive(Default)]
struct ToolDeclarations {
    routed: Vec<(String, bool)>,
    misplaced: Vec<String>,
}

fn is_rmcp(attr: &syn::Attribute, name: &str) -> bool {
    let path = attr.path();
    path.is_ident(name)
        || (path.segments.len() == 2
            && path.segments[0].ident == "rmcp"
            && path.segments[1].ident == name)
}

fn declarations(src: &str) -> ToolDeclarations {
    let file = syn::parse_file(src).expect("parse the MCP server");
    let mut out = ToolDeclarations::default();
    for item in file.items {
        let syn::Item::Impl(block) = item else {
            continue;
        };
        let routed = block.attrs.iter().any(|a| is_rmcp(a, "tool_router"));
        for member in block.items {
            let syn::ImplItem::Fn(method) = member else {
                continue;
            };
            for attr in method.attrs.iter().filter(|a| is_rmcp(a, "tool")) {
                let tool = tool_declaration(attr, method.sig.ident.to_string());
                if routed {
                    out.routed.push(tool);
                } else {
                    out.misplaced.push(tool.0);
                }
            }
        }
    }
    out
}

fn tool_declaration(attr: &syn::Attribute, mut name: String) -> (String, bool) {
    use syn::{Expr, Lit, Meta, Token, punctuated::Punctuated};
    let fields = Punctuated::<Meta, Token![,]>::parse_terminated;
    let mut read = false;
    let mut advisory = false;
    for field in attr.parse_args_with(fields).expect("parse #[tool]") {
        match field {
            Meta::NameValue(pair) if pair.path.is_ident("name") => {
                if let Expr::Lit(literal) = pair.value
                    && let Lit::Str(value) = literal.lit
                {
                    name = value.value();
                }
            }
            Meta::NameValue(pair) if pair.path.is_ident("meta") => {
                if let Expr::Call(call) = pair.value
                    && call.args.is_empty()
                    && let Expr::Path(path) = *call.func
                {
                    advisory = path.path.segments.iter().map(|s| &s.ident).eq([
                        "mako_service",
                        "mcp",
                        "read_meta",
                    ]);
                }
            }
            Meta::List(list) if list.path.is_ident("annotations") => {
                for annotation in list
                    .parse_args_with(fields)
                    .expect("parse tool annotations")
                {
                    if let Meta::NameValue(pair) = annotation
                        && pair.path.is_ident("read_only_hint")
                        && let Expr::Lit(literal) = pair.value
                        && let Lit::Bool(value) = literal.lit
                    {
                        read = value.value;
                    }
                }
            }
            _ => {}
        }
    }
    (name, read && advisory)
}

#[cfg(test)]
mod tests {
    use super::is_untracked;

    /// A module router is read by the name it declares, in both attribute
    /// spellings rmcp accepts, so a composed server's tools are counted.
    #[test]
    fn qualified_rmcp_attributes_count_toward_the_served_surface() {
        let src = "#[rmcp::tool_router(router = decision_probe_tool_router)] impl H {
            #[rmcp::tool(meta = mako_service::mcp::read_meta(), annotations(read_only_hint=true))]
            fn rehearse_decision() {}
        }";
        assert_eq!(super::declared_routers(src), ["decision_probe_tool_router"]);
        assert_eq!(
            super::declarations(src).routed,
            [("rehearse_decision".into(), true)]
        );
    }

    #[test]
    fn a_module_router_is_found_by_its_declared_name() {
        let src = "#[tool_router(router = obs_tool_router, vis = \"pub(crate)\")]\n\
                   impl H {}\n\
                   #[prompt_router(router = \"obs_prompt_router\", vis = \"pub(crate)\")]\n\
                   impl H {}\n";
        assert_eq!(
            super::declared_routers(src),
            vec!["obs_tool_router".to_owned(), "obs_prompt_router".to_owned()]
        );
        assert!(super::declared_routers("#[tool_router]\nimpl H {}\n").is_empty());
    }

    /// agentd's compiled-in tools are read from their declarations, with the
    /// read-only flag as declared — the fact a grant's `mutates` must match.
    #[test]
    fn rest_twins_cannot_change_tool_authority() {
        use super::{BTreeMap, check_twins};
        let levels = BTreeMap::from([("book", "act-with-approval")]);
        let mut doc = serde_json::json!({"paths":{"/book":{"post":{"operationId":"book"}}}});
        assert!(check_twins("svc", &doc, &levels).is_err());
        doc["paths"]["/book"]["post"]["x-mcp"] = serde_json::json!({"tool":"book","level":"read"});
        assert!(check_twins("svc", &doc, &levels).is_err());
        doc["paths"]["/book"]["post"]["x-mcp"]["level"] = "act-with-approval".into();
        assert_eq!(check_twins("svc", &doc, &levels).unwrap(), 1);
    }

    #[test]
    fn agentds_own_tools_are_read_from_their_declarations() {
        let src = "pub const WERKZEUGE: &[Werkzeug] = &[\n\
                   Werkzeug {\n name: \"quote_source\",\n read_only: true,\n },\n\
                   Werkzeug { name: \"write_x\", read_only: false },\n];\n";
        assert_eq!(
            super::in_process_tools_in(src),
            std::collections::BTreeMap::from([
                ("agentd/quote_source".to_owned(), true),
                ("agentd/write_x".to_owned(), false),
            ])
        );
    }

    /// Tools in a module router count, and one outside it is still refused.
    #[test]
    fn a_hint_alone_cannot_authorize_an_advisory_tool() {
        let src = "#[tool(annotations(read_only_hint = true))] fn hint() {}
                   #[tool(meta = mako_service::mcp::read_meta())] fn level() {}
                   #[tool(meta = mako_service::mcp::read_meta(), annotations(read_only_hint=true))] fn both() {}
#[tool(description=\"meta = mako_service::mcp::read_meta()\", annotations(read_only_hint=true))] fn prose() {}";
        assert_eq!(
            super::declarations(&format!("#[tool_router] impl H {{ {src} }}")).routed,
            [
                ("hint".into(), false),
                ("level".into(), false),
                ("both".into(), true),
                ("prose".into(), false)
            ]
        );
    }

    #[test]
    fn a_module_routers_tools_are_scoped_to_its_impl() {
        let src = "#[tool_router(router = obs_tool_router)]\n\
                   impl H {\n\
                   #[tool(description = \"x\", annotations(read_only_hint = true))]\n\
                   async fn get_x(&self) {}\n\
                   }\n\
                   #[prompt_router(router = \"p\")]\n\
                   impl H {\n\
                   #[tool(description = \"y\", annotations(read_only_hint = true))]\n\
                   async fn get_y(&self) {}\n\
                   }\n";
        let names: Vec<String> = super::declarations(src)
            .routed
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, vec!["get_x".to_owned()]);
        assert_eq!(super::declarations(src).misplaced, vec!["get_y".to_owned()]);
    }

    /// One manifest, checked against a fixture inventory: `einsd/set_x`
    /// mutates, `einsd/get_x` is read-only. Nothing here reads the real
    /// manifests, so the documented grant counts are untouched.
    fn findings_for(manifest: &str, posture: super::Posture) -> Vec<String> {
        let tools = std::collections::BTreeMap::from([
            ("einsd/set_x".to_owned(), false),
            ("einsd/get_x".to_owned(), true),
        ]);
        let mut findings = super::Findings::default();
        super::check_manifest(&mut findings, "fixture.yaml", manifest, &tools, posture);
        findings.lines().cloned().collect()
    }

    fn planned_granting(tool: &str, mutates: bool) -> String {
        format!(
            "spec:\n  execution:\n    kind: planned\n  tools:\n    - ref: tool://einsd/{tool}\n      \
             mutates: {mutates}\n      requires_approval: true\n"
        )
    }

    /// The posture the gate enforces is the one the determination records.
    #[test]
    fn the_recorded_posture_is_advisory() {
        assert_eq!(super::POSTURE, super::Posture::Advisory);
    }

    /// An approved mutating grant on a `planned` agent meets every other rule,
    /// so only the posture refuses it — and the refusal names the page that
    /// records the classification.
    #[test]
    fn an_approved_planned_mutating_grant_is_refused_while_advisory() {
        let manifest = planned_granting("set_x", true);
        assert!(
            findings_for(&manifest, super::Posture::Dispatching).is_empty(),
            "the fixture must satisfy every rule but the posture"
        );
        let refused = findings_for(&manifest, super::Posture::Advisory);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(
            refused[0].contains(super::DETERMINATION) && refused[0].contains("Annex III"),
            "{}",
            refused[0]
        );
    }

    /// The posture rule reads the server's annotation, not the manifest's
    /// flag: a grant that calls a mutating tool read-only is refused for both.
    #[test]
    fn a_mutating_tool_declared_read_only_is_refused_while_advisory() {
        let refused = findings_for(&planned_granting("set_x", false), super::Posture::Advisory);
        assert!(
            refused.iter().any(|f| f.contains(super::DETERMINATION)),
            "{refused:?}"
        );
        assert!(
            refused
                .iter()
                .any(|f| f.contains("declares mutates: false")),
            "{refused:?}"
        );
    }

    #[test]
    fn discovery_pins_and_implicit_mutation_match_agentplane() {
        let read = planned_granting("get_x", false);
        let check = |manifest: &str| findings_for(manifest, super::Posture::Advisory);
        assert!(check(&format!("{read}      reviewed_authority: read\n")).is_empty());
        let mismatch = check(&format!(
            "{read}      reviewed_authority: act-with-approval\n"
        ));
        assert!(mismatch.iter().any(|f| f.contains("reviewed_authority")));
        let implicit = check(&read.replace("      mutates: false\n", ""));
        assert!(
            implicit
                .iter()
                .any(|f| f.contains("declares mutates: true"))
        );
    }

    /// A grant to a read-only tool is what the advisory posture admits.
    #[test]
    fn a_read_only_grant_passes_while_advisory() {
        let manifest = "spec:\n  execution:\n    kind: tool-calling\n  tools:\n    \
                        - ref: tool://einsd/get_x\n      mutates: false\n";
        assert!(findings_for(manifest, super::Posture::Advisory).is_empty());
    }

    /// The page a refusal names exists and carries the section it links to.
    #[test]
    fn the_determination_a_refusal_names_exists() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let page = std::fs::read_to_string(root.join(super::DETERMINATION))
            .expect("the determination page is tracked");
        assert!(
            page.contains("### The agent plane is advisory"),
            "{} no longer carries #{}",
            super::DETERMINATION,
            super::DETERMINATION_SECTION
        );
    }

    /// The split that decides whether a missing file fails the build.
    ///
    /// A tracked page that stops resolving takes its claim out of the check
    /// with nothing to show for it, which is how a renamed doc retires its own
    /// guard. Only the untracked tree may be missing.
    #[test]
    fn only_untracked_files_may_be_absent() {
        assert!(is_untracked("concepts/EDMD.md"));
        assert!(is_untracked("concepts/MARKET_LANDSCAPE.md"));
        for tracked in [
            "README.md",
            "site/templates/index.html",
            "site/content/docs/services/agentd.md",
            "services/agentd/README.md",
            "services/agentd/policy/agentd.cedar",
            ".github/copilot-instructions.md",
        ] {
            assert!(!is_untracked(tracked), "{tracked} is in git");
        }
    }
}
