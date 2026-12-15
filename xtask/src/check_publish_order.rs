//! Verify the crates.io publish order, version-tag trigger and per-crate OIDC credentials.
//!
//! `cargo publish` resolves a workspace dependency against the **registry**, not
//! the working tree, so a crate published before one it depends on fails with
//! „no matching package named `…` found". The release job publishes each crate
//! as its own step, so the order in that file is the whole contract — and
//! `check-publishable` deliberately sorts the list before compiling it, which
//! leaves the ordering unchecked.
//!
//! Two things are verified: every publishable workspace member appears in the
//! list, and no crate is published before a workspace dependency of its own.
//!
//! "Workspace member" is every member of the root manifest, not only the ones
//! under `crates/` — a member that drops its `publish = false` is publishable
//! wherever it lives, and a claim about all of them has to read all of them.
//!
//! The root manifest's `default-members` is a second list of the same members,
//! so it is held to `members` minus the PyO3 member: a member missing there is
//! left out of a bare `cargo test` with nothing to say so.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Trees holding one workspace member per subdirectory.
const MEMBER_TREES: &[&str] = &["crates", "services"];

/// Workspace members that sit at a fixed path rather than one per subdirectory.
const MEMBER_DIRS: &[&str] = &["makotest"];

/// A workspace member's manifest, reduced to what the order depends on.
struct Member {
    /// `false` when the manifest sets `publish = false`.
    publishable: bool,
    /// Workspace members this one depends on *that survive publication*.
    ///
    /// A `path`-only dependency carries no version, so `cargo publish` strips
    /// it from the published manifest and the registry never has to hold it —
    /// which is why a `path`-only dev-dependency imposes no ordering. One that
    /// names a version, directly or through `workspace = true`, is retained and
    /// must already be on crates.io.
    deps: Vec<String>,
}

pub fn check_publish_order() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let root = env!("CARGO_MANIFEST_DIR")
        .rsplit_once('/')
        .map_or_else(|| ".".to_owned(), |(parent, _)| parent.to_owned());

    let members = read_members(&root)?;
    let order = read_publish_order(&root)?;
    let manifest = std::fs::read_to_string(Path::new(&root).join("Cargo.toml"))?;
    let position: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, name)| (name.as_str(), i))
        .collect();

    let mut problems = String::new();
    for p in default_members_problems(&manifest) {
        let _ = writeln!(problems, "  {p}");
    }

    for (name, member) in &members {
        if member.publishable && !position.contains_key(name.as_str()) {
            let _ = writeln!(
                problems,
                "  {name} is publishable but has no `cargo publish -p {name}` step"
            );
        }
    }

    for (index, name) in order.iter().enumerate() {
        let Some(member) = members.get(name) else {
            let _ = writeln!(
                problems,
                "  {name} is published but is not a workspace member"
            );
            continue;
        };
        for dep in &member.deps {
            match position.get(dep.as_str()) {
                Some(&at) if at > index => {
                    let _ = writeln!(
                        problems,
                        "  {name} (#{}) is published before its dependency {dep} (#{})",
                        index + 1,
                        at + 1
                    );
                }
                None if members.get(dep).is_some_and(|m| m.publishable) => {
                    let _ = writeln!(
                        problems,
                        "  {name} depends on {dep}, which is publishable but never published"
                    );
                }
                _ => {}
            }
        }
    }

    if !problems.is_empty() {
        return Err(format!(
            "release.yml publish order is not resolvable on crates.io:\n{problems}\n\
             `cargo publish` resolves workspace dependencies against the registry, \
             so each crate must follow every crate it depends on."
        )
        .into());
    }

    println!(
        "check-publish-order: {} crates publish in a dependency-respecting order ✓",
        order.len()
    );
    Ok(())
}

/// `true` when the manifest sets `publish = false`.
///
/// Matched on the parsed key rather than a literal, because the manifests align
/// their `=` on a column and the padding differs per crate.
fn declares_unpublished(text: &str) -> bool {
    text.lines().any(|line| {
        line.split_once('=')
            .is_some_and(|(key, value)| key.trim() == "publish" && value.trim() == "false")
    })
}

/// Read the commands that actually upload crates. The preflight step also
/// mentions `cargo publish` while it enumerates the release plan.
fn read_publish_order(root: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let source = std::fs::read_to_string(Path::new(root).join(".github/workflows/release.yml"))?;
    trusted_publish_order(&serde_yaml_ng::from_str(&source)?)
}

