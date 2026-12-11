"""One local folder is sufficient to check an exchange without assuming a receipt."""

import json

from conftest import LF_ID, NB_ID, ON, utilmd_interchange
from makotest import build_answer, build_interchange
from makotest.cli import main


def test_first_look_checks_both_parties_and_each_transaction(tmp_path, capsys):
    request = utilmd_interchange()
    (tmp_path / "request").write_bytes(request)
    answer = build_answer(request, 55002, on=ON, references=[("TN", "VORGANG-1")])
    path = tmp_path / "reply.edi"

    def check():
        code = main(["first-look", str(tmp_path)])
        return code, json.loads(capsys.readouterr().out)

    code, report = check()
    assert code == 1
    assert report["requests"][0]["status"] == "no_reply_in_folder"

    path.write_bytes(build_interchange(LF_ID, NB_ID, "a", [answer], on=ON))
    assert check()[1]["requests"][0]["status"] == "no_reply_in_folder"
    path.write_bytes(build_interchange(NB_ID, LF_ID, "a", [answer], on=ON))
    _, report = check()
    assert report["requests"][0]["reply"]["file"] == "reply.edi"
    assert report["late_replies"] == "unknown"
    (tmp_path / "duplicate").write_bytes(path.read_bytes())
    assert check()[1]["requests"][0]["status"] == "ambiguous"
    (tmp_path / "invalid").write_bytes(b"bad")
    code, report = check()
    assert code == 1
    assert (
        next(f for f in report["files"] if f["file"] == "invalid")["status"] == "invalid"
    )


def test_first_look_cannot_date_a_bare_message(tmp_path, capsys):
    from makotest import build_utilmd

    (tmp_path / "bare").write_bytes(build_utilmd(55001, LF_ID, NB_ID, on=ON))
    assert main(["first-look", str(tmp_path)]) == 2
    assert (
        json.loads(capsys.readouterr().out)["files"][0]["reason"]
        == "missing_profile_date"
    )


def test_incumbent_inquiry_is_a_paired_exchange():
    from makotest import ablehnung_pid, bestaetigung_pid

    assert (bestaetigung_pid(55010), ablehnung_pid(55010)) == (55011, 55012)
