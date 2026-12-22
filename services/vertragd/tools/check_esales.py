"""Qualify signed vertragd outbox events against the umbrella profiles and esales."""

from collections import defaultdict
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parents[2]
ESALES = "7688bc2d9f55b195127efcafa6661d016145013a"
SCENARIOS = [
    "public_sites_bind_the_exact_account", "a_widerruf_sent_on_the_last_day",
    "one_frozen_offer", "erasure_waits", "a_second_order_for_the_same_kunde", "notice_dates_distinguish",
    "an_issuable_notice", "the_cloudevent_notice", "an_ersatzversorgung_opens_one_contract",
]


def validate(fixtures, directory, checker):
    groups = defaultdict(list)
    states = set()
    retention = set()
    for path in sorted(fixtures.glob("*.json")):
        event = json.loads(json.loads(path.read_bytes())["body"])
        data = event["data"]
        profile = data["profile"]
        if profile == "order@1":
            states.add(data["state"])
        if profile == "erasure@1":
            retention.add(bool(data.get("retained")))
        if event["dataschema"] != "urn:open-utility-stack:" + profile.replace("@", ":"):
            raise ValueError(f"{path.name}: profile and dataschema disagree")
        payload = directory / path.name
        payload.write_text(json.dumps(data))
        groups[profile].append(payload)
    expected = {"order@1", "product-lifecycle@1", "product-notice@1", "erasure@1"}
    if set(groups) != expected:
        raise ValueError(f"Expected {sorted(expected)}. Received {sorted(groups)}. Check Docker.")
    if retention != {False, True}:
        raise ValueError("Expected erasure events with and without retained correspondence")
    missing = {"held", "partial", "completed", "failed", "rejected"} - states
    if missing:
        raise ValueError(f"Missing order outcomes: {sorted(missing)}")
    for profile, paths in sorted(groups.items()):
        subprocess.run(["uv", "run", checker, profile, *paths], check=True)
        print(f"{profile}: {len(paths)} validated", flush=True)


def check(repo, stack):
    archive = subprocess.check_output(["git", "-C", repo, "archive", ESALES])
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        consumer = root / "esales"
        with tarfile.open(fileobj=io.BytesIO(archive)) as files:
            files.extractall(consumer, filter="data")
        fixtures = root / "events"
        fixtures.mkdir()
        env = dict(os.environ, MAKO_SALES_FIXTURES=str(fixtures))
        subprocess.run([
            "cargo", "test", "--locked", "--all-features", "-p", "vertragd",
            "--test", "it", "--", *SCENARIOS, "--include-ignored", "--test-threads=1",
        ], cwd=ROOT, env=env, check=True)
        validate(fixtures, root, Path(stack).resolve() / "contracts/check.py")
        test = consumer / "services/customerd/tests/mako_inbox.rs"
        test.write_bytes((TOOLS / "mako_inbox.rs").read_bytes())
        env["CARGO_TARGET_DIR"] = str(ROOT / "target/esales")
        env.pop("RUSTFLAGS", None)
        subprocess.run([
            "just", "with-test-db", "", "cargo", "test", "--locked", "-p", "customerd", "--test", "mako_inbox",
            "--", "--nocapture",
        ], cwd=consumer, env=env, check=True)


if __name__ == "__main__":
    check(*sys.argv[1:])
