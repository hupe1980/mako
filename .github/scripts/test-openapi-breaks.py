"""Exercise the pull-request contract check with two real Git revisions."""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

CHECKER = Path(__file__).with_name("check-openapi-breaks.py").resolve()


def check_archive_pin(directory):
    binary = directory / "oasdiff"
    binary.write_bytes(b"fixture")
    with tarfile.open(directory / "oasdiff.tgz", "w:gz") as archive:
        archive.add(binary, arcname="oasdiff")
    binary.unlink()
    unpack = CHECKER.with_name("unpack-oasdiff.sh")
    result = subprocess.run(["bash", unpack], cwd=directory, capture_output=True, text=True)
    if result.returncode == 0 or binary.exists() or "FAILED" not in result.stdout:
        raise AssertionError(f"Unpinned archive: {result.stdout}{result.stderr}")


def exercise(repo, oasdiff):
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()

    def commit():
        git("add", "-A")
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
            "commit", "-qm", "Fixture")
        return git("rev-parse", "HEAD")

    def expect(success, *options, tool=oasdiff):
        check = subprocess.run(
            [sys.executable, CHECKER, base, "HEAD", "--oasdiff", tool, *options],
            cwd=repo, capture_output=True, text=True,
        )
        if (check.returncode == 0) != success:
            raise AssertionError(f"{options}: {check.stdout}{check.stderr}")

    git("init", "-q")
    doc = repo / "services/example/openapi.json"
    doc.parent.mkdir(parents=True)
    spec = {"openapi": "3.0.3", "info": {"title": "Receipt", "version": "1.0.0"},
            "paths": {"/receipt": {"get": {"responses": {"200": {"description": "Receipt"}}}}}}
    doc.write_text(json.dumps(spec))
    changelog = repo / "CHANGELOG.md"
    changelog.write_text("## [1.0.0]\n")
    base = commit()
    expect(True)
    desk = repo / "desk/openapi.json"
    desk.parent.mkdir()
    desk.write_bytes(doc.read_bytes())
    commit()
    expect(True)
    expect(False, tool=str(repo / "unavailable-oasdiff"))
    with tempfile.TemporaryDirectory() as directory:
        failing_checker = Path(directory) / "oasdiff"
        failing_checker.write_text('#!/bin/sh\ncase "$1" in validate) exit 0;; *) exit 2;; esac\n')
        failing_checker.chmod(0o755)
        expect(False, "--report-only", tool=str(failing_checker))
    renamed = repo / "services/renamed/openapi.json"
    renamed.parent.mkdir(parents=True)
    doc.rename(renamed)
    commit()
    expect(True, "--report-only")
    expect(False)
    renamed.rename(doc)
    commit()
    expect(True)
    spec["paths"].clear()
    doc.write_text(json.dumps(spec))
    commit()
    expect(False)
    expect(False, "--breaking-api")
    changelog.write_text("## [1.0.0]\n- **Breaking.** Remove GET /receipt.\n")
    commit()
    expect(True, "--breaking-api")
    doc.unlink()
    commit()
    expect(False)
    expect(True, "--breaking-api")
    desk.write_text("{}")
    commit()
    expect(False, "--breaking-api")
    desk.write_text("{")
    commit()
    expect(False, "--report-only")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--oasdiff", default="oasdiff")
    with tempfile.TemporaryDirectory() as directory:
        check_archive_pin(Path(directory))
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(directory), parser.parse_args().oasdiff)
