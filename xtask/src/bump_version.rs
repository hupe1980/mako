/// Bump the workspace version in the root `Cargo.toml`.
///
/// Updates the following fields atomically:
///
/// 1. `[workspace.package].version = "X.Y.Z"`
/// 2. Every internal workspace crate in `[workspace.dependencies]` → `"X.Y"` (major.minor)
///
/// All workspace-member crates share a single `version.workspace = true` declaration,
/// so bumping `[workspace.package].version` propagates to every crate automatically.
/// The `[workspace.dependencies]` version entries (used for crates.io publishing) are
/// updated here so `cargo publish` resolves them correctly.
///
/// Usage:
/// ```text
/// cargo xtask bump-version 0.5.0
/// ```
pub fn run(workspace_root: &str, args: &[String]) -> bool {
    let new_version = match args.first() {
        Some(v) => v.trim(),
        None => {
            eprintln!(
                "error: bump-version requires a version argument, \
                 e.g. `cargo xtask bump-version 0.2.0`"
            );
            return false;
        }
    };

    // Validate: must be X.Y.Z
    let parts: Vec<&str> = new_version.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.parse::<u64>().is_err()) {
        eprintln!("error: version must be X.Y.Z (e.g. 0.2.0), got `{new_version}`");
        return false;
    }
    let major_minor = format!("{}.{}", parts[0], parts[1]);

    let cargo_toml_path = format!("{workspace_root}/Cargo.toml");
    let src = match std::fs::read_to_string(&cargo_toml_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: could not read {cargo_toml_path}: {e}");
            return false;
        }
    };

    let old_version = first_version_field(&src);

    // Step 1: replace `version     = "…"` under [workspace.package].
    let updated = match replace_first_version_field(&src, new_version) {
        Some(s) => s,
        None => {
            eprintln!("error: could not find [workspace.package] version field");
            return false;
        }
    };

    // Step 2: replace version inside every internal workspace dep.
    // All workspace-member crates share the same X.Y.Z version; the deps use X.Y.
    //
    // The list is *derived* from `[workspace.dependencies]` rather than
    // hardcoded: a hardcoded list silently skips any crate added later, and the
    // resulting version skew only surfaces as a `failed to select a version`
    // build error on the next bump. Every dep whose inline table carries a
    // `path = "crates/…"` is a workspace member and must move together.
    let internal_deps = internal_workspace_deps(&updated);
    if internal_deps.is_empty() {
        eprintln!("error: no internal crates found in [workspace.dependencies]");
        return false;
    }
    let mut updated = updated;
    for dep in &internal_deps {
        match replace_dep_version(&updated, dep, &major_minor) {
            Some(s) => updated = s,
            None => {
                eprintln!("error: could not find {dep} dep version in [workspace.dependencies]");
                return false;
            }
        }
    }

    // Step 3: a member manifest that pins a sibling's version itself is invisible
    // to steps 1 and 2, and the stale pin only surfaces as `failed to select a
    // version` when that crate is published. Refuse the bump instead.
    let strays = member_pins(workspace_root);
    if !strays.is_empty() {
        eprintln!(
            "error: {} member manifest(s) pin an internal crate's version outside \
             [workspace.dependencies], so the bump cannot reach them:",
            strays.len()
        );
        for (path, line) in &strays {
            eprintln!("  {path}  {line}");
        }
        eprintln!(
            "\nDeclare the crate in [workspace.dependencies] and take it with \
             `{{ workspace = true }}`."
        );
        return false;
    }

    match std::fs::write(&cargo_toml_path, &updated) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("error: could not write {cargo_toml_path}: {e}");
            return false;
        }
    }

    // The root lockfile follows from the manifest on the next build, and the
    // workspace's own build always runs. `fuzz/` is `exclude`d, so it carries a
    // lockfile of its own that nothing in an ordinary build touches: without
    // this step it records the previous version until someone runs the fuzz
    // targets, and then a fresh clone's first `just check-fuzz` reports a dirty
    // tree for a bump that happened releases ago.
    let fuzz_lock = std::path::Path::new(workspace_root).join("fuzz/Cargo.lock");
    if fuzz_lock.exists() {
        match std::process::Command::new("cargo")
            .args(["update", "--workspace", "--offline"])
            .current_dir(std::path::Path::new(workspace_root).join("fuzz"))
            .status()
        {
            Ok(st) if st.success() => println!("  fuzz/Cargo.lock refreshed"),
            _ => eprintln!(
                "warning: could not refresh fuzz/Cargo.lock — run \
                 `cargo update --workspace` in fuzz/ before committing"
            ),
        }
    }

    // Every committed `services/<svc>/openapi.json` carries the crate version as
    // `info.version`, and `assert_committed`, `api-catalog --check` and the
    // Desk's `stand.ts` each refuse a document that disagrees with the build.
    // Moving it here keeps a bump from leaving the tree red.
    if let Some(old) = old_version.as_deref() {
        let moved = bump_openapi_documents(workspace_root, old, new_version);
        println!("  {moved} services/*/openapi.json info.version = \"{new_version}\"");
        if !crate::api_catalog::run(std::path::Path::new(workspace_root), false) {
            eprintln!("warning: could not republish site/static/api — run `just api-catalog`");
        }
    }

    // The Desk ships as the `mako-desk` image of the same release, so it
    // carries the workspace version; npm moves `package.json` and both root
    // entries of its lockfile together. `check-desk` refuses a drift.
    let desk = std::path::Path::new(workspace_root).join("desk");
    if desk.join("package.json").exists() {
        match std::process::Command::new("npm")
            .args([
                "version",
                new_version,
                "--no-git-tag-version",
                "--allow-same-version",
            ])
            .current_dir(&desk)
            .stdout(std::process::Stdio::null())
            .status()
        {
            Ok(st) if st.success() => println!("  desk/package.json version = \"{new_version}\""),
            _ => eprintln!(
                "warning: could not set the Desk's version — run `npm version {new_version} \
                 --no-git-tag-version` in desk/ before committing"
            ),
        }
    }

    if desk.join("scripts/gen-api.ts").exists() {
        match std::process::Command::new("npm")
            .args(["run", "gen"])
            .current_dir(&desk)
            .stdout(std::process::Stdio::null())
            .status()
        {
            Ok(st) if st.success() => println!("  desk/src/data/api regenerated"),
            _ => eprintln!(
                "warning: could not regenerate the Desk's API types — run `npm run gen` in desk/"
            ),
        }
    }

    // CHANGELOG.md's top section is the release being worked on. Opening the
    // next version here keeps the file and the workspace version in step: an
    // entry written after the bump lands under the version it ships in.
    let changelog = std::path::Path::new(workspace_root).join("CHANGELOG.md");
    if let Ok(text) = std::fs::read_to_string(&changelog) {
        match open_changelog_section(&text, new_version) {
            Some(next) if next != text => match std::fs::write(&changelog, next) {
                Ok(()) => println!("  CHANGELOG.md opened [{new_version}] — unreleased"),
                Err(e) => {
                    eprintln!("error: could not write CHANGELOG.md: {e}");
                    return false;
                }
            },
            Some(_) => {}
            None => {
                eprintln!("error: CHANGELOG.md has no `## [` version section to follow");
                return false;
            }
        }
    }

    println!("bumped workspace version -> {new_version}");
    println!("  [workspace.package] version = \"{new_version}\"");
    println!(
        "  [workspace.dependencies] {} internal crate(s) version = \"{major_minor}\"",
        internal_deps.len()
    );
    true
}