fn trusted_publish_order(
    workflow: &serde_yaml_ng::Value,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let job = &workflow["jobs"]["publish"];
    let trigger: serde_yaml_ng::Value =
        serde_yaml_ng::from_str("push: {tags: ['v[0-9]+.[0-9]+.[0-9]+']}")?;
    if workflow["on"] != trigger
        || job["environment"] != "crates-io"
        || job["permissions"]["id-token"] != "write"
        || job["permissions"]["contents"] != "read"
    {
        return Err("release.yml requires a version tag and the crates-io environment with read-only contents and OIDC".into());
    }
    let steps = job["steps"].as_sequence().ok_or("missing publish steps")?;
    let mut order = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let run = step["run"].as_str().unwrap_or_default();
        for suffix in run.split("cargo publish -p ").skip(1) {
            let name: String = suffix
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                .collect();
            if name.is_empty() {
                continue;
            }
            let auth = index
                .checked_sub(1)
                .and_then(|i| steps.get(i))
                .ok_or("missing crates.io authentication step")?;
            let pinned = auth["uses"]
                .as_str()
                .and_then(|s| s.strip_prefix("rust-lang/crates-io-auth-action@"))
                .is_some_and(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()));
            let token = format!("${{{{ steps.auth-{name}.outputs.token }}}}");
            if !pinned
                || auth["id"] != format!("auth-{name}")
                || step["env"]["CARGO_REGISTRY_TOKEN"] != token
            {
                return Err(format!("{name}: use a dedicated pinned crates.io OIDC step immediately before publication").into());
            }
            if order.contains(&name) {
                return Err(format!("{name}: duplicate publish step").into());
            }
            order.push(name);
        }
    }
    if order.is_empty() {
        return Err("no cargo publish steps found in release.yml".into());
    }
    Ok(order)
}

#[cfg(test)]
mod publishing_tests {
    use super::trusted_publish_order;
    use serde_yaml_ng::Value;

    #[test]
    fn a_release_uses_only_per_crate_oidc_tokens_on_tag_pushes() {
        let release: Value =
            serde_yaml_ng::from_str(include_str!("../../.github/workflows/release.yml")).unwrap();
        assert!(trusted_publish_order(&release).is_ok());
        let mut modified = release.clone();
        modified["on"]["pull_request"] = Value::Null;
        assert!(trusted_publish_order(&modified).is_err());
        let mut modified = release.clone();
        let steps = modified["jobs"]["publish"]["steps"]
            .as_sequence_mut()
            .unwrap();
        let upload = steps
            .iter_mut()
            .find(|step| step["env"]["CARGO_REGISTRY_TOKEN"].is_string())
            .unwrap();
        upload["env"]["CARGO_REGISTRY_TOKEN"] = "${{ secrets.TOKEN }}".into();
        assert!(trusted_publish_order(&modified).is_err());
        let mut modified = release;
        let steps = modified["jobs"]["publish"]["steps"]
            .as_sequence_mut()
            .unwrap();
        let auth = steps
            .iter_mut()
            .find(|step| step["id"] == "auth-edi-energy")
            .unwrap();
        auth["uses"] = "rust-lang/crates-io-auth-action@main".into();
        assert!(trusted_publish_order(&modified).is_err());
    }
}

/// Members `default-members` leaves out on purpose: `makotest` builds against
/// PyO3, which needs a Python interpreter a bare `cargo build` should not.
const NOT_DEFAULT_MEMBERS: &[&str] = &["makotest"];

/// The quoted paths of the root manifest's `key = [ … ]` array.
fn manifest_list(manifest: &str, key: &str) -> Option<Vec<String>> {
    let start = manifest
        .lines()
        .position(|l| l.trim_start().starts_with(&format!("{key} = [")))?;
    let mut out = Vec::new();
    for line in manifest.lines().skip(start + 1) {
        let line = line.trim();
        if line.starts_with(']') {
            return Some(out);
        }
        if let Some(path) = line.strip_prefix('"').and_then(|r| r.split('"').next()) {
            out.push(path.to_owned());
        }
    }
    None
}

