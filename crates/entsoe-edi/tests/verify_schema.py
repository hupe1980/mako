"""Verify the emitted clock-day fixtures against ENTSO-E's ESS 2.3 grammar offline.

Run from the workspace root with the three downloaded archives, in this order:
https://www.entsoe.eu/Documents/EDI/Library/cim_based/archive/ESS_V4R1_and_older.zip
https://www.entsoe.eu/Documents/EDI/Library/CodelistV89.zip (non-namespaced ETSO core V22)
https://eepublicdownloads.blob.core.windows.net/public-cdn-container/clean-documents/EDI/Library/CodelistV96.zip
"""

import argparse
import os
import subprocess
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from xml.etree import ElementTree
from zipfile import ZipFile


def extract(archive, member, digest):
    with ZipFile(archive) as source:
        data = source.read(member)
    if sha256(data).hexdigest() != digest:
        raise SystemExit(f"Unexpected digest for {member} in {archive}")
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ess_archive")
    parser.add_argument("core_archive")
    parser.add_argument("codes_archive")
    args = parser.parse_args()
    prefix = "ESS V4R1 and older/schedulev2r3/"
    dtd = extract(
        args.ess_archive,
        prefix + "dtd/schedule-xml.dtd",
        "5f00643079e63215c332439c96bd4e22a5e3bfe4ea70965942452b19dcd001ec",
    )
    xsd = extract(
        args.ess_archive,
        prefix + "schema/schedule-xml.xsd",
        "e551dbc966d5d9213a194aafe3ad608e71a932d52fdee79a3b70a467fc56f5db",
    )
    core = extract(
        args.core_archive,
        "ETSO core cmpts non namespaced and codelist/etso-core-cmpts.xsd",
        "c362542080af56005c213fa67c3c09a8e269079fe0c6edd43c15a44bfae4ff81",
    )
    codes = extract(
        args.codes_archive,
        "CodelistV96/etso-code-lists.xsd",
        "177e7a177fe0440527e2c084dfdf02d41c5fb6e83ee0cf8739cb98a7a87f79f0",
    )
    with TemporaryDirectory() as directory:
        work = Path(directory)
        (work / "schedule.dtd").write_bytes(dtd)
        # Resolve the publisher's two Windows import paths against the local copies.
        (work / "schedule.xsd").write_bytes(xsd.replace(b"..\\..\\core\\", b""))
        (work / "etso-core-cmpts.xsd").write_bytes(core)
        (work / "etso-code-lists.xsd").write_bytes(codes)
        subprocess.run(
            [
                "cargo",
                "test",
                "--locked",
                "-p",
                "entsoe-edi",
                "--test",
                "it",
                "--",
                "--exact",
                "schedule::internal_trade_keeps_direction_and_every_quarter_hour",
            ],
            check=True,
            env={**os.environ, "ESS_SCHEMA_CASES": directory},
        )
        cases = [
            work / f"{day}.xml" for day in ["2026-03-29", "2026-07-01", "2026-10-25"]
        ]
        for option, schema in [
            ("--dtdvalid", "schedule.dtd"),
            ("--schema", "schedule.xsd"),
        ]:
            command = ["xmllint", "--nonet", "--noout", option, work / schema]
            subprocess.run([*command, *cases], check=True)
            control = ElementTree.parse(cases[0])
            if option == "--dtdvalid":
                del control.getroot().attrib["DtdRelease"]
            else:
                control.find("MessageType").set("v", "INVALID")
            invalid = work / "invalid.xml"
            control.write(invalid, encoding="utf-8")
            result = subprocess.run(
                [*command, invalid], capture_output=True, check=False
            )
            if result.returncode != 3:
                raise SystemExit(
                    f"{schema} validation control returned {result.returncode}: {result.stderr!r}"
                )
        print(
            "Verified three schedule days and two negative controls against the DTD and XSD."
        )


if __name__ == "__main__":
    main()
