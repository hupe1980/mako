"""Verify an exported einsd test settlement against an isolated kontod."""

import hashlib
import json
import os
import secrets
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from xml.etree import ElementTree


def verify(binary, charges, seller, directory):
    creditor = "stadtwerke-musterstadt"
    account = "VK-3000789"
    iban = "DE02120300000000202051"
    tokens = {}
    identities = []
    for actor, role in [
        ("clerk:anna", None),
        ("clerk:dora", None),
        ("engine:mako", "producer"),
        ("adapter:crm", "adapter"),
    ]:
        token = secrets.token_hex(24)
        tokens[actor] = token
        identity = {
            "actor": actor,
            "creditor": creditor,
            "sha256": hashlib.sha256(token.encode()).hexdigest(),
        }
        if role:
            identity["role"] = role
        if role == "producer":
            identity["engine"] = "mako"
        identities.append(identity)
    with socket.socket() as available:
        available.bind(("127.0.0.1", 0))
        port = available.getsockname()[1]
    address = f"127.0.0.1:{port}"
    env = {
        "KONTO_BIND": address,
        "KONTO_OPS_BIND": "127.0.0.1:0",
        "KONTO_DATABASE_URL": f"sqlite://{directory}/konto.db?mode=rwc",
        "KONTO_REVIEW_KEY": secrets.token_hex(32),
        "KONTO_TOKENS": json.dumps(identities),
        "KONTO_ENVIRONMENT": "development",
        "KONTO_CLOCK": "simulated:2026-05-01T10:00:00Z",
        "KONTO_YEARS": "2026-2028",
        "KONTO_CREDITORS": json.dumps({creditor: seller}),
    }
    process = subprocess.Popen([binary], env={"PATH": os.defpath, **env})

    def call(
        method,
        route,
        body=None,
        actor="clerk:anna",
        *,
        xml=False,
        if_match=None,
        tag_only=False,
    ):
        request = Request(
            f"http://{address}{route}",
            method=method,
            headers={
                "Authorization": f"Bearer {tokens[actor]}",
                "Content-Type": "application/json",
            },
            data=json.dumps(body).encode() if body is not None else None,
        )
        if if_match is not None:
            request.add_header("If-Match", if_match)
        try:
            with urlopen(request, timeout=5) as response:
                if tag_only:
                    tag = response.headers.get("ETag")
                    if not tag:
                        raise RuntimeError(f"{route} returned no ETag")
                    return tag
                data = response.read()
                return ElementTree.fromstring(data) if xml else json.loads(data)
        except HTTPError as error:
            raise RuntimeError(
                f"{method} {route}: {error.code} {error.read().decode()}"
            ) from error

    try:
        for _ in range(100):
            if process.poll() is not None:
                raise RuntimeError(f"kontod exited with {process.returncode}")
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                    break
            except OSError:
                time.sleep(0.05)
        prefix = f"/v1/accounts/{account}"
        contract = charges[0]["source_reference"]
        call(
            "POST",
            "/v1/sites",
            {
                "account": account,
                "engine": "mako",
                "contract": contract,
                "component": "TR-RATING",
                "product": charges[0]["product"],
                "purpose": "feed-in",
            },
            "adapter:crm",
        )
        for charge in charges:
            for delivery in range(2):
                result = call(
                    "POST", "/v1/charges", {"charges": [charge]}, "engine:mako"
                )
                assert result["replayed"] == delivery, result
        call(
            "POST",
            "/v1/sections",
            {
                "sections": [
                    {
                        "profile": "bill-section@1",
                        "key": "feed-in",
                        "producer": "mako",
                        "contract": contract,
                        "ordinal": 1,
                        "title": "Einspeisung",
                        "legal_basis": [],
                        "blocks": [],
                    }
                ]
            },
            "engine:mako",
        )
        call(
            "PUT",
            prefix + "/holder",
            {
                "buyer": {
                    "name": "Solar Muster GmbH",
                    "vat_id": "DE987654321",
                    "address": {
                        "lines": ["Sonnenweg 7"],
                        "post_code": "12345",
                        "city": "Musterstadt",
                        "country": "DE",
                    },
                },
                "self_billing": {"agreed_on": "2026-01-01", "vat_id": "DE987654321"},
            },
        )
        entered = call(
            "PUT",
            prefix + "/payout-account",
            {"iban": iban, "name": "Solar Muster GmbH"},
            if_match=call("GET", prefix + "/settings", tag_only=True),
        )
        call(
            "POST",
            prefix + "/payout-account/verification",
            {"revision": entered["payout_account"]["revision"]},
            "clerk:dora",
        )
        bill = {
            "period": {"start": "2026-03-01", "end": "2026-04-01"},
            "issue_date": "2026-04-01",
            "due_date": "2026-04-14",
            "series": "G-2026",
        }
        review = call("POST", prefix + "/bills/review", bill)
        issued = call(
            "POST",
            prefix + "/bills/confirm",
            dict(bill, number=review["number"], review=review["review"]),
        )
        assert issued["computed"]["gross_total"] == "-56.77", issued["computed"]
        run = {"on": "2026-04-15", "execution": "2026-04-16"}
        review = call("POST", "/v1/payouts/review", run)
        assert (review["count"], review["total"]) == (1, "56.77"), review
        paid = call("POST", "/v1/payouts", dict(run, review=review["review"]))
        document = call("GET", f"/v1/payout-runs/{paid['id']}/pain.001", xml=True)
        (tx,) = document.findall(".//{*}CdtTrfTxInf")
        assert tx.findtext(".//{*}InstdAmt") == "56.77"
        assert tx.findtext(".//{*}CdtrAcct/{*}Id/{*}IBAN") == iban
        again = call("POST", "/v1/charges", {"charges": charges}, "engine:mako")
        assert again["replayed"] == len(charges), again
        assert call("POST", "/v1/payouts/review", run)["count"] == 0
        print(
            f"{len(charges)} rated charges delivered twice, one EUR 56.77 transfer, zero remaining"
        )
    finally:
        process.terminate()
        process.wait(timeout=10)


if __name__ == "__main__":
    binary, charge_file, compose_file = sys.argv[1:]
    config = json.loads(
        subprocess.check_output(
            ["docker", "compose", "-f", compose_file, "config", "--format", "json"]
        )
    )
    seller = json.loads(config["services"]["kontod"]["environment"]["KONTO_CREDITORS"])[
        "stadtwerke-musterstadt"
    ]
    with tempfile.TemporaryDirectory() as directory:
        verify(binary, json.loads(Path(charge_file).read_text()), seller, directory)
