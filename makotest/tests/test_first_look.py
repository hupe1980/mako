"""One local folder is sufficient to check an exchange without assuming a receipt."""

import gzip
import json

import pytest

from conftest import LF_ID, NB_ID, ON, utilmd_interchange
from makotest import build_answer, build_interchange, build_skeleton, validate_edifact
from makotest.cli import main
from makotest.generators import ArchiveGenerator
from makotest.generators.archive import FAULTS

#: How first-look names each fault the generator plants.
REPORTED_AS = {
    "wrong_check_digit": "rule",
    "broken_segment": "unreadable",
    "missing_reply": "missing_reply",
    "duplicate": "duplicate",
    "format_version": "format_version",
}


def look(folder, capsys):
    code = main(["first-look", str(folder), "--json"])
    return code, json.loads(capsys.readouterr().out)


@pytest.mark.parametrize("seed", range(5))
def test_every_planted_fault_is_reported_once_and_nothing_else(tmp_path, capsys, seed):
    archive = ArchiveGenerator(seed).write(tmp_path / "archive")
    manifest = json.loads((archive / "manifest.json").read_text(encoding="utf-8"))
    planted = {(REPORTED_AS[p["fault"]], p["file"]) for p in manifest["planted"]}
    assert len(planted) == len(REPORTED_AS) == len(FAULTS)

    code, report = look(archive / "faulty", capsys)
    assert code == 1
    assert sorted((p["kind"], p["file"]) for p in report["problems"]) == sorted(planted)
    assert report["undecided"] == []

    code, report = look(archive / "clean", capsys)
    assert (code, report["problems"], report["undecided"]) == (0, [], [])


def test_the_archive_is_reproducible_and_covers_every_message_type():
    generator = ArchiveGenerator(3)
    assert generator.clean() == ArchiveGenerator(3).clean()
    assert generator.clean() != ArchiveGenerator(4).clean()
    written = {path.split("/")[1].split("_")[0] for path in generator.clean()}
    assert written == set(generator.coverage())
    assert len(written) == 17


def test_the_text_report_names_the_fault_the_file_and_the_next_step(tmp_path, capsys):
    archive = ArchiveGenerator(7).write(tmp_path / "archive")
    _, planted = ArchiveGenerator(7).faulty()
    assert main(["first-look", str(archive / "faulty")]) == 1
    text = capsys.readouterr().out
    assert "5 problems" in text
    assert text.count("→") == 5
    for fault in planted:
        assert fault.file in text
    assert "no Frist is judged" in text
    wrong = next(p for p in planted if p.fault == "wrong_check_digit")
    assert wrong.detail.split()[-1] in text
    stamp = wrong.file.split("_")[-2]
    day = f"{stamp[:4]}-{stamp[4:6]}-{stamp[6:]}"
    command = ["validate", str(archive / "faulty" / wrong.file), "--on", day]
    assert main([*command, "--for-sending"]) == 1


def test_first_look_checks_both_parties_and_each_transaction(tmp_path, capsys):
    request = utilmd_interchange()
    (tmp_path / "request").write_bytes(request)
    answer = build_answer(request, 55002, on=ON, references=[("TN", "VORGANG-1")])
    path = tmp_path / "reply.edi"

    code, report = look(tmp_path, capsys)
    assert code == 1
    assert report["requests"][0]["status"] == "no_reply_in_folder"

    path.write_bytes(build_interchange(LF_ID, NB_ID, "a", [answer], on=ON))
    assert look(tmp_path, capsys)[1]["requests"][0]["status"] == "no_reply_in_folder"
    path.write_bytes(build_interchange(NB_ID, LF_ID, "a", [answer], on=ON))
    _, report = look(tmp_path, capsys)
    assert report["requests"][0]["reply"]["file"] == "reply.edi"
    assert report["late_replies"] == "unknown"

    second = tmp_path / "second.edi"
    second.write_bytes(build_interchange(NB_ID, LF_ID, "b", [answer], on=ON))
    code, report = look(tmp_path, capsys)
    assert code == 2
    assert report["requests"][0]["status"] == "ambiguous"


