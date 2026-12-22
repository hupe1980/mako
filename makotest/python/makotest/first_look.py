"""Offline inspection of a folder of EDIFACT files.

The default output is for a person: what is wrong, where, and what to do about
it. `--json` carries the same problems with every file and request behind them.
"""

from __future__ import annotations

import gzip
import json
import sys
import textwrap
from collections import Counter, defaultdict
from collections.abc import Iterator
from datetime import date
from pathlib import Path
from typing import Any

from ._native import (
    ablehnung_pid,
    bestaetigung_pid,
    format_versions,
    release_for,
    validate_edifact,
)

#: What each kind of problem is called, and what to do about it.
KINDS = {
    "unreadable": (
        "File cannot be read as EDIFACT",
        "Compare it with the sender's original; a cut or edited file looks like this.",
    ),
    "format_version": (
        "Wrong format version for the send date",
        "Check which side missed the cutover, and exchange the message again in the "
        "edition in force.",
    ),
    "rule": (
        "Message breaks a MIG, AHB or format rule",
        "Correct the named place at the source. `makotest validate FILE --on "
        "SEND_DATE --for-sending` judges the whole message.",
    ),
    "duplicate": (
        "Same file twice",
        "Process it once. A resend with the same reference is allowed, a second "
        "booking is not.",
    ),
    "reused_reference": (
        "Interchange reference used for two different files",
        "The sender has to number its files uniquely (Allgemeine Festlegungen 6.1d, "
        "UNB DE0020, S. 51).",
    ),
    "missing_reply": (
        "Request without a reply in this folder",
        "Look for the reply outside the folder first, then ask the receiver.",
    ),
    "no_edition": (
        "Older than the editions this version of makotest carries",
        "These files are not judged. Their own edition's MIG and AHB would be needed.",
    ),
    "undated": (
        "No send date in the file",
        "Pass `--on YYYY-MM-DD` to choose the edition.",
    ),
    "unidentified": (
        "No AHB column applies",
        "Check the Prüfidentifikator in the message.",
    ),
    "ambiguous_reply": (
        "Request and reply cannot be paired one to one",
        "Several messages carry the same Vorgangsnummer. Compare them by hand.",
    ),
}

#: Kinds that leave the inspection open and name no fault.
UNDECIDED = frozenset({"no_edition", "undated", "unidentified", "ambiguous_reply"})

#: How much a compressed file may unpack to.
_MAX_UNPACKED = 256 * 1024 * 1024


def run(folder: Path, on: str | None, as_json: bool = False) -> int:
    try:
        if on is not None and date.fromisoformat(on).isoformat() != on:
            raise ValueError
        if not folder.is_dir():
            raise ValueError
        paths = sorted(_files_in(folder))
    except (OSError, ValueError):
        if as_json:
            print(json.dumps({"status": "unknown", "reason": "invalid_folder_or_date"}))
        else:
            print(
                f"makotest: {folder} is no readable folder, or --on is no date",
                file=sys.stderr,
            )
        return 2

    report = inspect(folder, paths, on)
    if as_json:
        print(json.dumps(report, ensure_ascii=False, indent=2))
    else:
        print(_render(folder, report))
    if report["problems"]:
        return 1
    return 2 if report["undecided"] or not report["files"] else 0


def _files_in(folder: Path) -> Iterator[Path]:
    for path in folder.rglob("*"):
        hidden = any(part.startswith(".") for part in path.relative_to(folder).parts)
        if not hidden and not path.is_symlink() and path.is_file():
            yield path


def _read(path: Path) -> bytes:
    if path.suffix != ".gz":
        return path.read_bytes()
    with gzip.open(path) as file:
        data = file.read(_MAX_UNPACKED + 1)
    if len(data) > _MAX_UNPACKED:
        raise OSError("unpacks to more than 256 MiB")
    return data