/// The changelog with `## [version] — unreleased` on top. A top section that
/// is itself still unreleased is relabelled — its entries were never released
/// under the old number, so they ship in this one; a released (dated) top
/// section gets a new empty section above it. `None` when there is no
/// version section at all.
fn open_changelog_section(changelog: &str, version: &str) -> Option<String> {
    const UNRELEASED: &str = " — unreleased";
    let heading = format!("## [{version}]{UNRELEASED}");
    let start = changelog.find("\n## [")? + 1;
    let end = changelog[start..]
        .find('\n')
        .map_or(changelog.len(), |n| start + n);
    let top = &changelog[start..end];
    let mut out = String::with_capacity(changelog.len() + heading.len() + 2);
    out.push_str(&changelog[..start]);
    if top == "## [Unreleased]" || top.ends_with(UNRELEASED) {
        out.push_str(&heading);
        out.push_str(&changelog[end..]);
    } else {
        out.push_str(&heading);
        out.push_str("\n\n");
        out.push_str(&changelog[start..]);
    }
    Some(out)
}

/// Member manifests pinning an internal crate's version themselves.
///
/// Returns `(path, offending line)` pairs.
fn member_pins(workspace_root: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for group in ["crates", "services"] {
        let Ok(entries) = std::fs::read_dir(format!("{workspace_root}/{group}")) else {
            continue;
        };
        for entry in entries.flatten() {
            let manifest = entry.path().join("Cargo.toml");
            let Ok(src) = std::fs::read_to_string(&manifest) else {
                continue;
            };
            for line in pinned_path_deps(&src) {
                out.push((manifest.display().to_string(), line));
            }
        }
    }
    out.sort();
    out
}

