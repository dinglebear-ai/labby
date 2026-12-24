#!/usr/bin/env python3
"""Fail closed when reviewed provisioning supply inputs drift from consumers."""

import argparse
import hashlib
import json
import pathlib
import re
import sys


def fail(message: str) -> None:
    raise SystemExit(f"Provisioning supply validation failed: {message}")


parser = argparse.ArgumentParser()
parser.add_argument("--root", type=pathlib.Path, default=pathlib.Path(__file__).parents[2])
parser.add_argument("--emit-identity", action="store_true")
args = parser.parse_args()
root = args.root.resolve()

supply_path = root / ".config/provision/provision-supply.json"
provision_config = (root / ".config/provision/labby-host.yaml").read_text()

supply = json.loads(supply_path.read_text())
if not isinstance(supply, dict) or not supply:
    fail("empty provisioning supply manifest")
supply_chunks: dict[str, str] = {}
for chunk in provision_config.split("# LABBY_SUPPLY: ")[1:]:
    name = chunk.splitlines()[0].strip()
    if name in supply_chunks:
        fail(f"duplicate provisioning supply consumer {name}")
    supply_chunks[name] = chunk.split("# LABBY_SUPPLY: ", 1)[0]
if set(supply) != set(supply_chunks):
    fail(f"Provisioning supply manifest/consumer names differ: {sorted(set(supply) ^ set(supply_chunks))}")
for name, item in supply.items():
    if not isinstance(item, dict) or not isinstance(item.get("version"), str):
        fail(f"invalid provisioning supply entry {name}")
    proof = item.get("sha256") or item.get("integrity")
    source_commit = item.get("source_commit")
    if source_commit is not None and (
        not isinstance(source_commit, str)
        or not re.fullmatch(r"[0-9a-f]{40}", source_commit)
    ):
        fail(f"invalid source commit for provisioning supply entry {name}")
    if "sha256" in item and not re.fullmatch(r"[0-9a-f]{64}", item["sha256"]):
        fail(f"invalid sha256 for provisioning supply entry {name}")
    if "integrity" in item and not re.fullmatch(r"sha512-[A-Za-z0-9+/]+={0,2}", item["integrity"]):
        fail(f"invalid integrity for provisioning supply entry {name}")
    section = supply_chunks[name]
    if (
        item["version"] not in section
        or (proof and proof not in section)
        or (source_commit and source_commit not in section)
    ):
        fail(f"labby-host.yaml does not consume exact manifest entry {name}")

canonical = json.dumps(
    {"supply": supply},
    sort_keys=True,
    separators=(",", ":"),
).encode()
identity = hashlib.sha256(canonical).hexdigest()
if args.emit_identity:
    print(identity)
