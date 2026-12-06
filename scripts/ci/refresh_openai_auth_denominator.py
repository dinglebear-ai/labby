#!/usr/bin/env python3
"""Fail when a reviewed OpenAI auth guide clause disappears; warn when only its digest drifts."""

import argparse
import hashlib
import json
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MATRIX = ROOT / "tools/verification/conformance/openai-auth-normative.json"


def check_source(source: bytes, matrix: dict) -> bool:
    """Apply the same fail-closed clause checks to downloaded or captured bytes.

    Every reviewed clause excerpt must still be present verbatim; a missing
    excerpt fails. A digest change with every excerpt intact is reported, not
    failed: the guide is edited often for examples and formatting (new code
    samples on 2026-11-26 and again in December), and failing the nightly for
    those left CI red every night. Returns True when the digest matches.
    """
    actual = hashlib.sha256(source).hexdigest()
    text = source.decode()
    for row in matrix["requirements"]:
        if row["source_excerpt"] not in text:
            raise SystemExit(f"OpenAI clause excerpt missing: {row['id']}")
    clauses = len(matrix["requirements"])
    if actual != matrix["source_sha256"]:
        print(
            f"::warning title=OpenAI auth guide changed::OpenAI auth guide drifted: "
            f"expected {matrix['source_sha256']}, got {actual}. All {clauses} reviewed "
            "clause excerpts are still present; re-review the guide for new "
            "requirements and re-capture tools/verification/conformance/openai-auth-normative.json."
        )
        return False
    print(f"OpenAI auth denominator matches reviewed source: {clauses} clauses, sha256={actual}")
    return True


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true", required=True)
    parser.add_argument("--strict", action="store_true", help="Also fail when only the guide digest changed")
    parser.add_argument("--source-file", type=Path, help="Verify an immutable captured guide offline; CI fetches the live guide by default")
    args = parser.parse_args()
    matrix = json.loads(MATRIX.read_text())
    if args.source_file is not None:
        source = args.source_file.read_bytes()
    else:
        with urllib.request.urlopen(matrix["source_url"], timeout=30) as response:
            source = response.read()
    if not check_source(source, matrix) and args.strict:
        raise SystemExit("OpenAI auth guide drifted from the reviewed digest (--strict)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
