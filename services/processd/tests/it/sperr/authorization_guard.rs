//! Guards on the Sperrauftrag queue's authentication and authorization surface.
//!
//! Source-level, because both defects they pin — a handler with no `Claims`
//! extractor, and one that authenticates without authorizing — are silent at
//! compile time and invisible until a request arrives.

use std::collections::BTreeSet;

const POLICY: &str = include_str!("../../../policies/processd.cedar");
const HANDLERS: &str = include_str!("../../../src/sperr/handlers.rs");
const MCP: &str = include_str!("../../../src/sperr/mcp.rs");
/// processd's per-tool action table, which gates the Sperrauftrag tools.
const MCP_SERVER: &str = include_str!("../../../src/mcp_server.rs");

/// The actions the Sperrauftrag queue owns in processd's shared policy.
fn is_sperr_action(action: &str) -> bool {
    action.ends_with("-sperr-order")
}

fn actions_used_in_code() -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut rest = HANDLERS;
    while let Some(idx) = rest.find(".check(") {
        rest = &rest[idx + ".check(".len()..];
        let Some(open) = rest.find('"') else { break };
        let after = &rest[open + 1..];
        let Some(close) = after.find('"') else { break };
        found.insert(after[..close].to_owned());
        rest = &after[close..];
    }
    found
}

fn actions_permitted_in_policy() -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut rest = POLICY;
    while let Some(idx) = rest.find("Action::\"") {
        rest = &rest[idx + "Action::\"".len()..];
        let Some(close) = rest.find('"') else { break };
        found.insert(rest[..close].to_owned());
        rest = &rest[close..];
    }
    found.retain(|a| is_sperr_action(a));
    found
}

#[test]
fn the_policy_parses() {
    mako_service::cedar::CedarEnforcer::from_policy_str(POLICY)
        .expect("processd.cedar must parse — the service refuses to start otherwise");
}

#[test]
fn the_policy_permits_every_action_the_code_checks() {
    let used = actions_used_in_code();
    assert!(!used.is_empty(), "the extractor found no actions");
    let missing: Vec<_> = used
        .difference(&actions_permitted_in_policy())
        .cloned()
        .collect();
    assert!(
        missing.is_empty(),
        "checked in code but named in no policy — Cedar is default-deny, so these \
         endpoints 403 for every caller: {missing:?}"
    );
}

#[test]
fn the_policy_grants_no_action_the_code_never_checks() {
    let used = actions_used_in_code();
    let dead: Vec<_> = actions_permitted_in_policy()
        .difference(&used)
        .cloned()
        .collect();
    assert!(
        dead.is_empty(),
        "granted by policy but checked nowhere — either an endpoint lost its guard \
         or the grant is dead: {dead:?}"
    );
}

fn handler_signatures() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = HANDLERS;
    while let Some(idx) = rest.find("\npub async fn ") {
        rest = &rest[idx + "\npub async fn ".len()..];
        let Some(paren) = rest.find('(') else { break };
        let name = rest[..paren].trim().to_owned();
        let Some(end) = rest.find(") ->") else { break };
        out.push((name, rest[paren..end].to_owned()));
        rest = &rest[end..];
    }
    out
}

/// Routes that legitimately carry no `Claims`, each with its reason.
fn unauthenticated_by_design(handler: &str) -> Option<&'static str> {
    match handler {
        "ingest" => Some(
            "not a route: processd's `POST /webhook` calls it after verifying the inbound \
             Standard Webhooks signature, and makod holds no bearer token for processd",
        ),
        _ => None,
    }
}

#[test]
fn every_handler_authenticates_and_authorizes() {
    let sigs = handler_signatures();
    assert!(
        sigs.len() >= 7,
        "the signature parser found only {} handlers — it has drifted and the guards \
         below are vacuous",
        sigs.len()
    );
    let mut offenders = Vec::new();
    for (name, sig) in sigs {
        if unauthenticated_by_design(&name).is_some() {
            continue;
        }
        if !sig.contains("Claims") {
            offenders.push(format!(
                "{name}: no Claims extractor — served without a token"
            ));
            continue;
        }
        let start = HANDLERS
            .find(&format!("\npub async fn {name}("))
            .expect("handler found by the parser must be findable");
        let tail = &HANDLERS[start + 1..];
        let end = tail.find("\npub async fn ").map_or(tail.len(), |i| i + 1);
        let body: String = tail[..end].split_ascii_whitespace().collect();
        if !body.contains("cedar.check(") {
            offenders.push(format!("{name}: authenticates but never authorizes"));
        }
    }
    assert!(offenders.is_empty(), "{offenders:#?}");
}