def test_a_repeated_file_is_named_and_leaves_the_pairing_intact(tmp_path, capsys):
    request = utilmd_interchange()
    answer = build_answer(request, 55002, on=ON, references=[("TN", "VORGANG-1")])
    reply = build_interchange(NB_ID, LF_ID, "a", [answer], on=ON)
    for name, data in {"request": request, "reply": reply, "reply-2": reply}.items():
        (tmp_path / name).write_bytes(data)
    code, report = look(tmp_path, capsys)
    assert code == 1
    assert [(p["kind"], p["of"]) for p in report["problems"]] == [("duplicate", "reply")]
    assert report["requests"][0]["status"] == "reply_present"


def test_one_reference_on_two_different_files_is_named(tmp_path, capsys):
    """Allgemeine Festlegungen 6.1d, UNB DE0020 (S. 51)."""
    for pid in (13025, 13009):
        message = build_skeleton("MSCONS", LF_ID, NB_ID, on=ON, pruefidentifikator=pid)
        (tmp_path / str(pid)).write_bytes(
            build_interchange(LF_ID, NB_ID, "SAME", [message], on=ON)
        )
    _, report = look(tmp_path, capsys)
    assert "reused_reference" in {p["kind"] for p in report["problems"]}


def test_an_edition_this_build_lacks_is_no_accusation(tmp_path, capsys):
    message = build_skeleton("MSCONS", LF_ID, NB_ID, on=ON, pruefidentifikator=13025)
    older = message.replace(b":UN:2.4c", b":UN:2.4a")
    assert older != message
    past = tmp_path / "past"
    past.write_bytes(build_interchange(LF_ID, NB_ID, "A", [older], on="2024-04-14"))
    with pytest.raises(LookupError) as raised:
        validate_edifact(past.read_bytes())
    assert (raised.value.message_type, raised.value.release) == ("MSCONS", "2.4a")
    code, report = look(tmp_path, capsys)
    assert (code, report["problems"]) == (2, [])
    assert report["undecided"][0]["kind"] == "no_edition"

    # Sent today, the same edition is a cutover the sender missed.
    past.write_bytes(build_interchange(LF_ID, NB_ID, "A", [older], on=ON))
    code, report = look(tmp_path, capsys)
    assert (code, report["problems"][0]["kind"]) == (1, "format_version")


def test_subfolders_and_compressed_files_are_read(tmp_path, capsys):
    (tmp_path / "2026-04").mkdir()
    (tmp_path / "2026-04" / "a.txt.gz").write_bytes(gzip.compress(utilmd_interchange()))
    (tmp_path / "2026-04" / "b.txt.gz").write_bytes(b"\x1f\x8bcut")
    (tmp_path / ".DS_Store").write_bytes(b"skipped")
    _, report = look(tmp_path, capsys)
    assert [f["file"] for f in report["files"]] == [
        "2026-04/a.txt.gz",
        "2026-04/b.txt.gz",
    ]
    assert {p["kind"] for p in report["problems"]} == {"unreadable", "missing_reply"}


def test_first_look_cannot_date_a_bare_message(tmp_path, capsys):
    from makotest import build_utilmd

    (tmp_path / "bare").write_bytes(build_utilmd(55001, LF_ID, NB_ID, on=ON))
    code, report = look(tmp_path, capsys)
    assert code == 2
    assert report["files"][0]["reason"] == "missing_profile_date"


def test_an_existing_folder_is_never_written_into(tmp_path, capsys):
    assert main(["archive", str(tmp_path)]) == 2
    assert list(tmp_path.iterdir()) == []


def test_incumbent_inquiry_is_a_paired_exchange():
    from makotest import ablehnung_pid, bestaetigung_pid

    assert (bestaetigung_pid(55010), ablehnung_pid(55010)) == (55011, 55012)
