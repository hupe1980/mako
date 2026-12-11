"""Operate the three local makod participants through their authenticated APIs."""

import argparse
import json
from datetime import date
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

PORTS = {"lfn": 18801, "nb": 18802, "lfa": 18803}
MALO = "41000006929"
NB = "9900357000004"


def request(role, method, path, body=None, key=None):
    headers = {"Authorization": f"Bearer dev-{role}-operator"}
    if body is not None:
        headers["Content-Type"] = "application/json"
    if key:
        headers["Idempotency-Key"] = key
    req = Request(
        f"http://127.0.0.1:{18804 if role == 'marktd' else PORTS[role]}{path}",
        data=None if body is None else json.dumps(body).encode(),
        headers=headers,
        method=method,
    )
    try:
        with urlopen(req, timeout=15) as response:
            content = response.read()
            return json.loads(content) if content else None
    except HTTPError as exc:
        raise SystemExit(
            f"{role} {method} {path}: {exc.code} {exc.read().decode()}"
        ) from exc
    except URLError as exc:
        raise SystemExit(f"{role} {method} {path}: {exc.reason}") from exc


def register(start):
    request(
        "marktd",
        "PUT",
        f"/api/v1/malos/{MALO}",
        {
            "sparte": "STROM",
            "data": {
                "_typ": "MARKTLOKATION",
                "marktlokationsId": MALO,
                "sparte": "STROM",
            },
        },
    )
    request(
        "marktd",
        "PUT",
        f"/api/v1/versorgung/{MALO}",
        {
            "lieferstatus": "Beliefert",
            "lf_mp_id": "4012345000024",
            "lieferbeginn": "2024-01-01",
            "nb_mp_id": NB,
        },
    )
    request(
        "lfn",
        "PUT",
        f"/admin/malo/{MALO}",
        {
            "source": "musterstadt",
            "result": {
                "dataMarketLocation": {
                    "maloId": MALO,
                    "energyDirection": "consumption",
                    "measurementTechnologyClassification": "conventionalMeasuringSystem",
                    "optionalChangeForecastBasis": "notPossible",
                    "dataMarketLocationProperties": [],
                    "dataMarketLocationNetworkOperators": [
                        {
                            "marketPartnerId": NB,
                            "executionTimeFrom": "2024-01-01T00:00:00Z",
                        }
                    ],
                    "dataMarketLocationTransmissionSystemOperators": [],
                }
            },
        },
    )
    return request(
        "lfn",
        "POST",
        "/api/v1/commands",
        {
            "command": "gpke.lieferbeginn.anmelden",
            "marktrolle": "LF",
            "payload": {
                "malo_id": MALO,
                "lieferbeginn_datum": start,
                "transaktionsgrund": "E03",
                "bilanzkreis": "11XBK-LF-------9",
                "haushaltskunde": True,
                "enfg_grundlage": "ZG1",
                "kunde": {
                    "nachname": "Sommer",
                    "vorname": "Clara",
                    "anschrift": {
                        "strasse": "Lindenallee",
                        "hausnummer": "17",
                        "postleitzahl": "12345",
                        "ort": "Musterstadt",
                        "landescode": "DE",
                    },
                },
            },
        },
        key=f"musterstadt-{MALO}-{start}",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    clock = commands.add_parser(
        "clock", help="read all clocks or set the same instant at each participant"
    )
    clock.add_argument("instant", nargs="?", help="RFC 3339 instant")
    start = commands.add_parser(
        "anmelden", help="send Clara Sommer’s 55001 via the new supplier"
    )
    start.add_argument("date", type=date.fromisoformat, help="first day of supply")
    args = parser.parse_args()
    if args.command == "anmelden":
        result = register(args.date.isoformat())
    elif args.instant is None:
        result = {role: request(role, "GET", "/api/v1/dev/clock") for role in PORTS}
    else:
        result = {
            role: request(role, "PUT", "/api/v1/dev/clock", {"now": args.instant})
            for role in PORTS
        }
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
