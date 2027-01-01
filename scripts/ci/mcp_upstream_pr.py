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
# The part of the description that this script owns. People can write around it.
BLOCK = re.compile(r"<!-- mcp-specs (\{.*?\}) -->\r?\n.*?<!-- /mcp-specs -->", re.DOTALL)
BOT = "github-actions[bot]"
INTRO = f"""Specifications that Labby follows have changed. This only moves their pins; it does not change Labby.

- If Labby needs a change, push it to this branch.
- Merge when everything below is dealt with or needs nothing. Merging stops the reminders for these changes.
- Close it to be reminded again with the next weekly check.

Pins live in `{drift.REGISTRY}` and `{BASELINE}`. When the Skills text changes, `docs/contracts/skills-extension.md` and `PINNED_COMMIT` in `skills_contract_conformance.rs` name its revision too.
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


def move_pins(updates: dict[str, dict[str, str]]) -> tuple[bool, list[str]]:
    """Write pins into the checked out tree.

    Return whether that changed it, and the names that have no pin there.
    """
    paths = [Path(BASELINE), Path(drift.REGISTRY)]
    before = [path.read_text(encoding="utf-8") for path in paths]
    *after, missing = drift.advance(updates, *before)
    for path, text in zip(paths, after, strict=True):
        path.write_text(text, encoding="utf-8")
    return after != before, missing


def has_other_work(number: int) -> bool:
    """Whether people pushed commits, not counting merges that bring in main."""
    commits = api("GET", f"pulls/{number}/commits?per_page=100")
    return any(
        commit["commit"]["author"]["name"] != BOT and len(commit["parents"]) == 1 for commit in commits
    )


def describe(body: str, told: dict[str, str], report: str) -> str:
    """Put the report into the description and keep what people wrote around it."""
    block = f"<!-- mcp-specs {json.dumps(told)} -->\n{INTRO}\n{report}\n<!-- /mcp-specs -->"
    if BLOCK.search(body):
        return BLOCK.sub(lambda _match: block, body, count=1)
    return f"{body}\n\n{block}".strip()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--report", type=Path, default=Path("target/mcp-upstream-drift.md"))
    parser.add_argument("--dry-run", action="store_true", help="only show how the pins would move")
    args = parser.parse_args()
    result = json.loads(args.report.with_suffix(".json").read_text())
    report = args.report.read_text()
    changes, errors, pins = result["changes"], result["errors"], result["pins"]
    updates = {name: change["update"] for name, change in changes.items()}

    if args.dry_run:
        move_pins(updates)
        print(run("git", "diff", "--", BASELINE, drift.REGISTRY))
        return 0

    pull = open_pull()
    number = pull["number"] if pull else 0
    body = (pull["body"] or "") if pull else ""
    block = BLOCK.search(body)
    told = json.loads(block[1]) if block else {}
    fresh = [name for name in changes if told.get(name) != changes[name]["fingerprint"]]
    # Told earlier, but upstream took it back or main has dealt with it.
    gone = [name for name in told if name not in changes and name not in errors]

    if not changes and not errors and not (pull and has_other_work(number)):
        if pull:
            notify(number, "Every pin is current on main, so there is nothing left to review here.")
            api("PATCH", f"pulls/{number}", state="closed")
        return 0

    if not pull and not fresh:
        return 0  # something could not be compared, and nothing else is new
    if pull:
        branch = pull["head"]["ref"]
        run("git", "fetch", "--depth=1", "origin", branch)
        run("git", "checkout", "--detach", "FETCH_HEAD")
    else:
        attempt = f"{os.environ['GITHUB_RUN_ID']}-{os.environ['GITHUB_RUN_ATTEMPT']}"
        branch = f"{PREFIX}{date.today().isoformat()}-{attempt}"
    # What did not change gets main's values, so that nothing stays moved that
    # upstream took back. A pin that could not be compared is left alone.
    moved, missing = move_pins(
        {name: pin for name, pin in pins.items() if name not in changes}
        | {name: pins[name] | updates[name] for name in fresh}
    )
    notes = []
    if moved:
        if pull and pull["auto_merge"]:
            # What was approved to merge is not what this is about to add.
            run("gh", "pr", "merge", str(number), "--disable-auto", "--repo", os.environ["GITHUB_REPOSITORY"])
            notes.append("I turned auto-merge off, because this pull request now covers something else.")
        run("git", "commit", "-m", TITLE, "--", BASELINE, drift.REGISTRY)
        run("git", "push", "origin", f"HEAD:refs/heads/{branch}")
        if not fresh and not gone:
            notes.append("I put back pins that no longer differ from upstream.")
    missing = [name for name in missing if name in fresh]
    if fresh or gone or notes:
        if missing:
            notes.append(
                f"This branch has no pin for {', '.join(f'`{name}`' for name in missing)}. Update it from main."
            )
        if gone:
            notes.append(f"No longer changed: {', '.join(f'`{name}`' for name in gone)}.")
        if not changes and not errors:
            notes.append("Every pin is current on main, so nothing is left to review here.")
        news = [f"- {changes[name]['summary']}" for name in fresh]
        if not pull:
            # Not marked as told yet, in case the comment below fails.
            opened = api("POST", "pulls", title=TITLE, head=branch, base="main", body=describe("", {}, report))
            number, body = opened["number"], opened["body"]
            news = ["@jmagar, specifications that Labby follows have changed:", "", *news]
        elif news:
            news = ["New since the last check:", "", *news]
        notify(number, "\n".join([*news, *([""] if news and notes else []), *notes]))

    now = {name: told[name] for name in errors if name in told}
    now |= {name: change["fingerprint"] for name, change in changes.items() if name not in missing}
    api("PATCH", f"pulls/{number}", body=describe(body, now, report))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
