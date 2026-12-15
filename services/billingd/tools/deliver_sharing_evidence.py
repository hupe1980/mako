#!/usr/bin/env python3
"""Deliver an issued sharing charge's sealed interval evidence to konto."""

import argparse
import json
import os
import sys
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def endpoint(base, path):
    url = urlsplit(base)
    if (url.scheme != "https" and not (
        url.scheme == "http" and url.hostname in ("localhost", "127.0.0.1", "::1")
    )) or url.username or url.password or url.query or url.fragment:
        raise ValueError("use an HTTPS service URL (HTTP is allowed on loopback)")
    return base.rstrip("/") + path


def evidence_history(reference, fetch):
    history = {}
    original = None
    charge = reference
    while True:
        if not isinstance(charge, str) or not charge or charge in history or len(history) >= 101:
            raise ValueError("invalid or cyclic charge history")
        document = fetch(charge)
        content = json.loads(document)["content"]
        if content["client_reference"] != charge:
            raise ValueError("billingd returned evidence for a different charge")
        history[charge] = document
        if "corrects" not in content:
            if original is not None and charge != original:
                raise ValueError("history ends at a different booking")
            break
        if original is None:
            original = content["corrects"]
        if not original or content["corrects"] != original or charge == original:
            raise ValueError("corrections must name one original booking")
        energy = content.get("extensions", {}).get("energy", {})
        charge = energy.get("previous_reference", original)

    return reversed(history.items())


def deliver(reference, billingd, konto, read_token, producer_token):
    opener = build_opener(NoRedirect)

    def fetch(charge):
        encoded = quote(charge, safe="")
        request = Request(endpoint(billingd, f"/api/v1/billing/charges/{encoded}/evidence"),
                          headers={"Authorization": "Bearer " + read_token})
        with opener.open(request, timeout=30) as reply:
            return reply.read()

    for charge, document in evidence_history(reference, fetch):
        encoded = quote(charge, safe="")
        request = Request(endpoint(konto, f"/v1/charges/{encoded}/evidence"), method="PUT",
                          headers={"Authorization": "Bearer " + producer_token,
                                   "Content-Type": "application/json"}, data=document)
        with opener.open(request, timeout=30):
            pass



if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", help="client_reference of a charge already accepted by konto")
    parser.add_argument("--billingd", required=True, help="billingd base URL")
    parser.add_argument("--konto", required=True, help="konto producer API base URL")
    args = parser.parse_args()
    try:
        deliver(args.reference, args.billingd, args.konto, os.environ["BILLINGD_READ_TOKEN"],
                os.environ["KONTO_PRODUCER_TOKEN"])
    except (HTTPError, URLError, ValueError, KeyError) as error:
        sys.exit(f"Evidence delivery failed: {error}")