/// `default-members` must be `members` minus [`NOT_DEFAULT_MEMBERS`].
fn default_members_problems(manifest: &str) -> Vec<String> {
    let (Some(members), Some(defaults)) = (
        manifest_list(manifest, "members"),
        manifest_list(manifest, "default-members"),
    ) else {
        return vec!["the root manifest declares no `members` or no `default-members`".to_owned()];
    };
    let mut problems = Vec::new();
    for m in &members {
        let excluded = NOT_DEFAULT_MEMBERS.contains(&m.as_str());
        let listed = defaults.contains(m);
        if !excluded && !listed {
            problems.push(format!(
                "workspace member {m} is missing from `default-members`, so a bare `cargo test` skips it"
            ));
        }
        if excluded && listed {
            problems.push(format!(
                "{m} is in `default-members`, which puts PyO3 in every bare cargo command"
            ));
        }
    }
    for d in &defaults {
        if !members.contains(d) {
            problems.push(format!(
                "`default-members` names {d}, which is not a workspace member"
            ));
        }
    }
    problems
}

/// Every workspace member, with its intra-workspace deps.
fn read_members(root: &str) -> Result<HashMap<String, Member>, Box<dyn std::error::Error>> {
    let root = Path::new(root);
    let mut dirs: Vec<PathBuf> = MEMBER_DIRS.iter().map(|d| root.join(d)).collect();
    for tree in MEMBER_TREES {
        let Ok(entries) = std::fs::read_dir(root.join(tree)) else {
            continue;
        };
        for entry in entries {
            dirs.push(entry?.path());
        }
    }

    // Read every manifest first: a dependency is intra-workspace when its name
    // is one of these, which is not known until all of them are.
    let mut manifests: Vec<(String, String)> = Vec::new();
    for dir in dirs {
        let manifest = dir.join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&manifest)?;
        let name = package_name(&text)
            .ok_or_else(|| format!("{} declares no `[package] name`", manifest.display()))?;
        manifests.push((name, text));
    }
    if manifests.is_empty() {
        return Err(
            "no workspace member manifest was found — the layout has probably changed".into(),
        );
    }

    let names: HashSet<&str> = manifests.iter().map(|(n, _)| n.as_str()).collect();
    let mut members = HashMap::new();
    for (name, text) in &manifests {
        members.insert(
            name.clone(),
            Member {
                publishable: !declares_unpublished(text),
                deps: workspace_deps(text, &names),
            },
        );
    }
    Ok(members)
}

/// The `[package] name` a manifest declares.
///
/// Read rather than taken from the directory, because the two differ:
/// `makotest/` builds the crate `makotest-native`.
fn package_name(text: &str) -> Option<String> {
    let mut in_package = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=')
            && key.trim() == "name"
        {
            return Some(value.trim().trim_matches('"').to_owned());
        }
    }
    None
}

/// Workspace members `text` depends on whose dependency survives publication.
///
/// Read off the `name = { … }` line shape the manifests use rather than parsed
/// as TOML: the check needs two facts, and a parser would be a dependency this
/// crate does not otherwise carry.
fn workspace_deps(text: &str, members: &HashSet<&str>) -> Vec<String> {
    let mut deps = Vec::new();
    let mut in_deps = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_deps = trimmed.contains("dependencies");
            continue;
        }
        if !in_deps || trimmed.starts_with('#') {
            continue;
        }
        let Some((name, spec)) = trimmed.split_once('=') else {
            continue;
        };
        let name = name.trim();
        // A `path`-only entry is stripped on publish, so it constrains nothing.
        let versioned = spec.contains("workspace = true") || spec.contains("version");
        if versioned && members.contains(name) {
            let name = name.to_owned();
            if !deps.contains(&name) {
                deps.push(name);
            }
        }
    }
    deps
}

#[cfg(test)]
mod default_members_tests {
    use super::default_members_problems;

    const OK: &str = "[workspace]\nmembers = [\n    \"crates/a\",\n    \"makotest\",\n]\ndefault-members = [\n    \"crates/a\",\n]\n";

    #[test]
    fn members_minus_makotest_passes() {
        assert!(default_members_problems(OK).is_empty());
    }

    #[test]
    fn a_member_missing_from_default_members_is_refused() {
        let planted = OK.replace(
            "[workspace]\nmembers = [\n",
            "[workspace]\nmembers = [\n    \"crates/b\",\n",
        );
        let problems = default_members_problems(&planted);
        assert!(
            problems.iter().any(|p| p.contains("crates/b")),
            "{problems:?}"
        );
    }

    #[test]
    fn makotest_in_default_members_is_refused() {
        let planted = OK.replace(
            "default-members = [\n",
            "default-members = [\n    \"makotest\",\n",
        );
        assert!(!default_members_problems(&planted).is_empty());
    }

    #[test]
    fn the_real_manifest_passes() {
        let manifest =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../Cargo.toml"))
                .expect("root manifest");
        assert_eq!(default_members_problems(&manifest), Vec::<String>::new());
    }
}
