"""The command line.

The people debugging a real inbound message are not always the people writing
the tests, so the same answers have to be reachable from a shell. Exit status is
the contract: 0 when the answer is yes, 1 when it is no, 2 when the question was
malformed — a CI gate built on this command is decoration otherwise.
"""

import json
import subprocess
import sysconfig
from pathlib import Path

import pytest

from conftest import ON, utilmd_interchange
from makotest.cli import main


def run(capsys, *argv) -> tuple[int, str]:
    code = main(list(argv))
    return code, capsys.readouterr().out


def run_json(capsys, *argv) -> tuple[int, dict]:
    code, out = run(capsys, "--json", *argv)
    return code, json.loads(out)


@pytest.fixture
def anmeldung_file(tmp_path):
    path = tmp_path / "anmeldung.edi"
    path.write_bytes(utilmd_interchange())
    return str(path)


class TestValidate:
    def test_a_valid_interchange_exits_zero(self, capsys, anmeldung_file):
        code, out = run(capsys, "validate", anmeldung_file, "--on", ON)
        assert code == 0
        assert "valid on" in out
        assert "55001" in out

    def test_sender_checks_report_the_format_warning_without_changing_receiver_validity(
        self, capsys, tmp_path
    ):
        fixture = (
            Path(__file__).resolve().parents[2]
            / "crates/edi-energy/tests/fixtures"
            / "pricat/valid/pid_27001_2_1.edi"
        )
        args = ["validate", str(fixture), "--on", "2026-10-01"]
        assert run(capsys, *args, "--for-sending")[0] == 0
        path = tmp_path / "price.edi"
        path.write_bytes(fixture.read_bytes().replace(b"LIN+1++", b"LIN+2++"))
        args[1] = str(path)
        code, received = run_json(capsys, *args)
        assert code == 0 and received["valid"]
        code, sent = run_json(capsys, *args, "--for-sending")
        assert sent == received
        assert code == 1 and not sent["sendable"] and not sent["messages"][0]["sendable"]
        assert any(
            f["rule_id"].endswith("-911")
            for f in sent["messages"][0]["findings"]
            if f["rule_id"]
        )

    def test_installed_cli_returns_the_receiver_and_sender_verdicts(self, tmp_path):
        root = Path(__file__).resolve().parents[2]
        fixtures = root / "crates/edi-energy/tests/fixtures"
        price = (fixtures / "pricat/valid/pid_27001_2_1.edi").read_bytes()
        orders = (fixtures / "orders/valid/beispiel_17132_bestellung.edi").read_bytes()
        mixed = (
            root / "tools/mako-wasm/tests/fixtures/mixed-price-sheet.edi"
        ).read_bytes()
        path = tmp_path / "interchange.edi"
        command = Path(sysconfig.get_path("scripts")) / "makotest"
        for wire, receive_status, sender_status, members in [
            (price, 0, 0, [True]),
            (price.replace(b"LIN+1++", b"LIN+2++"), 0, 1, [False]),
            (mixed, 0, 1, [True, False]),
            (price[: price.index(b"UNZ+")], 1, 1, [True]),
            (price.replace(b"UNZ+1+1", b"UNZ+2+1"), 2, 2, []),
            (orders.replace(b"RFF+Z13:17132", b"RFF+Z13:17114"), 1, 1, [False]),
        ]:
            path.write_bytes(wire)
            for flags, status in [
                ([], receive_status),
                (["--for-sending"], sender_status),
            ]:
                result = subprocess.run(
                    [
                        str(command),
                        "--json",
                        "validate",
                        str(path),
                        "--on",
                        "2026-10-01",
                        *flags,
                    ],
                    capture_output=True,
                    text=True,
                    timeout=20,
                    check=False,
                )
                assert result.returncode == status, (wire, flags, result.stderr)
                if status == 2:
                    assert result.stderr and not result.stdout
                    continue
                report = json.loads(result.stdout)
                assert report["sendable"] == (sender_status == 0)
                assert [m["sendable"] for m in report["messages"]] == members
                if b"RFF+Z13:17114" in wire:
                    message = report["messages"][0]
                    assert not message["rules_applied"]
                    assert any(
                        f["rule_id"] == "AHB-UNKNOWN-PID" for f in message["findings"]
                    )

    def test_an_invalid_interchange_exits_one_and_names_the_rule(self, capsys, tmp_path):
        path = tmp_path / "bad.edi"
        path.write_bytes(utilmd_interchange(lokation="NOTAMELO"))
        code, out = run(capsys, "validate", str(path), "--on", ON)
        assert code == 1
        assert "INVALID" in out
        assert "SEM-UTILMD-LOKATIONS-ID" in out

    def test_a_vacuous_pass_exits_one(self, capsys, tmp_path):
        """A missing AHB column makes the CLI exit with status 1."""
        path = tmp_path / "vacuous.edi"
        path.write_bytes(utilmd_interchange(pid=56001))
        code, out = run(capsys, "validate", str(path), "--on", ON)
        assert code == 1
        assert "no AHB rules were applied" in out

    def test_the_json_report_names_an_unresolved_registration_condition(self, capsys):
        registration = (
            Path(__file__).resolve().parents[2]
            / "crates/edi-energy/tests/fixtures/utilmd/valid"
            / "beispiel_55001_lieferbeginn.edi"
        )
        code, payload = run_json(
            capsys, "validate", str(registration), "--on", "2026-10-01"
        )
        assert code == 0
        assert any(
            f["severity"] == "info" and "unreadable" in f.get("condition_causes", {})
            for f in payload["messages"][0]["findings"]
        )

    def test_the_json_report_carries_the_findings(self, capsys, tmp_path):
        path = tmp_path / "bad.edi"
        path.write_bytes(utilmd_interchange(lokation="NOTAMELO"))
        code, payload = run_json(capsys, "validate", str(path), "--on", ON)
        assert code == 1
        assert payload["valid"] is False
        assert payload["envelope"]["sender_qualifier"] == "14"
        rules = {f["rule_id"] for f in payload["messages"][0]["findings"]}
        assert "SEM-UTILMD-LOKATIONS-ID" in rules

    def test_unavailable_release_returns_a_diagnostic(self, tmp_path, capsys):
        path = tmp_path / "unavailable.edi"
        fixture = (
            Path(__file__).resolve().parents[2]
            / "crates/edi-energy/tests/fixtures/pricat/valid/pid_27001_2_1.edi"
        )
        path.write_bytes(fixture.read_bytes().replace(b":UN:2.1'", b":UN:UNKNOWN'"))
        assert main(["validate", str(path), "--on", "2026-10-01", "--for-sending"]) == 2
        assert "UNKNOWN" in capsys.readouterr().err

    def test_a_missing_file_is_a_usage_error_not_a_verdict(self, capsys, tmp_path):
        assert main(["validate", str(tmp_path / "nope.edi"), "--on", ON]) == 2

    def test_the_reference_date_is_required(self, anmeldung_file):
        with pytest.raises(SystemExit):
            main(["validate", anmeldung_file])