#[test]
fn the_mcp_surface_stays_read_only() {
    // A model drives this surface and model output is untrusted, so the mutating
    // decision stays with an operator on the REST routes.
    assert!(
        !MCP.contains("destructive_hint = true"),
        "an MCP tool is annotated destructive — the Sperrauftrag MCP tools are read-only by design"
    );
    for forbidden in ["cancel_order_pg", "create_order_pg", "report_outcome"] {
        assert!(
            !MCP.contains(forbidden),
            "sperr/mcp.rs calls `{forbidden}`, a mutating operation. The MCP surface \
             is read-only; mutations belong on the authenticated REST routes."
        );
    }
}

/// No invented citation may appear.
///
/// The execution window is **6 Werktage** — BK6-24-174 GPKE Teil 2 Kap. 3.5.1.2
/// Nr. 1: „Die Sperrung der Marktlokation ist durch den NB spätestens innerhalb
/// von 6 WT nach dem frühestmöglichen Sperrtermin durchzuführen." This guard
/// forbids the three claims that contradict it: a „2 Werktage" window,
/// BK6-22-024 §3.4 / §9 (neither exists), and the assertion that GPKE fixes no
/// window at all.
#[test]
fn no_fabricated_regulatory_citations_remain() {
    let sources: Vec<(&str, String)> = [
        "src/sperr/handlers.rs",
        "src/sperr/mcp.rs",
        "src/sperr/pg.rs",
    ]
    .iter()
    .map(|p| {
        (
            *p,
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(p))
                .expect("read source"),
        )
    })
    .chain(std::iter::once((
        "migrations/0001_initial.sql",
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations/0001_initial.sql"),
        )
        .expect("read schema"),
    )))
    .collect();

    for (path, src) in &sources {
        // Match against the text with Markdown emphasis stripped: a `**no**`
        // inside a phrase would otherwise slip past a literal `contains`.
        let src = &src.replace('*', "");

        for phrase in ["BK6-22-024 §3.4", "BK6-22-024 §9", "older_than_werktage"] {
            assert!(
                !src.contains(phrase),
                "{path} still cites {phrase:?}, which appears in no BNetzA or BDEW document"
            );
        }
        for phrase in ["2 Werktage", "2-Werktage"] {
            assert!(
                !src.contains(phrase),
                "{path} names a {phrase:?} execution window; GPKE Teil 2 Kap. 3.5.1.2 \
                 Nr. 1 fixes 6 Werktage"
            );
        }
        for phrase in [
            "no execution deadline in Werktagen",
            "kein Werktage-Fenster",
            "GPKE defines none",
        ] {
            assert!(
                !src.contains(phrase),
                "{path} claims GPKE fixes no execution window; Kap. 3.5.1.2 Nr. 1 fixes \
                 6 Werktage after the frühestmöglicher Sperrtermin"
            );
        }
    }
}

/// Every Sperrauftrag MCP tool needs the role its REST reads require.
///
/// processd gates each tool by its own Cedar action, and the blanket `use-mcp`
/// grant is tenant-only. Mapped onto `use-mcp` alone, the queue — which names
/// the household to be disconnected and where the technician meets them —
/// would be served to any role-less token of the tenant.
#[test]
fn every_sperrauftrag_tool_is_gated_by_the_read_action() {
    for tool in [
        "list_sperr_orders",
        "get_sperr_order",
        "get_sperr_stats",
        "list_due_orders",
    ] {
        assert!(
            MCP.contains(&format!("async fn {tool}(")),
            "`{tool}` is not a Sperrauftrag tool — update this list"
        );
        let arm = MCP_SERVER
            .lines()
            .find(|l| l.contains(&format!("\"{tool}\"")))
            .unwrap_or_else(|| panic!("`{tool}` has no arm in `tool_action`"));
        let next = MCP_SERVER
            .split(arm)
            .nth(1)
            .and_then(|rest| rest.lines().take(3).find(|l| l.contains('"')))
            .unwrap_or_default();
        assert!(
            arm.contains("\"read-sperr-order\"") || next.contains("\"read-sperr-order\""),
            "`{tool}` is not mapped to `read-sperr-order`: {arm}"
        );
    }
}
