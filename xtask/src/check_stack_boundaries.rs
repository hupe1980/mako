//! Published libraries expose domain types. The emitting service owns the stack profile.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;
use serde::Deserialize;

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    dependencies: Vec<Dependency>,
    manifest_path: PathBuf,
    publish: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
}

fn inspect(
    dir: &Path,
    root: &Path,
    marker: &Regex,
    findings: &mut Vec<String>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            inspect(&path, root, marker, findings)?;
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let source = std::fs::read_to_string(&path)?;
            for (index, line) in source.lines().enumerate() {
                if let Some(hit) = marker.find(line) {
                    let name = path.strip_prefix(root).unwrap_or(&path);
                    findings.push(format!(
                        "{}:{}: {}",
                        name.display(),
                        index + 1,
                        hit.as_str()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Check the resolved production graph, including feature-gated and target-specific clients.
fn validator_clients(root: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let output = Command::new("cargo")
        .args([
            "tree",
            "--locked",
            "--package",
            "edi-energy",
            "--all-features",
            "--target",
            "all",
            "--edges",
            "normal,build",
            "--prefix",
            "none",
            "--format",
            "{p}",
        ])
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    let packages = String::from_utf8(output.stdout)?;
    let clients: std::collections::BTreeSet<_> = packages
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| {
            matches!(
                *name,
                "reqwest"
                    | "hyper"
                    | "ureq"
                    | "surf"
                    | "sqlx-core"
                    | "sqlx"
                    | "postgres"
                    | "tokio-postgres"
                    | "rusqlite"
                    | "diesel"
                    | "slatedb"
                    | "mako-service"
            )
        })
        .map(|name| format!("edi-energy links {name}: resolve external facts in the service"))
        .collect();
    Ok(clients.into_iter().collect())
}

fn findings(root: &Path) -> Result<(usize, Vec<String>), Box<dyn Error>> {
    // Cargo resolves publish.workspace and registry lists for every workspace member.
    let output = Command::new("cargo")
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    let metadata: Metadata = serde_json::from_slice(&output.stdout)?;
    let marker = Regex::new(concat!(
        r"open-utility-stack|\bcontracts/(?:common/|profiles/|catalog\.toml|check\.py|README\.md)|",
        r"\b(?:appointment|bill(?:-section)?|collection-terms|erasure|flex-(?:offer|order|prognosis|register|request|settlement)|order|product-lifecycle|rated-charge)@[0-9]+\b"
    ))?;
    let mut count = 0;
    let mut hits = Vec::new();
    for package in metadata.packages {
        if package.publish.as_ref().is_some_and(Vec::is_empty) {
            continue;
        }
        if package.name == "edi-energy" {
            hits.extend(validator_clients(root)?);
        }
        if package.name == "energy-billing"
            && package
                .dependencies
                .iter()
                .any(|dep| dep.name == "eeg-billing")
        {
            hits.push(
                "energy-billing depends on eeg-billing: einsd owns statutory feed-in settlement"
                    .into(),
            );
        }
        if package.name == "mako-as4" {
            for dep in &package.dependencies {
                if matches!(
                    dep.name.as_str(),
                    "edi-energy" | "redispatch-xml" | "entsoe-edi"
                ) {
                    hits.push(format!("mako-as4 depends on {}: compose the document and transport in the submitting application", dep.name));
                }
            }
        }
        let src = package
            .manifest_path
            .parent()
            .ok_or("missing crate directory")?
            .join("src");
        inspect(&src, root, &marker, &mut hits)?;
        count += 1;
    }
    hits.sort();
    Ok((count, hits))
}

pub fn run(root: &Path) -> Result<(), Box<dyn Error>> {
    let (count, hits) = findings(root)?;
    if !hits.is_empty() {
        return Err(format!("package boundary violations:\n{}", hits.join("\n")).into());
    }
    println!("check-stack-boundaries: {count} published libraries keep stack bindings in services");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_findings(root: &Path) -> (usize, Vec<String>) {
        assert!(
            Command::new("cargo")
                .args(["generate-lockfile", "--offline"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        findings(root).unwrap()
    }

    #[test]
    fn validator_clients_include_aliased_transitive_dependencies_but_exclude_test_tools() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers=[\"edi-energy\",\"directory\",\"reqwest\"]\nresolver=\"3\"",
        )
        .unwrap();
        for (name, deps) in [
            (
                "edi-energy",
                "[dependencies]\ndirectory = { path = '../directory', optional = true }",
            ),
            (
                "directory",
                "[dependencies]\ntransport = { package='reqwest', path='../reqwest' }",
            ),
            ("reqwest", ""),
        ] {
            let dir = root.join(name);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/lib.rs"), "").unwrap();
            std::fs::write(
                dir.join("Cargo.toml"),
                format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n{deps}"),
            )
            .unwrap();
        }
        let (_, hits) = fixture_findings(root);
        assert_eq!(
            hits,
            ["edi-energy links reqwest: resolve external facts in the service"]
        );
        let manifest = root.join("edi-energy/Cargo.toml");
        let text = std::fs::read_to_string(&manifest)
            .unwrap()
            .replace("[dependencies]", "[dev-dependencies]")
            .replace(", optional = true", "");
        std::fs::write(manifest, text).unwrap();
        assert!(fixture_findings(root).1.is_empty());
    }

    #[test]
    fn separated_libraries_cannot_restore_the_dependency_under_an_alias() {
        for (consumer, dependency) in [
            ("mako-as4", "entsoe-edi"),
            ("energy-billing", "eeg-billing"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            std::fs::write(
                root.join("Cargo.toml"),
                format!("[workspace]\nmembers = [{consumer:?}, {dependency:?}]\nresolver = '3'\n"),
            )
            .unwrap();
            for name in [consumer, dependency] {
                let dir = root.join(name);
                std::fs::create_dir_all(dir.join("src")).unwrap();
                std::fs::write(dir.join("src/lib.rs"), "").unwrap();
                std::fs::write(
                    dir.join("Cargo.toml"),
                    format!("[package]\nname = {name:?}\nversion = '0.1.0'\nedition = '2024'\n"),
                )
                .unwrap();
            }
            let manifest = root.join(consumer).join("Cargo.toml");
            let mut source = std::fs::read_to_string(&manifest).unwrap();
            source.push_str(&format!("[dependencies]\naliased = {{ package = {dependency:?}, path = '../{dependency}', optional = true }}\n"));
            std::fs::write(manifest, source).unwrap();
            let (_, hits) = fixture_findings(root);
            assert_eq!(hits.len(), 1);
            assert!(hits[0].contains(&format!("{consumer} depends on {dependency}")));
        }
    }

    #[test]
    fn cargo_publication_policy_selects_the_sources_including_comments() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"domain\",\"daemon\",\"standalone\"]\nresolver = \"3\"\n[workspace.package]\npublish = false\n").unwrap();
        for (name, policy, source) in [
            (
                "domain",
                "publish = [\"crates-io\"]",
                "//! rated-charge@1\n//! contracts/common/digest.md\n//! urn:open-utility-stack:order:1",
            ),
            (
                "daemon",
                "publish.workspace = true",
                "//! product-lifecycle@1",
            ),
            (
                "standalone",
                "",
                "//! Domain types for market communication.",
            ),
        ] {
            let dir = root.join(name);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("Cargo.toml"), format!("[package]\nname = {name:?}\nversion = \"0.1.0\"\nedition = \"2024\"\n{policy}\n")).unwrap();
            std::fs::write(dir.join("src/lib.rs"), source).unwrap();
        }
        let (packages, hits) = findings(&root).unwrap();
        assert_eq!(packages, 2);
        assert_eq!(hits.len(), 3);
        assert!(hits.iter().all(|hit| hit.starts_with("domain/src/lib.rs:")));
        std::fs::write(root.join("domain/src/lib.rs"), "//! Domain rating facts.").unwrap();
        assert!(findings(&root).unwrap().1.is_empty());
    }
}
