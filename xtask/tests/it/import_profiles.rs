use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use serde_json::json;
use sha2::{Digest as _, Sha256};

const PIN: &str = include_str!("../../pdftotext-version").trim_ascii();
const DIR: &str = "aperak/fv20261001";

fn fixture() -> tempfile::TempDir {
    let tree = tempfile::tempdir().unwrap();
    let root = tree.path();
    let profiles = root.join("crates/edi-energy/profiles");
    let mirror = root.join("regulatories/bdew-mako");
    for dir in [&profiles, &mirror, &root.join("bin")] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(profiles.join("sources.json"), json!({"profiles": {DIR: {
        "release": "2.2", "valid_from": "2026-10-01", "ahb_version": "1.1", "mig": "mig.pdf", "ahb": "ahb.pdf"
    }}}).to_string()).unwrap();
    let bytes = b"the document being imported";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let entry = json!({"title": "fixture", "sha256": digest});
    fs::write(
        mirror.join("manifest.json"),
        json!({"files": {"mig.pdf": entry, "ahb.pdf": entry}}).to_string(),
    )
    .unwrap();
    for file in ["mig.pdf", "ahb.pdf"] {
        fs::write(mirror.join(file), bytes).unwrap();
    }
    tree
}

fn tool(root: &Path, name: &str, script: &str) {
    let path = root.join("bin").join(name);
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn import_error(root: &Path, args: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(root)
        .env("CARGO_MANIFEST_DIR", root.join("xtask"))
        .env("PATH", root.join("bin"))
        .arg("import-profiles")
        .args(args)
        .output()
        .unwrap();
    assert!(!result.status.success(), "{result:?}");
    String::from_utf8(result.stderr).unwrap()
}

#[test]
fn a_missing_failed_or_wrong_extractor_cannot_write_a_profile() {
    let tree = fixture();
    let root = tree.path();
    let args = ["--profile", DIR];
    for name in ["pdftotext", "pdftohtml"] {
        assert!(import_error(root, &args).contains(&format!("cannot run {name}")));
        for (probe, expected) in [
            ("exit 2".to_owned(), format!("{name} -v failed")),
            (
                "echo invalid >&2".to_owned(),
                format!("unrecognised {name} version"),
            ),
            (
                format!("echo '{name} version 0.1' >&2"),
                format!("{name} version 0.1"),
            ),
        ] {
            tool(root, name, &probe);
            assert!(import_error(root, &args).contains(&expected));
            assert!(!root.join("crates/edi-energy/profiles").join(DIR).exists());
        }
        tool(root, name, &format!("echo '{name} version {PIN}' >&2"));
    }
}

#[test]
fn replacing_a_mirror_file_after_hashing_cannot_change_the_extractor_input() {
    let tree = fixture();
    let root = tree.path();
    let pdf = root.join("regulatories/bdew-mako/mig.pdf");
    let original = fs::read(&pdf).unwrap();
    let grid = r#"<page width="200">
<word xMin="1" yMin="10" xMax="100" yMax="15">Nachrichtenstruktur</word>
<word xMin="1" yMin="20" xMax="150" yMax="25">0010 00003 FTX M M 1 1 0 Text</word>
<word xMin="1" yMin="30" xMax="100" yMax="35">Segmentlayout</word>
<word xMin="1" yMin="40" xMax="100" yMax="45">FTX+Z23+++Muster</word>
</page>"#;
    fs::write(root.join("grid.xml"), grid).unwrap();
    tool(
        root,
        "pdftotext",
        &format!(
            r#"if [ "$1" = -v ]; then echo 'pdftotext version {PIN}' >&2; exit 0; fi
echo replaced > regulatories/bdew-mako/mig.pdf
/bin/cat > grid-input
/bin/cat grid.xml"#
        ),
    );
    tool(
        root,
        "pdftohtml",
        &format!(
            r#"if [ "$1" = -v ]; then echo 'pdftohtml version {PIN}' >&2; exit 0; fi
/bin/cat > example-input
exit 2"#
        ),
    );
    let error = import_error(root, &["--check", "--profile", DIR]);
    assert!(error.contains("pdftohtml failed"), "{error}");
    assert_eq!(fs::read(root.join("grid-input")).unwrap(), original);
    assert_eq!(fs::read(root.join("example-input")).unwrap(), original);
    assert_ne!(fs::read(pdf).unwrap(), original);
    assert!(!root.join("crates/edi-energy/profiles").join(DIR).exists());
}