/// Lines declaring a `path` dependency that also states a `version`.
///
/// Split from the filesystem so the rule is testable against exact text.
#[must_use]
pub fn pinned_path_deps(manifest: &str) -> Vec<String> {
    manifest
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with('#')
                && trimmed.contains("path")
                && trimmed.contains("version")
                && trimmed.contains('=')
        })
        .map(|l| l.trim().to_owned())
        .collect()
}

/// Replace the **first** line matching `version\s*=\s*"…"` (always the
/// `[workspace.package]` entry in our root `Cargo.toml`).
fn replace_first_version_field(src: &str, new_version: &str) -> Option<String> {
    let mut result = String::with_capacity(src.len());
    let mut replaced = false;
    for line in src.lines() {
        if !replaced {
            let trimmed = line.trim_start();
            if let Some(after_kw) = trimmed.strip_prefix("version") {
                let after_kw_trim = after_kw.trim_start();
                if let Some(after_eq) = after_kw_trim.strip_prefix('=') {
                    if after_eq.trim_start().starts_with('"') {
                        let leading = &line[..line.len() - trimmed.len()];
                        let gap_len = after_kw.len() - after_kw_trim.len();
                        let gap = " ".repeat(gap_len);
                        result.push_str(leading);
                        result.push_str("version");
                        result.push_str(&gap);
                        result.push_str("= \"");
                        result.push_str(new_version);
                        result.push('"');
                        result.push('\n');
                        replaced = true;
                        continue;
                    }
                }
            }
        }
        result.push_str(line);
        result.push('\n');
    }
    if !src.ends_with('\n') && result.ends_with('\n') {
        result.pop();
    }
    replaced.then_some(result)
}

/// The value of the first `version = "…"` field, the `[workspace.package]` one.
fn first_version_field(src: &str) -> Option<String> {
    src.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix("version")?.trim_start();
        let quoted = rest.strip_prefix('=')?.trim_start().strip_prefix('"')?;
        Some(quoted.split('"').next()?.to_owned())
    })
}

/// Rewrites `"version": "<old>"` once in every `services/*/openapi.json`; the
/// number of documents moved.
fn bump_openapi_documents(workspace_root: &str, old: &str, new: &str) -> usize {
    let from = format!("\"version\": \"{old}\"");
    let to = format!("\"version\": \"{new}\"");
    let Ok(dirs) = std::fs::read_dir(std::path::Path::new(workspace_root).join("services")) else {
        return 0;
    };
    let mut moved = 0;
    for dir in dirs.flatten() {
        let path = dir.path().join("openapi.json");
        if let Ok(text) = std::fs::read_to_string(&path)
            && text.contains(&from)
            && std::fs::write(&path, text.replacen(&from, &to, 1)).is_ok()
        {
            moved += 1;
        }
    }
    moved
}

