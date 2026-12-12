//! Workspace discovery and profile import through the CLI.

#[cfg(unix)]
mod import_profiles;

#[test]
fn standalone_guard_finds_the_workspace_without_cargo() {
    let unrelated = tempfile::tempdir().unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(unrelated.path())
        .env_remove("CARGO_MANIFEST_DIR")
        .args(["check-release-coverage", "--date", "2026-10-01"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("site states the profile span"));
}