class TestFrist:
    def test_a_published_frist_is_reported_with_its_fundstelle(self, capsys):
        code, out = run(capsys, "frist", "55001")
        assert code == 0
        assert "11:00 on the 1. WT" in out
        assert "BK6-24-174" in out

    def test_a_same_day_window_is_not_reported_as_the_next_werktag(self, capsys):
        """„15:00 Uhr am ÜT" and „15:00 Uhr des 1. WT" share a clock time.

        Rendering the window from the clock time alone puts the Ersatz-/
        Grundversorgung Frist a full day late, and contradicts the due instant
        printed beside it.
        """
        code, out = run(capsys, "frist", "55013", "--received", "2026-03-02T09:00:00Z")
        assert code == 0
        assert "15:00 on the ÜT" in out
        assert "due 2026-03-02T15:00:00+01:00" in out

    def test_a_received_instant_resolves_the_deadline(self, capsys):
        code, payload = run_json(
            capsys, "frist", "55001", "--received", "2026-03-02T09:00:00Z"
        )
        assert code == 0
        assert payload["due_at"] == "2026-03-03T11:00:00+01:00"

    def test_an_unquantified_pid_exits_one(self, capsys):
        code, out = run(capsys, "frist", "44020")
        assert code == 1
        assert "unknown, not unbounded" in out


class TestIdentify:
    def test_a_valid_malo_is_classified(self, capsys):
        code, payload = run_json(capsys, "id", "51238696012")
        assert code == 0
        assert payload["kinds"] == ["marktlokation"]

    def test_a_marktpartner_id_reports_its_check_digit_schemes(self, capsys):
        code, payload = run_json(capsys, "id", "9900357000003")
        assert code == 0
        assert payload["authority"] == "BDEW"
        assert "bdew" in payload["check_digit_schemes"]

    def test_an_invented_marktpartner_id_says_every_partner_would_refuse_it(self, capsys):
        code, out = run(capsys, "id", "9900357000004")
        assert code == 0, "structurally it is a Marktpartner-ID"
        assert "NEITHER procedure" in out

    def test_an_eic_reports_its_object_type(self, capsys):
        code, payload = run_json(capsys, "id", "11XSWKIEL------G")
        assert code == 0
        assert payload["eic_type"] == "X"

    def test_nonsense_exits_one(self, capsys):
        code, _ = run(capsys, "id", "not-an-identifier")
        assert code == 1


class TestIntrospection:
    def test_pids_are_listed_for_the_active_profile(self, capsys):
        code, payload = run_json(
            capsys, "pids", "UTILMD", "--on", ON, "--sparte", "STROM"
        )
        assert code == 0
        assert payload["release"].startswith("S")
        assert 55001 in payload["pruefidentifikatoren"]
        assert all(55000 <= p <= 55999 for p in payload["pruefidentifikatoren"])

    def test_a_type_with_no_pids_exits_one(self, capsys):
        code, _ = run(capsys, "pids", "CONTRL")
        assert code == 1

    def test_an_unknown_type_is_a_usage_error(self):
        assert main(["pids", "NOSUCH"]) == 2

    def test_the_format_versions_are_listed(self, capsys):
        code, payload = run_json(capsys, "versions")
        assert code == 0
        assert all(v.startswith("FV") for v in payload["format_versions"])
