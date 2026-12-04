"""Exercise the pull-request contract check with two real Git revisions."""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

CHECKER = Path(__file__).with_name("check-openapi-breaks.py").resolve()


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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--oasdiff", default="oasdiff")
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(directory), parser.parse_args().oasdiff)
