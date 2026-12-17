//! Guards on the authentication and authorization surface.
//!
//! These are source-level tests rather than request-level ones on purpose: the
//! two defects they pin are both *silent at compile time and invisible until a
//! request arrives in production*.
//!
//! 1. **A handler with no `Claims` extractor is unauthenticated.** marktd has no
//!    global auth middleware — `Claims` is a `FromRequestParts` extractor, so a
//!    handler that simply does not name it is served to anyone.
//!
//! 2. **A Cedar action that appears in code but in no policy is a permanent
//!    403.** Cedar is default-deny, so `enforcer.check(.., "read-grundversorger", ..)`
//!    against a policy that never mentions that action denies every caller.
//!    The reverse (a policy action nothing checks)
//!    is a dead grant and is pinned too.
//!
//! 3. **A handler asking for the enforcer by the wrong type gets a 500.** The
//!    router layers `Extension(Arc<CedarEnforcer>)`; a handler declaring
//!    `Extension<CedarEnforcer>` compiles, because axum resolves extensions by
//!    type at *run* time, and then fails every request with „Missing request
//!    extension".

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const POLICY: &str = include_str!("../../policies/marktd.cedar");

fn handlers_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/handlers")
}

fn handler_sources() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(handlers_dir()).expect("read src/handlers") {
        let path = entry.expect("dir entry").path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let name = path
            .file_stem()
            .expect("file stem")
            .to_string_lossy()
            .into_owned();
        out.push((name, std::fs::read_to_string(&path).expect("read handler")));
    }
    out.sort();
    out
}

/// Every `"…"` literal passed as the second argument of `enforcer.check(..)`.
fn actions_used_in_code() -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut sources: Vec<String> = handler_sources().into_iter().map(|(_, s)| s).collect();
    sources.push(
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mcp_server.rs"))
            .expect("read mcp_server.rs"),
    );

    for src in sources {
        // `.check(` … the action is the first quoted literal after it.
        let mut rest = src.as_str();
        while let Some(idx) = rest.find(".check(") {
            rest = &rest[idx + ".check(".len()..];
            let Some(open) = rest.find('"') else { break };
            let after = &rest[open + 1..];
            let Some(close) = after.find('"') else { break };
            found.insert(after[..close].to_owned());
            rest = &after[close..];
        }
    }
    found
}

/// Every `Action::"…"` named in the policy.
fn actions_permitted_in_policy() -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut rest = POLICY;
    while let Some(idx) = rest.find("Action::\"") {
        rest = &rest[idx + "Action::\"".len()..];
        let Some(close) = rest.find('"') else { break };
        found.insert(rest[..close].to_owned());
        rest = &rest[close..];
    }
    found
}

#[test]
fn the_policy_permits_every_action_the_code_checks() {
    let used = actions_used_in_code();
    assert!(
        !used.is_empty(),
        "the extractor found no actions — it has drifted from the call shape"
    );
    let permitted = actions_permitted_in_policy();

    let missing: Vec<_> = used.difference(&permitted).cloned().collect();
    assert!(
        missing.is_empty(),
        "these Cedar actions are checked in code but appear in no policy, so Cedar's \
         default-deny makes those endpoints return 403 for every caller: {missing:?}"
    );
}

#[test]
fn the_policy_grants_no_action_the_code_never_checks() {
    let used = actions_used_in_code();
    let permitted = actions_permitted_in_policy();

    // `use-mcp` is the blanket gate the shared MCP middleware applies
    // (`mako_service::mcp_auth::McpAuth::authenticate`), so it is granted here
    // but checked one crate over rather than in a marktd handler; so are
    // `read-policy` and `read-config`, checked by
    // `mako_service::setup::router`, and `manage-subscription` and
    // `read-events`, checked by `mako_service::subscriptions`' routes.
    let enforced_elsewhere: BTreeSet<String> = [
        "use-mcp".to_owned(),
        "read-policy".to_owned(),
        "read-config".to_owned(),
        "manage-subscription".to_owned(),
        "read-events".to_owned(),
    ]
    .into();

    let dead: Vec<_> = permitted
        .difference(&used)
        .filter(|a| !enforced_elsewhere.contains(*a))
        .cloned()
        .collect();
    assert!(
        dead.is_empty(),
        "these Cedar actions are granted by policy but checked nowhere — either the \
         endpoint lost its check (and is now unauthorized) or the grant is dead: {dead:?}"
    );
}

/// Modules whose handlers legitimately carry no `Claims` extractor, each with
/// the reason it is safe.
fn unauthenticated_by_design(module: &str) -> Option<&'static str> {
    match module {
        "health" => Some("liveness/readiness probes must answer before auth is usable"),
        "metrics" => Some("Prometheus scrape target; no personal or tenant data"),
        "mod" => Some("shared helpers, no handlers"),
        _ => None,
    }
}

