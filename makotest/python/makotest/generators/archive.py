"""A message archive as a market participant keeps it, with known faults.

`ArchiveGenerator` writes the same exchange twice: once clean, and once with each
fault class planted exactly once and listed in a manifest. The folder follows the
file names of Allgemeine Festlegungen 6.1d Kap. 2.12, one subfolder per month.

What it can write is what the compiled profiles describe. No profile ships for a
date before `FV2025-04-01`, and most message types start later, because only the
edition binding today is carried; `coverage` names the first date per type.
"""

from __future__ import annotations

import json
import random
from dataclasses import asdict, dataclass, replace
from datetime import date, timedelta
from pathlib import Path

from .._native import (
    UtilmdTransaction,
    build_answer,
    build_interchange,
    build_skeleton,
    build_utilmd,
    format_versions,
    malo_from_base,
    pid_carrying_message_types,
    pruefidentifikatoren,
    release_for,
)

#: GS1 numbers are admitted on Strom and Gas columns alike.
OWN = "4078901000029"
PARTNER = "4012345000023"

#: Redispatch columns whose messages carry no Prüfidentifikator, so a reader
#: cannot tell from the file which column applies.
_UNIDENTIFIED = frozenset({21037, 21038})

FAULTS = (
    "wrong_check_digit",
    "broken_segment",
    "missing_reply",
    "duplicate",
    "format_version",
)


@dataclass(frozen=True)
class Planted:
    """One fault the generator put into the archive, and the file it is in."""

    fault: str
    file: str
    detail: str


@dataclass(frozen=True)
class _File:
    message_type: str
    on: str
    path: str
    data: bytes
    dar: str
    pid: int | None = None
    reply_to: str | None = None
    lokation: str | None = None