/// Collect every dependency in `[workspace.dependencies]` that points at a
/// path inside `crates/` — i.e. the workspace's own member crates.
///
/// Returns them in file order so the rewrite is deterministic.
fn internal_workspace_deps(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_section = false;
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = trimmed == "[workspace.dependencies]";
            continue;
        }
        if !in_section || trimmed.starts_with('#') {
            continue;
        }
        let Some((name, rest)) = trimmed.split_once('=') else {
            continue;
        };
        // Only inline tables with a `crates/` path are internal members.
        if rest.trim_start().starts_with('{') && rest.contains("path = \"crates/") {
            out.push(name.trim().to_owned());
        }
    }
    out
}

/// Find the line starting with `<dep_name>` (optionally followed by alignment
/// spaces) then `= {` and replace the `version = "…"` value within it.
fn replace_dep_version(src: &str, dep_name: &str, new_version: &str) -> Option<String> {
    let mut result = String::with_capacity(src.len());
    let mut replaced = false;
    for line in src.lines() {
        if !replaced {
            let trimmed = line.trim_start();
            let after_name = trimmed
                .strip_prefix(dep_name)
                .map(str::trim_start)
                .unwrap_or("");
            if after_name.starts_with("= {") {
                if let Some(updated) = replace_version_in_inline_table(line, new_version) {
                    result.push_str(&updated);
                    result.push('\n');
                    replaced = true;
                    continue;
                }
            }
        }
        result.push_str(line);
        result.push('\n');
    }
    if !src.ends_with('\n') && result.ends_with('\n') {
        result.pop();
    }
    replaced.then_some(result)
}