def inspect(folder: Path, paths: list[Path], on: str | None) -> dict[str, Any]:
    """The whole report; `problems` and `undecided` are what a reader acts on."""
    files: list[dict[str, Any]] = []
    noted: list[dict[str, Any]] = []
    requests: list[tuple[dict[str, Any], tuple, tuple[int, ...]]] = []
    originals: Counter = Counter()
    replies: defaultdict[tuple, list[dict[str, Any]]] = defaultdict(list)
    seen: dict[bytes, str] = {}
    references: dict[tuple[str, str], str] = {}

    def note(kind: str, file: str, text: str, **where: Any) -> None:
        noted.append({"kind": kind, "file": file, "text": text, **where})

    for path in paths:
        name = path.relative_to(folder).as_posix()
        entry: dict[str, Any] = {"file": name}
        files.append(entry)
        try:
            raw = _read(path)
        except (OSError, EOFError) as error:
            entry.update(status="unknown", reason="unreadable_file")
            note("unreadable", name, str(error))
            continue
        # A repeated file is one exchange: judged once, paired once.
        if raw in seen:
            entry.update(status="duplicate", of=seen[raw])
            note("duplicate", name, f"identical to {seen[raw]}", of=seen[raw])
            continue
        seen[raw] = name
        try:
            report = validate_edifact(raw, on)
        except LookupError as error:
            kind, release = (
                getattr(error, "message_type", None),
                getattr(error, "release", None),
            )
            if kind is None:
                entry.update(status="unknown", reason="missing_profile_date")
                note("undated", name, "a message without its interchange envelope")
                continue
            day: str = error.on  # type: ignore[attr-defined]
            if expected := _edition_in_force(kind, release, day):
                entry.update(status="invalid", reason="wrong_format_version", on=day)
                note("format_version", name, expected)
                continue
            entry.update(status="unknown", reason="no_edition_for_date", on=day)
            first = next(
                v.removeprefix("FV")
                for v in format_versions()
                if release_for(kind, v.removeprefix("FV"), _sparte(kind, release))
            )
            note(
                "no_edition", name, f"{kind} {release}; {kind} is carried from {first} on"
            )
            continue
        except ValueError as error:
            entry.update(status="invalid", reason="edifact_validation_failed")
            note("unreadable", name, str(error).removeprefix("EDIFACT parse failed: "))
            continue

        envelope = report.envelope
        day = on or (envelope.transmission_date if envelope else None)
        entry.update(
            status="valid" if report.is_valid else "invalid", on=day, messages=[]
        )
        if envelope:
            entry.update(sender=envelope.sender_id, receiver=envelope.receiver_id)
            reference = (envelope.sender_id, envelope.control_ref)
            first = references.setdefault(reference, name)
            if first != name:
                note(
                    "reused_reference",
                    name,
                    f"{envelope.sender_id} used {envelope.control_ref} in {first} too",
                    of=first,
                )
        for msg in report.messages:
            pid = msg.pruefidentifikator
            where = {"message": msg.index, "reference": msg.message_ref, "pid": pid}
            found = [f for f in msg.findings if f.severity != "info"]
            entry["messages"].append(
                where
                | {
                    "message_type": msg.message_type,
                    "release": msg.release,
                    "valid": msg.is_valid,
                    "rules_applied": msg.rules_applied,
                    "findings": [
                        {
                            "severity": f.severity,
                            "rule_id": f.rule_id,
                            "position": f.position,
                            "segment": f.segment_text,
                            "message": f.message,
                        }
                        for f in found
                    ],
                    "undecided_conditions": len(msg.findings) - len(found),
                }
            )
            for f in found:
                note(
                    "rule",
                    name,
                    f.message,
                    rule=f.rule_id,
                    position=f.position,
                    segment=f.segment_text,
                    **where,
                )
            if day and (
                expected := _edition_in_force(msg.message_type, msg.release, day)
            ):
                note("format_version", name, expected, **where)
            if entry["status"] == "valid" and not msg.rules_applied:
                entry.update(status="unknown", reason="no_applicable_ahb_column")
                note(
                    "unidentified",
                    name,
                    f"{msg.message_type} {pid or ''}".strip(),
                    **where,
                )
            if (
                msg.message_type != "UTILMD"
                or not pid
                or not envelope
                or not msg.document_code
            ):
                continue
            sender = (envelope.sender_id, envelope.sender_qualifier)
            receiver = (envelope.receiver_id, envelope.receiver_qualifier)
            responses = tuple(p for p in (bestaetigung_pid(pid), ablehnung_pid(pid)) if p)
            for i, tx in enumerate(msg.vorgaenge):
                location = {"file": name, "message": msg.index, "transaction": i}
                if responses and tx.vorgangsnummer:
                    key = (
                        sender,
                        receiver,
                        tx.vorgangsnummer,
                        msg.document_code,
                        tx.sparte,
                        responses,
                    )
                    originals[key] += 1
                    requests.append((location | {"pid": pid}, key, responses))
                elif not responses:
                    refs = [v for q, v in tx.references if q == "TN"]
                    if len(refs) == 1:
                        replies[
                            receiver, sender, refs[0], msg.document_code, tx.sparte, pid
                        ].append(location)

    answers = []
    for location, key, pids in requests:
        matches = [reply for pid in pids for reply in replies[*key[:-1], pid]]
        vorgang = f"Vorgang {key[2]} ({location['pid']}), expected " + " or ".join(
            str(p) for p in pids
        )
        if originals[key] != 1 or len(matches) > 1:
            status = "ambiguous"
            note("ambiguous_reply", location["file"], vorgang, pid=location["pid"])
        elif matches:
            status = "reply_present"
        else:
            status = "no_reply_in_folder"
            note("missing_reply", location["file"], vorgang, pid=location["pid"])
        answers.append(
            location
            | {
                "status": status,
                "reply": matches[0] if status == "reply_present" else None,
            }
        )
    order = list(KINDS)
    noted.sort(key=lambda n: (order.index(n["kind"]), n["file"]))
    return {
        "problems": [n for n in noted if n["kind"] not in UNDECIDED],
        "undecided": [n for n in noted if n["kind"] in UNDECIDED],
        "late_replies": "unknown",
        "timing_reason": "no_delivery_receipts",
        "requests": answers,
        "files": files,
    }