#[test]
fn every_handler_module_authenticates_and_authorizes() {
    let mut offenders = Vec::new();

    for (module, src) in handler_sources() {
        if unauthenticated_by_design(&module).is_some() {
            continue;
        }
        for handler in src.split("\npub async fn ").skip(1) {
            let (name, body) = handler.split_once('(').expect("named handler");
            let body = body.split("\n}").next().expect("function body");
            if module == "event_ingest"
                && matches!(
                    name,
                    "derive_msb_zuordnung"
                        | "derive_zuordnungsermaechtigung"
                        | "derive_supply_state"
                )
            {
                continue;
            }
            if module == "event_ingest" && name == "ingest_event" {
                for check in [
                    "verify_configured_request(",
                    "decode_event(&state.tenant,",
                    "require_event_id(",
                    "has_valid_handling()",
                ] {
                    if !body.contains(check) {
                        offenders.push(format!("{module}::{name} needs {check}"));
                    }
                }
            } else if module == "formula" && name == "receive_revision" {
                if !body.contains("verify_cloud_event(&tenant, Some(secret), &headers, &body)?")
                    || !body.contains(r#"ce.source != mako_service::source("edmd", &tenant)"#)
                {
                    offenders.push(format!(
                        "{module}::{name} must verify the signed edmd envelope and source"
                    ));
                }
            } else if !body.contains("claims: Claims,") || !body.contains(".check(") {
                offenders.push(format!(
                    "{module}::{name} needs a Claims extractor and a Cedar check"
                ));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "handler modules missing authentication or authorization:\n  {}",
        offenders.join("\n  ")
    );
}

/// `Claims` only exists as a `FromRequestParts` extractor; nothing inserts it
/// into request extensions. `Extension(claims): Extension<Claims>` therefore
/// fails at runtime with a 500 on every request — which is exactly what the
/// Lokationszuordnung graph API and nine device endpoints did.
#[test]
fn no_handler_extracts_claims_as_a_request_extension() {
    let offenders: Vec<String> = handler_sources()
        .into_iter()
        .filter(|(_, src)| src.contains("Extension<Claims>"))
        .map(|(module, _)| module)
        .collect();

    assert!(
        offenders.is_empty(),
        "these modules extract `Extension<Claims>`, but no layer ever inserts it, so every \
         request to them returns 500: {offenders:?} — take `claims: Claims` instead"
    );
}

/// A request may not name its own tenant.
///
/// The tenant is this deployment's identity: it is what Cedar checks the
/// caller's `mako_tenant` claim against, and what scopes every row the handler
/// writes and reads. A `tenant` field on a deserialised request type lets the
/// two come apart — the request is authorised against the deployment's tenant
/// and the row lands under whatever the body says — and nothing fails, because
/// both halves did what they were told.
///
/// It reads as a convenience, so it is caught structurally rather than by
/// review: the `Tenant` extension is the only source, and a handler that wants
/// a different scope wants a different Cedar action.
#[test]
fn no_request_type_carries_a_tenant_field() {
    let mut offenders = Vec::new();
    for (module, src) in handler_sources() {
        // Walk `pub struct N { … }` blocks, keeping the attributes above each.
        let mut rest = src.as_str();
        while let Some(idx) = rest.find("pub struct ") {
            let head_start = rest[..idx].rfind("\n\n").map_or(0, |p| p + 2);
            let attrs = &rest[head_start..idx];
            rest = &rest[idx + "pub struct ".len()..];
            let Some(open) = rest.find('{') else { break };
            let name = rest[..open].trim().to_owned();
            let Some(close) = rest.find('}') else { break };
            let body = &rest[open..close];
            rest = &rest[close..];
            // Only types the framework builds *from the request* matter; a
            // response naming the tenant it read is a fact, not an input.
            if !attrs.contains("Deserialize") {
                continue;
            }
            if body
                .lines()
                .any(|l| l.trim_start().starts_with("pub tenant"))
            {
                offenders.push(format!("{module}: {name}"));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "these request types deserialise a `tenant` the caller supplies, which overrides the \
         one Cedar authorised: {offenders:?} — take it from the `Tenant` extension"
    );
}

/// The enforcer is layered as `Arc<CedarEnforcer>`, so every handler has to ask
/// for it that way.
///
/// A bare `Extension<CedarEnforcer>` is a different type. It compiles, it looks
/// identical in review, and it answers `500 Missing request extension` on every
/// request — an endpoint that is neither authorised nor refused, just broken.
/// Nothing else notices: a handler with no test is served, and the failure is a
/// runtime lookup rather than a type error.
#[test]
fn every_handler_asks_for_the_enforcer_by_its_layered_type() {
    let mut offenders = Vec::new();
    for (name, src) in handler_sources() {
        for (i, line) in src.lines().enumerate() {
            // `Extension<CedarEnforcer>` — the bare form. The `Arc` form
            // contains it as a substring, so the closing `>>` is what
            // separates them.
            if line.contains("Extension<CedarEnforcer>") {
                offenders.push(format!("{name}.rs:{}: {}", i + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "{} handler(s) extract the Cedar enforcer as `Extension<CedarEnforcer>`; the router \
         layers `Extension<Arc<CedarEnforcer>>`, so each of these answers 500 on every \
         request:\n  {}",
        offenders.len(),
        offenders.join("\n  "),
    );
}
