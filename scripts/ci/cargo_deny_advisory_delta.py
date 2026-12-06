#!/usr/bin/env python3
"""Block a pull request only on Cargo advisories its own change introduced.

`cargo deny --format json check advisories` writes one JSON diagnostic per
line to stderr. Pull-request CI runs it on the head and, only when that fails,
on the base commit, then calls this script with both outputs. An advisory the
base already fails on was published upstream, not caused by the change: it is
reported as a warning here and blocks the nightly run, which checks without a
baseline. Anything else that failed on the head blocks, including a head run
that failed without producing an error diagnostic.
"""

import argparse
import json
from pathlib import Path


def error_keys(path: Path) -> dict[tuple[str, str], str]:
    """Map each error diagnostic to a stable key and a printable label."""
    keys: dict[tuple[str, str], str] = {}
    if not path.is_file():
        return keys
    for line in path.read_text(errors="replace").splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        if record.get("type") != "diagnostic":
            continue
        fields = record.get("fields", {})
        if fields.get("severity") != "error":
            continue
        code = str(fields.get("code") or "unknown")
        advisory = fields.get("advisory") or {}
        krates = sorted(
            f"{graph['Krate']['name']}@{graph['Krate']['version']}"
            for graph in fields.get("graphs", [])
            if isinstance(graph.get("Krate"), dict)
        )
        subject = str(advisory.get("id") or ",".join(krates) or fields.get("message", ""))
        keys[(code, subject)] = f"{code} {subject} ({', '.join(krates) or 'no crate'})"
    return keys


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--head", type=Path, required=True, help="JSON diagnostics from the head run")
    parser.add_argument("--base", type=Path, required=True, help="JSON diagnostics from the base run")
    args = parser.parse_args()
    head = error_keys(args.head)
    if not head:
        print("::error::cargo deny failed on the head without an error diagnostic; refusing to waive it")
        return 1
    base = error_keys(args.base)
    introduced = {key: label for key, label in head.items() if key not in base}
    for key, label in head.items():
        if key not in introduced:
            print(
                "::warning title=Pre-existing Cargo advisory::"
                f"{label} already fails on the base branch; the nightly CI run blocks on it."
            )
    for label in introduced.values():
        print(f"::error title=Cargo advisory introduced by this change::{label}")
    return 1 if introduced else 0


if __name__ == "__main__":
    raise SystemExit(main())
