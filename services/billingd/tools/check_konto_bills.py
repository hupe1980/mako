"""Verify billingd charges and corrections against a pinned Konto checkout."""

import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

from deliver_sharing_evidence import evidence_history

BILLINGD = Path(__file__).resolve().parents[1]
KONTO = "c23cf38451a6935d4ebc3b9ab08ed14bab0b1412"  # v0.15.0
# Only the correction reference and the itemised fee change the resulting bills.
DIGESTS = {
    "correction": "sha256:9c989f8015bfc3b2b13a9a49c74b3aff38340c0f756dd750f939705fba7f1652",
    "not-subject": "sha256:e7d9dde121e2a15104f6c77c03609abee97a627379b05d30191306d9d71485d4",
}


def prepare(profiles):
    corpus = profiles / "golden/corpus.json"
    cases = json.loads(corpus.read_text())
    refs = {}
    for name in ("sharing", "reverse-charge", "correction", "not-subject"):
        suffix = "" if name == "sharing" else f".{name}"
        fixture = profiles / f"fixtures/rated-charge@1{suffix}.example.json"
        line = (BILLINGD / f"tests/fixtures/rating/{name}.json").read_bytes()
        original = json.loads(fixture.read_bytes())["client_reference"]
        refs[original] = json.loads(line)["client_reference"]
        fixture.write_bytes(line)

    # Keep Konto's account, document split, preceding invoice and household intact.
    for case in cases["cases"]:
        for bill in case["documents"]:
            for entry in [bill, *bill.get("preceding", [])]:
                if "charges" in entry:
                    entry["charges"] = [refs[key] for key in entry["charges"]]
        if case["name"] in DIGESTS:
            case["documents"][1]["digest"] = DIGESTS[case["name"]]
    corpus.write_text(json.dumps(cases))


@contextmanager
def postgres():
    # The upstream suite clears tables. Only expose a database created by this run.
    container = subprocess.check_output([
        "docker", "run", "--rm", "-d", "-p", "127.0.0.1::5432",
        "-e", "POSTGRES_PASSWORD=fixture", "postgres:17-alpine",
    ], text=True).strip()
    try:
        port = subprocess.check_output(
            ["docker", "port", container, "5432/tcp"], text=True
        ).strip().rsplit(":", 1)[1]
        for _ in range(60):
            if subprocess.run(["docker", "exec", container, "pg_isready", "-q",
                               "-h", "127.0.0.1", "-U", "postgres"], check=False).returncode == 0:
                yield f"postgres://postgres:fixture@127.0.0.1:{port}/postgres"
                return
            time.sleep(1)
        raise TimeoutError("Konto test PostgreSQL did not become ready")
    finally:
        subprocess.run(["docker", "stop", container], check=True)


def check(repo, with_postgres):
    archive = subprocess.check_output(["git", "-C", repo, "archive", KONTO])
    with tempfile.TemporaryDirectory() as work:
        with tarfile.open(fileobj=io.BytesIO(archive)) as files:
            files.extractall(work, filter="data")
        prepare(Path(work) / "services/kontod/tests/profiles")
        revisions = Path(work) / "services/kontod/tests/fixtures/revisions.json"
        result = subprocess.run(
            ["cargo", "test", "--locked", "-p", "billingd", "--all-features", "--lib",
             "rating::tests::konto_revision_fixture", "--", "--ignored", "--exact", "--nocapture"],
            stdout=subprocess.PIPE, text=True,
            cwd=BILLINGD, env={**os.environ, "MAKO_KONTO_REVISIONS": str(revisions)}, check=True,
        )
        [fixture] = [line.removeprefix("KONTO_FIXTURE=") for line in result.stdout.splitlines()
                     if line.startswith("KONTO_FIXTURE=")]
        data = json.loads(fixture)
        steps = [data["original"], *data["corrections"]]
        documents = {step["charge"]["client_reference"]: json.dumps(step["evidence"]) for step in steps}
        if list(evidence_history(next(reversed(documents)), documents.__getitem__)) != list(documents.items()):
            raise ValueError("the sender must deliver every position in booking order")
        tests = revisions.parents[1]
        revisions.with_name("mako.json").write_text(fixture)
        suite = (tests / "corrections.rs").read_text().replace("fixtures/revisions.json", "fixtures/mako.json")
        check = (BILLINGD / "tools/konto_revisions.rs").read_text()
        (tests / "mako_revisions.rs").write_text(suite + "\n" + check)
        env = os.environ.copy()
        env.pop("KONTO_TEST_POSTGRES", None)
        target = Path(env.get("CARGO_TARGET_DIR", BILLINGD.parents[1] / "target/konto")).resolve()
        env["CARGO_TARGET_DIR"] = str(target)

        def run(binary, *names, skip=None):
            filters = ["--skip", skip] if skip else ["--exact", *names]
            result = subprocess.run(
                ["cargo", "test", "--locked", "-p", "kontod", "--test", binary,
                 "--", "--format", "pretty", *filters],
                cwd=work, env=env, text=True, stdout=subprocess.PIPE, check=False,
            )
            print(result.stdout, flush=True)
            result.check_returncode()
            for name in names:
                if f"test {name} ... ok" not in result.stdout.splitlines():
                    raise RuntimeError(f"Konto test did not pass: {binary}/{name}")

        signed = "signed_mako_revisions_keep_each_position"
        upstream = "the_correction_scenarios_on_postgres"
        run("profiles", "golden::every_golden_bill_reproduces_its_digest")
        run("corrections", "a_retry_after_a_timeout_is_stored_once",
            "a_correction_retried_at_once_is_stored_once",
            "a_signed_revision_sent_twice_at_once", skip=upstream)
        run("mako_revisions", "readings_revised_again_and_again", signed,
            "mako_reprices_the_revised_quantity")
        sites = "the_site_scenarios_on_postgres"
        run("sites", "the_engine_traces_each_claim_to_its_own_charges",
            "one_of_two_sites_is_suspended_and_completed", skip=sites)
        if with_postgres:
            with postgres() as url:
                env["KONTO_TEST_POSTGRES"] = url
                run("corrections", upstream)
                run("sites", sites)
            with postgres() as url:
                env["KONTO_TEST_POSTGRES"] = url
                run("mako_revisions", signed)

            charges = Path(work) / "feed-in-charges.json"
            subprocess.run(
                ["cargo", "test", "--locked", "-p", "einsd", "--test", "it", "--",
                 "--ignored", "--exact",
                 "settlement_integration::feed_in_rated_charges_preserve_vat_and_never_repeat_a_credit"],
                cwd=BILLINGD, env={**os.environ, "MAKO_TEST_FEED_IN_CHARGES": str(charges)}, check=True,
            )
            subprocess.run(
                [sys.executable, BILLINGD.parent / "einsd/tests/konto_payout.py",
                 target / "debug/kontod", charges, Path(work) / "deploy/demo/compose.yaml"],
                check=True,
            )


if __name__ == "__main__":
    check(sys.argv[1], "--postgres" in sys.argv[2:])
