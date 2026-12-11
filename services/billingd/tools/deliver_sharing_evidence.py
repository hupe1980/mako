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


def deliver(reference, billingd, konto, read_token, producer_token):
    opener = build_opener(NoRedirect)

    def transfer(charge, original=False):
        encoded = quote(charge, safe="")
        request = Request(endpoint(billingd, f"/api/v1/billing/charges/{encoded}/evidence"),
                          headers={"Authorization": "Bearer " + read_token})
        with opener.open(request, timeout=30) as reply:
            document = reply.read()
        content = json.loads(document)["content"]
        if content["client_reference"] != charge:
            raise ValueError("billingd returned evidence for a different charge")
        if "corrects" in content:
            if original or content["corrects"] == charge:
                raise ValueError("a correction must name an original booking")
            transfer(content["corrects"], original=True)
        request = Request(endpoint(konto, f"/v1/charges/{encoded}/evidence"), method="PUT",
                          headers={"Authorization": "Bearer " + producer_token,
                                   "Content-Type": "application/json"}, data=document)
        with opener.open(request, timeout=30):
            pass

    transfer(reference)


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
