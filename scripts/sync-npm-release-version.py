#!/usr/bin/env python3
"""Synchronize the product npm manifest version for a release."""
import json
from pathlib import Path
import re
import sys


def sync(root: Path, version: str) -> None:
    if not re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-dev\.[1-9][0-9]*)?", version):
        raise ValueError("invalid release version")
    path = root / "packages" / "labby-mcp" / "package.json"
    document = json.loads(path.read_text())
    document["version"] = version
    path.write_text(json.dumps(document, indent=2) + "\n")


if __name__ == "__main__":
    sync(Path(sys.argv[1]), sys.argv[2])
