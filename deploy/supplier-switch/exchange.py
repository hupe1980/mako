# /// script
# requires-python = ">=3.11"
# dependencies = ["standardwebhooks==1.3.0"]
# ///
"""Exercise the six market messages of an accepted supplier switch on a fresh demo estate."""

import argparse
import hashlib
import json
import threading
import time
import tomllib
from datetime import UTC, date, datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.request import Request, urlopen

from run import MALO, NB, PORTS, register, request
from standardwebhooks.webhooks import Webhook, WebhookVerificationError

LFN = "9900357000028"
LFA = "4012345000024"
PARTIES = {NB: "nb", LFN: "lfn", LFA: "lfa"}


def exercise(day, directory, wait):
    def command(role, name, payload):
        return request(
            role,
            "POST",
            "/api/v1/commands",
            {
                "command": name,
                "marktrolle": "NB" if role == "nb" else "LF",
                "payload": payload,
            },
            key=f"{day}-{name}-{MALO}",
        )

    def pair(pid, sender, recipient, local_process):
        def match(e, direction):
            d = e.get("data") or {}
            return (
                e["type"] == f"de.mako.message.{direction}"
                and d.get("check_id") == pid
                and d.get("from") == sender
                and d.get("to") == recipient
                and d.get("market_location") in (None, MALO)
            )

        sent = wait(
            PARTIES[sender],
            lambda e: match(e, "sent") and e.get("correlationid") == local_process,
        )
        wire = sent["data"]
        received = wait(
            PARTIES[recipient],
            lambda e: (
                match(e, "received")
                and e["data"]["archive_id"] == wire["archive_id"]
                and e["data"]["reference"] == wire["reference"]
            ),
        )
        for party in (sender, recipient):
            role = PARTIES[party]
            req = Request(
                f"http://127.0.0.1:{PORTS[role]}/api/v1/market-messages/{wire['archive_id']}",
                headers={"Authorization": f"Bearer dev-{role}-operator"},
            )
            with urlopen(req, timeout=15) as response:
                raw = response.read()
            if hashlib.sha256(raw).hexdigest() != wire["archive_id"]:
                raise ValueError(f"{role}: raw bytes disagree with the event for {pid}")
        (directory / f"{pid}-{wire['archive_id']}.edi").write_bytes(raw)
        print(
            f"{pid}  {PARTIES[sender]} → {PARTIES[recipient]}  {wire['reference']}",
            flush=True,
        )
        return received

    new = register(day)["process_id"]
    receipt = pair(55001, LFN, NB, new)
    parent = receipt["correlationid"]
    details = wait(
        "nb",
        lambda e: (
            e["type"] == "de.mako.engine.process.initiated" and e["subject"] == parent
        ),
    )["data"]
    child = command(
        "nb",
        "gpke.beendigung-zuordnung.anfragen",
        {
            "malo_id": MALO,
            "lfa_mp_id": LFA,
            "lfn_mp_id": LFN,
            "process_date": day,
            "anmeldung_process_id": parent,
            "anmeldung_vorgangsnummer": details["vorgangsnummer"],
            "anmeldung_eingang": receipt["time"],
            **{
                key: details[key]
                for key in (
                    "transaktionsgrund",
                    "transaktionsgrund_ergaenzung",
                    "kunde_name",
                    "kunde_namensformat",
                )
            },
        },
    )["process_id"]
    inquiry = pair(55010, NB, LFA, child)
    command(
        "nb",
        "gpke.zuordnung.informieren",
        {
            "malo_id": MALO,
            "anmeldung_process_id": parent,
            "empfaenger_mp_id": LFN,
            "transaktionsgrund": "Z26",
            "beteiligte_marktpartner": [LFA],
            "referenz_vorgangsnummer": details["vorgangsnummer"],
        },
    )
    pair(55036, NB, LFN, child)
    command(
        "lfa",
        "gpke.beendigung-zuordnung.bestaetigen",
        {
            "malo_id": MALO,
            "process_id": inquiry["correlationid"],
            "antwort_code": "A36",
            "antwort_codeliste": "E_0624",
        },
    )
    pair(55011, LFA, NB, inquiry["correlationid"])
    command(
        "nb",
        "gpke.lieferbeginn.bestaetigen",
        {
            "malo_id": MALO,
            "process_id": parent,
            "antwort_code": "A51",
            "antwort_codeliste": "E_0623",
        },
    )
    pair(55002, NB, LFN, parent)
    command(
        "nb",
        "gpke.zuordnung.beenden",
        {
            "malo_id": MALO,
            "anmeldung_process_id": parent,
            "empfaenger_mp_id": LFA,
            "transaktionsgrund": "ZC8",
            "process_date": day,
        },
    )
    pair(55037, NB, LFA, child)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("start", type=date.fromisoformat, help="first day of supply")
    parser.add_argument(
        "directory",
        type=Path,
        help="new directory for verified events and interchanges",
    )
    parser.add_argument(
        "--bind", default="127.0.0.1", help="host interface for the signed webhook"
    )
    parser.add_argument(
        "--identities",
        type=Path,
        default=Path("target/supplier-switch"),
        help="generated participant configurations",
    )
    args = parser.parse_args()
    webhooks = {}
    for role in PORTS:
        with (args.identities / role / "makod.toml").open("rb") as file:
            webhooks[role] = Webhook(tomllib.load(file)["erp"]["webhook_secret"])
    args.directory.mkdir(mode=0o700)
    interchanges = args.directory / "interchanges"
    interchanges.mkdir(mode=0o700)
    changes, events = threading.Condition(), []

    class Receiver(BaseHTTPRequestHandler):
        def do_POST(self):
            role = self.path.removeprefix("/")
            if role not in webhooks:
                self.send_error(404)
                return
            try:
                size = int(self.headers.get("content-length", "0"))
                if not 0 < size <= 1024 * 1024:
                    self.send_error(413)
                    return
                event = webhooks[role].verify(self.rfile.read(size), self.headers)
            except (ValueError, WebhookVerificationError):
                self.send_error(401)
                return
            observed = datetime.now(UTC).isoformat()
            with changes:
                with (args.directory / "events.jsonl").open(
                    "a", encoding="utf-8"
                ) as file:
                    print(json.dumps({**event, "observedtime": observed}), file=file)
                events.append((role, event))
                changes.notify_all()
            self.send_response(204)
            self.end_headers()

        def log_message(self, *_):
            pass

    def wait(role, check):
        deadline = time.monotonic() + 90
        with changes:
            while True:
                if event := next(
                    (e for origin, e in events if origin == role and check(e)), None
                ):
                    return event
                if not changes.wait(max(0, deadline - time.monotonic())):
                    raise SystemExit(
                        "Timed out waiting for a matching signed event. Inspect the participant logs and events.jsonl."
                    )

    with ThreadingHTTPServer((args.bind, 18900), Receiver) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            exercise(args.start.isoformat(), interchanges, wait)
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
