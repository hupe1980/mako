//! Guard: no daemon claims a route `mako_service::run` already mounts, and none
//! serves its gauges on the API port.
//!
//! The runner assembles the served router as
//! `ServiceBuilder::new().with_health(…).with_trace_layer().with_metrics().merge(D::build(…))`.
//! `Router::merge` **panics** when both sides carry the same method and path:
//!
//! ```text
//! Overlapping method route. Handler for `GET /metrics` already exists
//! ```
//!
//! That panic happens while the router is built — which for these daemons is
//! startup, before the listener binds — so a daemon whose own router registers
//! `GET /metrics` cannot boot. The handler tests build handlers rather than
//! the assembled router, so nothing else catches it.
//!
//! A service with gauges of its own gives them their own path — `invoicd` serves
//! `/invoicd/metrics` and `processd` `/obs/metrics` — and mounts them in a `fn
//! operations`, which the runner serves on the operations listener. The routes
//! carry no token, so on the API port anyone who reaches the service reads its
//! figures.
//!
//! `makod` is exempt and named as such: it predates the runner, drives its own
//! `main`, and mounts `/metrics` and `/health/*` itself.

use std::path::{Path, PathBuf};

/// The paths `ServiceBuilder`'s infrastructure layers mount for every daemon.
///
/// Read from `mako-service` rather than listed here, so a route added to the
/// builder is covered without editing this file.
fn runner_routes(workspace_root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for file in ["builder.rs", "health.rs"] {
        let path = workspace_root.join("crates/mako-service/src").join(file);
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        // Comment lines out first, then scan the whole file: a `.route(` call
        // wraps onto the next line as soon as its handler is a closure, and a
        // line-at-a-time reader sees two of the four routes. Only the real
        // calls matter — the module docs show `/webhook` as an example of what
        // a *service* router carries.
        // Only production code mounts routes: a `#[cfg(test)]` module may
        // build a router of its own to exercise a layer, and its paths are no
        // runner route.
        let code = crate::check_error_tuples::production_text(&src);
        let mut rest = code.as_str();
        while let Some(at) = rest.find(".route(") {
            rest = &rest[at + ".route(".len()..];
            let arg = rest.trim_start();
            let Some(body) = arg.strip_prefix('"') else {
                continue;
            };
            let Some(end) = body.find('"') else {
                break;
            };
            out.push(body[..end].to_owned());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Daemons that drive their own `main` and so merge nothing from the runner.
const EXEMPT: &[&str] = &["makod"];

/// The spellings of the runner entry point.
///
/// `mako_service` re-exports `service::run`, so a daemon may call it by either
/// path. Matching only the short one leaves the daemons that spell it out
/// invisible to this guard — and an invisible daemon is one that registers
/// `/metrics` and panics at boot with the guard green.
const ENTRY_POINTS: &[&str] = &["mako_service::run::<", "mako_service::service::run::<"];

/// Check every runner-hosted daemon.
///
/// Returns `true` when no daemon router claims a runner route.
pub fn run(workspace_root: &Path) -> bool {
    let owned = runner_routes(workspace_root);
    if owned.is_empty() {
        eprintln!("check-runner-routes: read no routes out of mako-service — the guard is blind");
        return false;
    }

    let mut findings: Vec<String> = Vec::new();
    let mut checked = 0usize;
    let Ok(entries) = std::fs::read_dir(workspace_root.join("services")) else {
        eprintln!("check-runner-routes: no services directory");
        return false;
    };
    let mut services: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    services.sort();

    for dir in services {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if EXEMPT.contains(&name.as_str()) {
            continue;
        }
        let mut files = Vec::new();
        collect(&dir.join("src"), &mut files);
        files.sort();
        // Only daemons the runner assembles a router for.
        if !files.iter().any(|f| {
            std::fs::read_to_string(f)
                .map(|s| ENTRY_POINTS.iter().any(|entry| s.contains(entry)))
                .unwrap_or(false)
        }) {
            continue;
        }
        checked += 1;
        for file in &files {
            let Ok(src) = std::fs::read_to_string(file) else {
                continue;
            };
            for n in public_metrics(&src) {
                findings.push(format!(
                    "{}:{n} — {name} mounts its gauges outside `fn operations`, on the API port",
                    file.strip_prefix(workspace_root).unwrap_or(file).display(),
                ));
            }
            for (n, line) in src.lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                for route in &owned {
                    if line.contains(&format!(".route(\"{route}\"")) {
                        findings.push(format!(
                            "{}:{} — {name} registers `{route}`, which the runner mounts",
                            file.strip_prefix(workspace_root).unwrap_or(file).display(),
                            n + 1
                        ));
                    }
                }
            }
        }
    }

    // "0 runner-hosted daemon(s)" reads like a pass and checks nothing.
    if checked == 0 {
        eprintln!(
            "check-runner-routes: the scan found no runner-hosted daemon under services/ — \
             the layout has probably changed"
        );
        return false;
    }

    if findings.is_empty() {
        println!(
            "check-runner-routes: {checked} runner-hosted daemon(s) leave the {} runner route(s) \
             alone and serve their gauges on the operations listener",
            owned.len()
        );
        return true;
    }
    eprintln!(
        "check-runner-routes: {} route(s) that collide with the runner's or expose gauges:",
        findings.len()
    );
    for f in &findings {
        eprintln!("  {f}");
    }
    eprintln!(
        "\nGive the service's own gauges their own path and mount them in\n\
         `Daemon::operations` — `invoicd` serves `/invoicd/metrics` there."
    );
    false
}

/// The 1-based lines mounting a `…/metrics` route outside a `fn operations`.
fn public_metrics(src: &str) -> Vec<usize> {
    let mut in_operations = false;
    let mut out = Vec::new();
    for (n, line) in src.lines().enumerate() {
        let code = line.trim_start();
        if code.starts_with("//") {
            continue;
        }
        if let Some((before, after)) = code.split_once("fn ")
            && (before.is_empty() || before.ends_with(' '))
        {
            in_operations = after.starts_with("operations(");
        }
        if !in_operations && code.contains("/metrics\"") && !code.contains("/metrics\")") {
            out.push(n + 1);
        }
    }
    out
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn gauges_belong_to_the_operations_listener() {
        let route = ".route(\"/x/metrics\", get(metrics))";
        let on_api = format!("pub fn router() -> Router {{\n    {route}\n}}");
        assert_eq!(super::public_metrics(&on_api), [2]);
        let on_ops = format!("    fn operations(cfg: &C) -> Router {{\n    {route}\n}}");
        assert!(super::public_metrics(&on_ops).is_empty());
        let after = format!("{on_ops}\nasync fn build() {{\n{route}");
        assert_eq!(super::public_metrics(&after), [5]);
    }

    /// A scan that reaches no file has checked nothing, and must say so rather
    /// than report the clean line.
    #[test]
    fn refuses_a_tree_it_found_nothing_in() {
        assert!(!super::run(std::path::Path::new(
            "/nonexistent/mako/workspace/root"
        )));
    }
}