/// Within a single TOML inline-table line, replace the quoted value of
/// `version = "…"`.
fn replace_version_in_inline_table(line: &str, new_version: &str) -> Option<String> {
    let key = "version = \"";
    let start = line.find(key)?;
    let after_open = start + key.len();
    let close = line[after_open..].find('"')? + after_open;
    let mut out = String::with_capacity(line.len());
    out.push_str(&line[..after_open]);
    out.push_str(new_version);
    out.push_str(&line[close..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREAMBLE: &str = "# Changelog\n\nWhat changed.\n\n";

    #[test]
    fn unversioned_entries_ship_under_the_selected_release_number() {
        let log = format!("{PREAMBLE}## [Unreleased]\n\n- webhook delivery\n");
        assert_eq!(
            open_changelog_section(&log, "0.50.0"),
            Some(format!(
                "{PREAMBLE}## [0.50.0] — unreleased\n\n- webhook delivery\n"
            ))
        );
    }

    #[test]
    fn an_unreleased_top_section_is_relabelled() {
        let log = format!("{PREAMBLE}## [0.24.0] — unreleased\n\n- the Desk\n");
        let next = open_changelog_section(&log, "0.25.0").expect("a section");
        assert_eq!(
            next,
            format!("{PREAMBLE}## [0.25.0] — unreleased\n\n- the Desk\n")
        );
    }

    #[test]
    fn a_released_top_section_gets_a_new_one_above() {
        let log = format!("{PREAMBLE}## [0.24.0] — 2026-12-01\n\n- the Desk\n");
        let next = open_changelog_section(&log, "0.25.0").expect("a section");
        assert_eq!(
            next,
            format!(
                "{PREAMBLE}## [0.25.0] — unreleased\n\n## [0.24.0] — 2026-12-01\n\n- the Desk\n"
            )
        );
    }

    #[test]
    fn bumping_to_the_open_version_changes_nothing() {
        let log = format!("{PREAMBLE}## [0.24.0] — unreleased\n\n- x\n");
        assert_eq!(
            open_changelog_section(&log, "0.24.0").as_deref(),
            Some(log.as_str())
        );
    }

    #[test]
    fn a_changelog_without_sections_is_refused() {
        assert!(open_changelog_section(PREAMBLE, "0.25.0").is_none());
    }

    const SAMPLE: &str = "
[workspace.package]
version     = \"0.9.0\"
authors     = [\"hupe1980\"]

[workspace.dependencies]
edi-energy       = { path = \"crates/edi-energy\", version = \"0.9\" }
mako-engine      = { path = \"crates/mako-engine\", version = \"0.9\" }
mako-markt       = { path = \"crates/mako-markt\", version = \"0.9\" }
grid-billing     = { path = \"crates/grid-billing\", version = \"0.9\" }
eeg-billing      = { path = \"crates/eeg-billing\", version = \"0.9\" }
mako-wim         = { path = \"crates/mako-wim\", version = \"0.9\" }
mako-service     = { path = \"crates/mako-service\", version = \"0.9\" }
invoic-checker   = { path = \"crates/invoic-checker\", version = \"0.9\" }
mako-pruefung    = { path = \"crates/mako-pruefung\", version = \"0.9\" }
energy-billing   = { path = \"crates/energy-billing\", version = \"0.9\" }
serde            = { version = \"1\", features = [\"derive\"] }
";

    #[test]
    fn bumps_package_version() {
        let out = replace_first_version_field(SAMPLE, "0.10.0").unwrap();
        assert!(out.contains("version     = \"0.10.0\""), "{out}");
        assert!(!out.contains("0.9.0"));
    }

    #[test]
    fn bumps_dep_version_aligned() {
        let out = replace_dep_version(SAMPLE, "mako-engine", "0.10").unwrap();
        assert!(out.contains("version = \"0.10\""), "{out}");
        assert!(out.contains("serde            = { version = \"1\""));
    }

    #[test]
    fn full_bump() {
        let v1 = replace_first_version_field(SAMPLE, "0.10.0").unwrap();
        let v2 = replace_dep_version(&v1, "mako-engine", "0.10").unwrap();
        let v3 = replace_dep_version(&v2, "grid-billing", "0.10").unwrap();
        let v4 = replace_dep_version(&v3, "energy-billing", "0.10").unwrap();
        assert!(v4.contains("version     = \"0.10.0\""), "{v4}");
        assert!(
            v4.contains("mako-engine      = { path = \"crates/mako-engine\", version = \"0.10\""),
            "{v4}"
        );
        assert!(
            v4.contains("grid-billing     = { path = \"crates/grid-billing\", version = \"0.10\""),
            "{v4}"
        );
        assert!(v4.contains("serde            = { version = \"1\""));
    }

    /// A member pinning a sibling's version itself is what step 3 refuses: the
    /// root bump cannot reach it, and the stale pin surfaces only at publish.
    #[test]
    fn a_member_pinning_a_sibling_version_is_reported() {
        let manifest = "[dependencies]\n\
             mako-engine  = { workspace = true }\n\
             mako-mabis   = { path = \"../mako-mabis\", version = \"0.18\" }\n\
             serde        = { version = \"1\" }\n";
        let hits = super::pinned_path_deps(manifest);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].starts_with("mako-mabis"));
    }

    /// A bare `path` (a service, never published) and a plain version are both
    /// fine — only the two together are unreachable by the bump.
    #[test]
    fn a_bare_path_or_a_plain_version_is_not_a_pin() {
        let manifest = "[dependencies]\n\
             mako-mabis   = { path = \"../../crates/mako-mabis\" }\n\
             serde        = { version = \"1\" }\n\
             # mako-old   = { path = \"../old\", version = \"0.1\" }\n";
        assert!(super::pinned_path_deps(manifest).is_empty());
    }

    #[test]
    fn the_workspace_package_version_is_read() {
        let src = "[workspace.package]\nversion     = \"0.38.0\"\nedition = \"2024\"\n";
        assert_eq!(first_version_field(src).as_deref(), Some("0.38.0"));
    }

    #[test]
    fn rejects_invalid_version() {
        let parts: Vec<&str> = "not-a-version".split('.').collect();
        let valid = parts.len() == 3 && parts.iter().all(|p| p.parse::<u64>().is_ok());
        assert!(!valid);
    }
}
