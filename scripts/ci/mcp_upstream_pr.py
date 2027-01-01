#!/usr/bin/env python3
"""Keep one pull request open for the changes that mcp_upstream_drift.py found.

The pull request moves the pins, so merging it says that the changes were dealt
with. Further changes are added to it as commits, next to anything that people
pushed there. Nothing is ever force-pushed.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from datetime import date
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import mcp_upstream_drift as drift

BASELINE = "tools/verification/conformance/upstream-baseline.json"
PREFIX = "automation/mcp-specs-"
TITLE = "chore(mcp): catch up with MCP specification changes"
MARKER = re.compile(r"<!-- told: (\{.*\}) -->\s*$")
INTRO = f"""Specifications that Labby follows have changed. This only moves their pins; it does not change Labby.

- If Labby needs a change, push it to this branch.
- Merge when everything below is dealt with or needs nothing. Merging stops the reminders for these changes.
- Close it to be reminded again with the next weekly check.

Pins live in `{drift.REGISTRY}` and `{BASELINE}`. When the Skills text changes, `docs/contracts/skills-extension.md` names its revision too.
"""


def run(*command: str, stdin: str | None = None, token: str | None = None) -> str:
    env = {**os.environ, "GH_TOKEN": token} if token else None
    return subprocess.run(
        command, input=stdin, env=env, check=True, stdout=subprocess.PIPE, text=True
    ).stdout


def api(method: str, path: str, token: str | None = None, **fields: object):
    """Call the repository's API; as the pull request's author unless given a token."""
    url = f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}"
    if method == "GET":
        return json.loads(run("gh", "api", url, token=token))
    output = run("gh", "api", "-X", method, url, "--input", "-", stdin=json.dumps(fields), token=token)
    return json.loads(output) if output else None


def notify(number: int, body: str) -> None:
    """Comment as github-actions[bot]: GitHub tells nobody about their own posts."""
    api("POST", f"issues/{number}/comments", token=os.environ["BOT_TOKEN"], body=body)


def open_pull() -> dict | None:
    repository = os.environ["GITHUB_REPOSITORY"]
    for page in range(1, 100):
        pulls = api("GET", f"pulls?state=open&per_page=100&page={page}")
        for pull in pulls:
            head = pull["head"]
            if head["ref"].startswith(PREFIX) and (head["repo"] or {}).get("full_name") == repository:
                return pull
        if len(pulls) < 100:
            return None
    raise RuntimeError("too many open pull requests to search")


def move_pins(changes: dict) -> bool:
    """Write the new pins into the checked out tree; say whether that changed it."""
    paths = [Path(BASELINE), Path(drift.REGISTRY)]
    before = [path.read_text(encoding="utf-8") for path in paths]
    after = drift.advance({name: change["update"] for name, change in changes.items()}, *before)
    for path, text in zip(paths, after, strict=True):
        path.write_text(text, encoding="utf-8")
    return list(after) != before


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--report", type=Path, default=Path("target/mcp-upstream-drift.md"))
    parser.add_argument("--dry-run", action="store_true", help="only show how the pins would move")
    args = parser.parse_args()
    result = json.loads(args.report.with_suffix(".json").read_text())
    report = args.report.read_text()
    changes, errors = result["changes"], result["errors"]

    if args.dry_run:
        move_pins(changes)
        print(run("git", "diff", "--", BASELINE, drift.REGISTRY))
        return 0

    pull = open_pull()
    if not changes:
        if pull and not errors:
            notify(pull["number"], "Every pin is current on main, so there is nothing left to review here.")
            api("PATCH", f"pulls/{pull['number']}", state="closed")
        return 0

    marker = MARKER.search((pull or {}).get("body") or "")
    told = json.loads(marker[1]) if marker else {}
    fresh = [name for name in changes if told.get(name) != changes[name]["fingerprint"]]
    if pull:
        branch = pull["head"]["ref"]
        if fresh:
            run("git", "fetch", "--depth=1", "origin", branch)
            run("git", "checkout", "--detach", "FETCH_HEAD")
    else:
        branch = f"{PREFIX}{date.today().isoformat()}-{os.environ['GITHUB_RUN_ID']}"
    if fresh and move_pins({name: changes[name] for name in fresh}):
        run("git", "commit", "-m", TITLE, "--", BASELINE, drift.REGISTRY)
        run("git", "push", "origin", f"HEAD:refs/heads/{branch}")

    now = {name: told[name] for name in errors if name in told}
    now |= {name: change["fingerprint"] for name, change in changes.items()}
    body = f"{INTRO}\n{report}\n<!-- told: {json.dumps(now)} -->\n"
    news = "\n".join(f"- {changes[name]['summary']}" for name in fresh)
    if pull:
        # Before the marker moves: if this fails, the next run still counts it as new.
        if fresh:
            notify(pull["number"], f"New since the last check:\n\n{news}")
        api("PATCH", f"pulls/{pull['number']}", body=body)
        return 0
    number = api("POST", "pulls", title=TITLE, head=branch, base="main", body=body)["number"]
    notify(number, f"@jmagar, specifications that Labby follows have changed:\n\n{news}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
