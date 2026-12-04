"""Compare every published HTTP document against a Git revision."""
import argparse
import collections
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def git(*args):
    return subprocess.check_output(["git", *args])


def documents(ref):
    paths = git("ls-tree", "-r", "--name-only", "-z", ref).decode().split("\0")
    return {p for p in paths if re.fullmatch(r"(services/[^/]+|desk)/openapi\.json", p)}


def breaking_entries(changelog):
    parts = re.split(r"^## \[", changelog, maxsplit=2, flags=re.M)
    if len(parts) < 2:
        return collections.Counter()
    return collections.Counter(line for line in parts[1].splitlines()
                               if re.match(r"^- \*\*Breaking[.:]?\*\*", line, re.I))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base")
    parser.add_argument("head", nargs="?", default="HEAD")
    policy = parser.add_mutually_exclusive_group()
    policy.add_argument("--breaking-api", action="store_true")
    policy.add_argument("--report-only", action="store_true",
                        help="report cumulative changes including previously approved breaks")
    parser.add_argument("--oasdiff", default="oasdiff")
    args = parser.parse_args()
    if shutil.which(args.oasdiff) is None:
        parser.exit(1, f"Cannot execute oasdiff: {args.oasdiff}\n")
    base, head = documents(args.base), documents(args.head)
    if args.breaking_api:
        previous = git("show", f"{args.base}:CHANGELOG.md").decode()
        current = git("show", f"{args.head}:CHANGELOG.md").decode()
        if not breaking_entries(current) - breaking_entries(previous):
            sys.exit("The breaking-api label requires a new Breaking entry in the current changelog section.")
    failed = False
    with tempfile.TemporaryDirectory() as directory:
        old, new = (Path(directory) / name for name in ("base.json", "head.json"))
        for path in sorted(base | head):
            if path not in head:
                print(f"Removed HTTP document: {path}", flush=True)
                failed |= not (args.breaking_api or args.report_only)
                continue
            data = git("show", f"{args.head}:{path}")
            # The opt-in covers compatibility only. A broken document cannot be published.
            new.write_bytes(data)
            print(path, flush=True)
            flags = ["--fail-on", "ERR", "--allow-external-refs=false"]
            if subprocess.run([args.oasdiff, "validate", str(new), *flags]).returncode:
                failed = True
            elif path in base and not args.breaking_api:
                old.write_bytes(git("show", f"{args.base}:{path}"))
                comparison_flags = ["--allow-external-refs=false"] if args.report_only else flags
                result = subprocess.run([args.oasdiff, "breaking", str(old), str(new), *comparison_flags])
                failed |= result.returncode != 0
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
