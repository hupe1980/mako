"""Offline inspection of EDIFACT files and paired UTILMD transactions."""

from __future__ import annotations

import json
from collections import Counter, defaultdict
from datetime import date
from pathlib import Path
from typing import Any

from ._native import ablehnung_pid, bestaetigung_pid, validate_edifact


def run(folder: Path, on: str | None) -> int:
    try:
        if on is not None and date.fromisoformat(on).isoformat() != on:
            raise ValueError
        paths = sorted(p for p in folder.iterdir() if not p.is_symlink() and p.is_file())
    except (OSError, ValueError):
        print(json.dumps({"status": "unknown", "reason": "invalid_folder_or_date"}))
        return 2

    files: list[dict[str, Any]] = []
    requests: list[tuple[dict[str, Any], tuple, tuple[int, ...]]] = []
    originals: Counter = Counter()
    replies: defaultdict[tuple, list[dict[str, Any]]] = defaultdict(list)
    for path in paths:
        entry: dict[str, Any] = {"file": path.name}
        files.append(entry)
        try:
            report = validate_edifact(path.read_bytes(), on)
        except (OSError, LookupError) as error:
            entry.update(
                status="unknown",
                reason=(
                    "unreadable_file"
                    if isinstance(error, OSError)
                    else "missing_profile_date"
                ),
            )
            continue
        except ValueError:
            entry.update(status="invalid", reason="edifact_validation_failed")
            continue

        envelope = report.envelope
        entry.update(
            status="valid" if report.is_valid else "invalid",
            on=on or (envelope.transmission_date if envelope else None),
            messages=[],
        )
        for msg in report.messages:
            pid = msg.pruefidentifikator
            item = {
                "message": msg.index,
                "reference": msg.message_ref,
                "pid": pid,
                "valid": msg.is_valid,
                "rules_applied": msg.rules_applied,
                "findings": [f.rule_id for f in msg.findings],
            }
            entry["messages"].append(item)
            if entry["status"] == "valid" and not msg.rules_applied:
                entry.update(status="unknown", reason="no_applicable_ahb_column")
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
                location = {"file": path.name, "message": msg.index, "transaction": i}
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
        if originals[key] != 1 or len(matches) > 1:
            status = "ambiguous"
        elif matches:
            status = "reply_present"
        else:
            status = "no_reply_in_folder"
        answers.append(
            location
            | {
                "status": status,
                "reply": matches[0] if status == "reply_present" else None,
            }
        )
    print(
        json.dumps(
            {
                "files": files,
                "requests": answers,
                "late_replies": "unknown",
                "timing_reason": "no_delivery_receipts",
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    if any(f["status"] == "invalid" for f in files) or any(
        r["status"] == "no_reply_in_folder" for r in answers
    ):
        return 1
    if (
        not files
        or any(f["status"] == "unknown" for f in files)
        or any(r["status"] == "ambiguous" for r in answers)
    ):
        return 2
    return 0