class ArchiveGenerator:
    """Reproducible archives: the same seed writes the same bytes.

    `columns` is how many Prüfidentifikatoren each message type contributes per
    format version, on top of the UTILMD exchanges in Strom and Gas.
    """

    def __init__(self, seed: int = 0, *, columns: int = 2, until: str = "2026-12-31"):
        self.seed = seed
        self.columns = columns
        self.until = date.fromisoformat(until)

    @staticmethod
    def coverage() -> dict[str, str]:
        """The first date each message type can be written for."""
        first: dict[str, str] = {}
        for version in format_versions():
            day = version.removeprefix("FV")
            for kind in _message_types():
                if kind not in first and any(
                    release_for(kind, day, s) for s in _tracks(kind)
                ):
                    first[kind] = day
        return first

    def clean(self) -> dict[str, bytes]:
        """Path to bytes, with nothing wrong in it."""
        return {f.path: f.data for f in self._files()}

    def faulty(self) -> tuple[dict[str, bytes], list[Planted]]:
        """The same archive with every fault class planted once."""
        files = self._files()
        rng = random.Random(f"faults-{self.seed}")
        archive = {f.path: f.data for f in files}
        used: set[str] = set()

        def pick(candidates: list[_File]) -> _File:
            chosen = rng.choice([f for f in candidates if f.path not in used])
            used.add(chosen.path)
            return chosen

        replies = {f.reply_to: f for f in files if f.reply_to}
        requests = [f for f in files if f.path in replies]
        others = [f for f in files if f.message_type != "UTILMD"]
        planted = []

        target = pick(requests)
        assert target.lokation is not None
        wrong = target.lokation[:-1] + str((int(target.lokation[-1]) + 1) % 10)
        archive[target.path] = target.data.replace(
            target.lokation.encode(), wrong.encode()
        )
        planted.append(
            Planted("wrong_check_digit", target.path, f"Marktlokation {wrong}")
        )

        target = pick(requests)
        dropped = replies[target.path]
        del archive[dropped.path]
        planted.append(Planted("missing_reply", target.path, f"removed {dropped.path}"))

        changed = [(f, old) for f in others if (old := self._superseded(f)) is not None]
        target = pick([f for f, _ in changed])
        old = next(o for f, o in changed if f is target)
        archive[target.path] = _interchange(
            target,
            build_skeleton(
                target.message_type,
                *_direction(target),
                release=old,
                pruefidentifikator=target.pid,
            ),
        )
        planted.append(
            Planted("format_version", target.path, f"{target.message_type} {old}")
        )

        # UNB, UNH and the trailer stay whole: the damage is inside the message.
        target = pick([f for f in others if f.data.count(b"'") >= 8])
        segments = target.data.split(b"'")
        cut = rng.randrange(3, len(segments) - 3)
        archive[target.path] = b"'".join(segments[:cut]) + b"'".join(segments[cut:])
        planted.append(
            Planted("broken_segment", target.path, f"segment {cut} unterminated")
        )

        target = pick(others)
        copy = target.path.removesuffix(".txt") + "_2.txt"
        archive[copy] = target.data
        planted.append(Planted("duplicate", copy, f"same bytes as {target.path}"))

        assert {p.fault for p in planted} == set(FAULTS)
        return archive, planted

    def write(self, target: Path) -> Path:
        """Write `clean/`, `faulty/` and `manifest.json` into a new folder."""
        target.mkdir(parents=True)
        archive, planted = self.faulty()
        for name, files in (("clean", self.clean()), ("faulty", archive)):
            for path, data in files.items():
                file = target / name / path
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_bytes(data)
        manifest = {
            "seed": self.seed,
            "synthetic": True,
            "first_date_per_message_type": self.coverage(),
            "planted": [asdict(p) for p in planted],
        }
        (target / "manifest.json").write_text(
            json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
        )
        return target

    def _files(self) -> list[_File]:
        rng = random.Random(f"archive-{self.seed}")
        starts = [date.fromisoformat(v.removeprefix("FV")) for v in format_versions()]
        ends = [*(s - timedelta(days=1) for s in starts[1:]), self.until]
        files: list[_File] = []
        for start, end in zip(starts, ends, strict=True):
            if start > end:
                continue
            for kind in _message_types():
                if kind == "UTILMD":
                    for sparte in _tracks(kind):
                        if release_for(kind, start.isoformat(), sparte):
                            files += self._exchange(rng, start, end, sparte)
                elif release_for(kind, start.isoformat()):
                    pids: list[int | None] = [
                        p
                        for p in pruefidentifikatoren(kind, on=start.isoformat())
                        if p not in _UNIDENTIFIED
                    ] or [None]
                    for pid in rng.sample(pids, min(self.columns, len(pids))):
                        files.append(self._single(rng, start, end, kind, pid))
        assert len({f.dar for f in files}) == len(files)
        return files

    def _single(
        self, rng: random.Random, start: date, end: date, kind: str, pid: int | None
    ) -> _File:
        file = _place(
            rng, kind, _day(rng, start, end), inbound=rng.random() < 0.5, pid=pid
        )
        message = build_skeleton(
            kind, *_direction(file), on=file.on, pruefidentifikator=pid
        )
        return replace(file, data=_interchange(file, message))

    def _exchange(
        self, rng: random.Random, start: date, end: date, sparte: str
    ) -> list[_File]:
        """A Lieferanmeldung and the Bestätigung or Ablehnung that answers it."""
        pid = 55001 if sparte == "STROM" else 44001
        sent = _day(rng, start, end - timedelta(days=1))
        malo = malo_from_base(str(rng.randrange(10**9, 10**10)))
        vorgang = f"V{rng.randrange(10**9):09d}"
        begin = (sent.replace(day=1) + timedelta(days=63)).replace(day=1)
        request = _place(rng, "UTILMD", sent, inbound=False, pid=pid)
        message = build_utilmd(
            pid,
            *_direction(request),
            on=request.on,
            message_ref="1",
            document_code="E01",
            transactions=[
                UtilmdTransaction(
                    vorgang,
                    locations=[("malo", malo)],
                    dates=[("92", f"{begin:%Y%m%d}")],
                    bilanzkreis="11XBK-EEG------Q" if sparte == "STROM" else None,
                )
            ],
        )
        request = replace(request, data=_interchange(request, message), lokation=malo)
        answer = pid + rng.choice((1, 2))
        reply = _place(rng, "UTILMD", sent + timedelta(days=1), inbound=True, pid=answer)
        message = build_answer(
            request.data, answer, on=reply.on, references=[("TN", vorgang)]
        )
        return [
            request,
            replace(reply, data=_interchange(reply, message), reply_to=request.path),
        ]

    @staticmethod
    def _superseded(file: _File) -> str | None:
        """The edition in force before `file`'s own, where it knew the column."""
        starts = [v.removeprefix("FV") for v in format_versions()]
        current = release_for(file.message_type, file.on)
        for start in reversed([s for s in starts if s <= file.on]):
            old = release_for(file.message_type, start)
            if old and old != current:
                known = pruefidentifikatoren(file.message_type, on=start)
                return old if file.pid is None or file.pid in known else None
        return None


def _message_types() -> list[str]:
    return sorted({*pid_carrying_message_types(), "APERAK", "CONTRL"})


def _tracks(message_type: str) -> tuple[str | None, ...]:
    return ("STROM", "GAS") if message_type == "UTILMD" else (None,)


def _day(rng: random.Random, start: date, end: date) -> date:
    return start + timedelta(days=rng.randrange((end - start).days + 1))


def _place(
    rng: random.Random, kind: str, on: date, *, inbound: bool, pid: int | None
) -> _File:
    dar = f"{rng.randrange(10**13):013d}"
    sender, receiver = (PARTNER, OWN) if inbound else (OWN, PARTNER)
    # The second part is the Anwendungsreferenz, empty as UNB DE0026 is.
    name = f"{kind}__{sender}_{receiver}_{on:%Y%m%d}_{dar}.txt"
    return _File(kind, on.isoformat(), f"{on:%Y-%m}/{name}", b"", dar, pid)


def _time(dar: str) -> str:
    return f"{int(dar[:4]) % 24:02d}{int(dar[4:8]) % 60:02d}"


def _direction(file: _File) -> tuple[str, str]:
    _, _, sender, receiver, *_ = file.path.split("/")[1].split("_")
    return sender, receiver


def _interchange(file: _File, message: bytes) -> bytes:
    return build_interchange(
        *_direction(file), file.dar, [message], on=file.on, time=_time(file.dar)
    )