def _sparte(kind: str, release: str | None) -> str | None:
    if kind != "UTILMD":
        return None
    return "GAS" if (release or "").startswith("G") else "STROM"


def _edition_in_force(kind: str | None, release: str | None, day: str) -> str | None:
    """What the message should have been written in, if it was another edition."""
    if not kind or not release:
        return None
    sparte = _sparte(kind, release)
    current = release_for(kind, day, sparte)
    if current is None or current == release:
        return None
    editions = [
        (v.removeprefix("FV"), release_for(kind, v.removeprefix("FV"), sparte))
        for v in format_versions()
    ]
    since = next(start for start, edition in editions if edition == current)
    # The first edition carried may bind longer than this build knows.
    first = next(start for start, edition in editions if edition)
    stated = f" since {since}" if since != first else ""
    return f"{kind} {release} sent on {day}; {current} is in force{stated}"


def _render(folder: Path, report: dict[str, Any]) -> str:
    files, requests = report["files"], report["requests"]
    if not files:
        return f"{folder} holds no files."
    messages = [m for f in files for m in f.get("messages", ())]
    exchanges = {
        f["file"]: f"from {f['sender']} to {f['receiver']}, sent {f['on']}"
        for f in files
        if "sender" in f
    }
    days = sorted(f["on"] for f in files if f.get("on"))
    paired = sum(r["status"] == "reply_present" for r in requests)
    lines = [
        f"First look at {folder}",
        f"  {_count(len(files), 'file')}, {_count(len(messages), 'message')} read"
        + (f", sent {days[0]} to {days[-1]}" if days else ""),
    ]
    types = Counter(m["message_type"] or "unknown" for m in messages)
    if types:
        listed = ", ".join(f"{kind} {n}" for kind, n in sorted(types.items()))
        lines += textwrap.wrap(listed, 86, initial_indent="  ", subsequent_indent="  ")
    if requests:
        lines.append(f"  {paired} of {_count(len(requests), 'UTILMD request')} answered")
    for title, group in (
        (_count(len(report["problems"]), "problem"), report["problems"]),
        ("Not decided", report["undecided"]),
    ):
        if group:
            lines += ["", title]
            lines += _render_kinds(group, exchanges)
    if not report["problems"]:
        lines += ["", "No problem found in what could be judged."]
    open_conditions = sum(m["undecided_conditions"] for m in messages)
    lines += ["", "Not covered by this check"]
    lines.append(
        "  Late replies: the folder holds no delivery receipts, so no Frist is judged."
    )
    if open_conditions:
        lines.append(
            f"  {_count(open_conditions, 'AHB condition')} a message cannot decide alone."
        )
    lines.append("  Every finding with its place: add --json.")
    return "\n".join(lines)


def _render_kinds(group: list[dict[str, Any]], exchanges: dict[str, str]) -> list[str]:
    lines: list[str] = []
    for kind, (title, action) in KINDS.items():
        # The same finding in many files is one thing to fix.
        same: defaultdict[str, list[dict[str, Any]]] = defaultdict(list)
        for item in group:
            if item["kind"] == kind:
                same[item.get("rule") or item["text"]].append(item)
        if not same:
            continue
        lines += ["", f"  {title}"]
        for items in same.values():
            head = items[0]
            lines.append(f"    {head['file']}")
            if len(items) > 1:
                lines[-1] += f"  and {len(items) - 1} more"
            if exchange := exchanges.get(head["file"]):
                lines.append(f"      {exchange}")
            lines += textwrap.wrap(
                head["text"], 80, initial_indent="      ", subsequent_indent="      "
            )
            if head.get("segment"):
                lines.append(f"      {head['segment']}")
        lines += textwrap.wrap(
            action, 80, initial_indent="    → ", subsequent_indent="      "
        )
    return lines


def _count(n: int, noun: str) -> str:
    return f"{n:,} {noun}" + ("" if n == 1 else "s")
