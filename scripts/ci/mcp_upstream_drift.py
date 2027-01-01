#!/usr/bin/env python3
"""Report changes in the MCP specifications Labby follows and map them to its code.

Each followed specification is one `Item`. The extensions Labby implements
behind a setting are read from `McpExtension::spec` in
`crates/labby-runtime/src/mcp_extensions.rs`, and the rmcp version from
`Cargo.toml`. Everything else is pinned in
`tools/verification/conformance/upstream-baseline.json`.
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import json
import os
import re
import tomllib
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any


ROOT = Path(__file__).resolve().parents[2]
API = "https://api.github.com/repos"
REGISTRY = "crates/labby-runtime/src/mcp_extensions.rs"
# Where a repository that holds one extension keeps its text and the scenarios
# that test it. The rest of such a repository is SDKs, examples and project files.
SPEC_DIRECTORIES = ("specification/", "schema/", "schemes/", "docs/", "conformance/")
SPEC_RELEASE = re.compile(r"(\d{4}-\d{2}-\d{2})([\w.-]*)")
RMCP_REPOSITORY = "modelcontextprotocol/rust-sdk"
RMCP_RELEASE = re.compile(r"rmcp-v(\d+)\.(\d+)\.(\d+)")
LISTED_FILES = 20


def api_json(url: str, token: str | None) -> Any:
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "labby-mcp-drift-watch",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=30) as response:
        return json.load(response)


@dataclass
class Item:
    """One followed specification, and what changed since Labby's pin."""

    id: str
    name: str
    pinned: str
    current: str
    # What moved, in short lines. Empty means nothing relevant changed.
    changes: list[str] = field(default_factory=list)
    files: list[str] = field(default_factory=list)
    link: str | None = None
    code: tuple[str, ...] = ()
    notes: str = ""
    # What is new, as opposed to where the repository's head happens to be.
    fingerprint: str = ""
    # The pin values that say this change was dealt with.
    update: dict[str, str] = field(default_factory=dict)
    # The same values as they are now.
    pin: dict[str, str] = field(default_factory=dict)
    # Why this could not be compared. Never the same as "nothing changed".
    error: str = ""


def registry_extensions(source: str) -> list[dict[str, Any]]:
    """Read the pins from the Rust registry, which is their only home.

    Anything this cannot read is an error: a skipped entry would be an
    extension that nobody hears about.
    """
    declared = re.search(r"pub const ALL: \[Self; (\d+)\]", source)
    specs = re.findall(r"ExtensionSpec \{\s*(setting: .*?)\n\s*\},", source, re.DOTALL)
    if not declared or len(specs) != int(declared[1]):
        raise ValueError(f"cannot read every extension in {REGISTRY}; found {len(specs)}")
    entries = []
    for body in specs:
        values = {}
        for name in ("setting", "spec", "revision"):
            match = re.search(rf'\b{name}:\s*"([^"]+)"', body)
            if not match:
                raise ValueError(f"an extension in {REGISTRY} has no literal `{name}`")
            values[name] = match[1]
        url = re.fullmatch(
            r"https://github\.com/([\w.-]+/[\w.-]+?)(?:/blob/([^/]+)/(.+))?/?", values["spec"]
        )
        if not url:
            raise ValueError(f"`{values['setting']}` in {REGISTRY} does not link to GitHub")
        entries.append(
            {
                "id": f"extension:{values['setting']}",
                "name": f"`{values['setting']}` extension",
                "repository": url[1],
                "ref": url[2] or "HEAD",
                "commit": values["revision"],
                "watched_paths": [url[3]] if url[3] else list(SPEC_DIRECTORIES),
                "code": [REGISTRY, "crates/labby/src/mcp/extensions.rs"],
            }
        )
    return entries


def watched_blobs(
    repository: str, commit: str, watched: list[str], token: str | None
) -> dict[str, str]:
    """Map each watched file at `commit` to its content hash.

    Two trees are compared instead of asking GitHub for a comparison, which
    lists 300 files at most and so can leave out the one that matters.
    """
    tree = api_json(f"{API}/{repository}/git/trees/{commit}?recursive=1", token)
    if tree["truncated"]:
        raise ValueError(f"GitHub truncated the file list of {repository}")
    return {
        entry["path"]: entry["sha"]
        for entry in tree["tree"]
        if entry["type"] == "blob"
        and any(covers(path, entry["path"]) for path in watched)
    }


def covers(watched: str, path: str) -> bool:
    """Whether `watched`, a file, a `directory/` or a `prefix*`, includes `path`."""
    return path.startswith(watched.rstrip("*")) if watched.endswith(("/", "*")) else path == watched


def inspect_document(pin: dict[str, Any], head: str, token: str | None) -> Item:
    """Compare the watched files of `pin` with the same files at `head`."""
    repository, watched = pin["repository"], pin["watched_paths"]
    item = Item(
        id=pin["id"],
        name=pin["name"],
        pinned=pin["commit"][:12],
        current=head[:12],
        link=f"https://github.com/{repository}/compare/{pin['commit']}...{head}",
        code=tuple(pin.get("code", ())),
        notes=f"Labby follows {pin['follows']}." if "follows" in pin else "",
    )
    before = watched_blobs(repository, pin["commit"], watched, token)
    if not before:
        raise ValueError(f"{pin['name']}: none of {watched} exists at the pinned commit")
    after = before if head == pin["commit"] else watched_blobs(repository, head, watched, token)
    # Accepting a pin without one of its paths would stop following that path for
    # good. A proposal's file is renamed when it gets its number.
    gone = [
        path
        for path in watched
        if any(covers(path, name) for name in before) and not any(covers(path, name) for name in after)
    ]
    if gone if "pull_request" not in pin else not after:
        raise ValueError(f"{pin['name']}: {gone} moved or was removed; update what is watched")
    differing = [path for path in sorted(before.keys() | after.keys()) if before.get(path) != after.get(path)]
    for path in differing:
        verb = "added" if path not in before else "removed" if path not in after else "changed"
        item.files.append(f"{printable(path)} ({verb})")
    if len(differing) == 1:
        # A comparison page also stops at 300 files, so go to the file itself.
        item.link = f"https://github.com/{repository}/commits/{head}/{urllib.parse.quote(differing[0])}"
    if item.files:
        item.changes.append("the specification text changed")
        item.update["commit"] = head
        item.fingerprint = digest(after)
    return item


def printable(text: str) -> str:
    """Keep upstream text inside the code span, and the comment markers, around it."""
    return re.sub(r"[`<>\x00-\x1f]", "?", text)


def digest(value: Any) -> str:
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()[:16]


def inspect_extension(pin: dict[str, Any], token: str | None) -> Item:
    head = api_json(f"{API}/{pin['repository']}/commits/{pin['ref']}", token)["sha"]
    return inspect_document(pin, head, token)


def inspect_proposal(pin: dict[str, Any], token: str | None) -> Item:
    """Follow a specification that is still a pull request: its text and its status."""
    number = pin["pull_request"]
    pull = api_json(f"{API}/{pin['repository']}/pulls/{number}", token)
    stages = ("draft", "proposal", "in-review", "accepted", "final", "rejected", "withdrawn", "dormant")
    labels = {label["name"].lower() for label in pull["labels"]}
    state = "merged" if pull["merged"] else pull["state"]
    status = ", ".join([state, *(stage for stage in stages if stage in labels)])
    head = pull["head"]["sha"]
    if pull["merged"]:  # from here on the text is edited on the main branch
        head = api_json(f"{API}/{pin['repository']}/commits/{pull['base']['ref']}", token)["sha"]
    item = inspect_document(pin, head, token)
    # A plain github.com link would leave a mention on the upstream pull request.
    item.link = f"https://redirect.github.com/{pin['repository']}/pull/{number}"
    if status != pin["status"]:
        item.changes.insert(0, f"status went from `{pin['status']}` to `{status}`")
        item.fingerprint = digest([item.fingerprint, status])
        item.update["status"] = status
    return item


def release_order(tag: str) -> tuple[str, bool, list[int]]:
    """Order specification releases: by date, candidates first, RC.9 before RC.10."""
    date, suffix = SPEC_RELEASE.fullmatch(tag).groups()
    return date, suffix in ("", "-final"), [int(part) for part in re.findall(r"\d+", suffix)]


def inspect_core(spec: dict[str, Any], token: str | None) -> Item:
    """Follow the dated specification and the newest release, or candidate, after it.

    The dated text is also corrected in place on the main branch, while the
    release tag stays where it was.
    """
    item = inspect_extension(spec, token)
    later = []
    for release in api_json(f"{API}/{spec['repository']}/releases?per_page=30", token):
        version = SPEC_RELEASE.fullmatch(release["tag_name"])
        if version and not release["draft"] and version[1] > spec["protocol_version"]:
            later.append((release_order(release["tag_name"]), release["tag_name"]))
    reviewed = spec.get("reviewed_release")
    if later and (not reviewed or max(later)[0] > release_order(reviewed)):
        (_, final, _), tag = max(later)
        item.changes.insert(0, f"new {'release' if final else 'pre-release'} `{tag}`")
        item.link = f"https://github.com/{spec['repository']}/releases/tag/{tag}"
        item.fingerprint = digest([item.fingerprint, tag])
        item.update["reviewed_release"] = tag
    return item


def version_order(version: str) -> tuple[int, ...]:
    return tuple(int(part) for part in version.split("."))


def inspect_rmcp(pin: dict[str, str], token: str | None) -> Item:
    """Compare the rmcp version in Cargo.toml, a fork of that release, with upstream."""
    version = pin["version"]
    releases = api_json(f"{API}/{RMCP_REPOSITORY}/releases?per_page=100", token)
    stable = [
        tuple(int(part) for part in match.groups())
        for release in releases
        if not release["draft"]
        and not release["prerelease"]
        and (match := RMCP_RELEASE.fullmatch(release["tag_name"]))
    ]
    if not stable:
        raise ValueError("no stable rmcp release found")
    latest = ".".join(map(str, max(stable)))
    item = Item(
        id="rmcp",
        name="Rust SDK (rmcp)",
        pinned=version,
        current=latest,
        link=f"https://github.com/{RMCP_REPOSITORY}/releases/tag/rmcp-v{latest}",
        code=("Cargo.toml",),
    )
    if max(stable) > max(version_order(version), version_order(pin.get("reviewed_release", "0"))):
        item.changes.append(f"new release `{latest}`")
        item.fingerprint = latest
        item.update["reviewed_release"] = latest
    return item


def inspect_suite(pin: dict[str, Any], _token: str | None) -> Item:
    """Follow the official conformance package, which gains scenarios over time."""
    package = pin["npm_package"]
    # Not GitHub, so the token stays out of this request.
    latest = api_json(f"https://registry.npmjs.org/{package}/{pin['npm_dist_tag']}", None)["version"]
    item = Item(
        id=pin["id"],
        name=pin["name"],
        pinned=pin["version"],
        current=latest,
        link=f"https://www.npmjs.com/package/{package}",
        code=("scripts/ci/mcp-conformance.sh", "tools/verification/conformance/"),
    )
    if latest not in (pin["version"], pin.get("reviewed_release")):
        item.changes.append(f"new release `{printable(latest)}`")
        item.fingerprint = latest
        item.update["reviewed_release"] = printable(latest)
    return item


def advance(
    updates: dict[str, dict[str, str]], baseline: str, registry: str
) -> tuple[str, str, list[str]]:
    """Write `Item.update` values into the two files that hold pins.

    Also return the names that have no pin in these files.
    """
    pins = json.loads(baseline)
    homes = {
        "core": pins["mcp_spec"],
        "rmcp": pins["rmcp_production"],
        "conformance": pins["conformance"],
        "skills": pins["skills_extension"],
        **{f"extension:{pin['name']}": pin for pin in pins["extensions"]},
        **{f"proposal:{pin['pull_request']}": pin for pin in pins["proposals"]},
    }
    missing = []
    for identity, update in updates.items():
        if not update:
            continue
        if identity in homes:
            homes[identity].update(update)
            continue
        setting = identity.removeprefix("extension:")
        registry, replaced = re.subn(
            rf'(\bsetting:\s*"{re.escape(setting)}".*?\brevision:\s*)"([^"]*)",[^\n]*',
            # A comment after the revision names its version, so it goes when the pin moves.
            lambda match: match[0]
            if match[2] == update["commit"]
            else f'{match[1]}"{update["commit"]}",',
            registry,
            count=1,
            flags=re.DOTALL,
        )
        if not replaced:
            missing.append(identity)
    return json.dumps(pins, indent=2) + "\n", registry, missing


def inspect_all(
    baseline: dict[str, Any], registry: str, manifest: str, token: str | None
) -> list[Item]:
    """Inspect everything. One that fails does not hide changes in the others."""
    core = baseline["mcp_spec"]
    core = {
        **core,
        "id": "core",
        "name": f"MCP specification {core['protocol_version']}",
        "code": ["crates/labby/src/mcp/", "docs/surfaces/MCP_CONFORMANCE.md"],
    }
    version = tomllib.loads(manifest)["workspace"]["dependencies"]["rmcp"]["version"].lstrip("=")
    rmcp = {**baseline["rmcp_production"], "id": "rmcp", "version": version}
    suite = {**baseline["conformance"], "id": "conformance", "name": "Conformance test suite"}
    work = [
        (inspect_core, core),
        *(
            (inspect_extension, pin)
            for pin in (
                {**baseline["skills_extension"], "id": "skills"},
                *({**pin, "id": f"extension:{pin['name']}"} for pin in baseline["extensions"]),
                *registry_extensions(registry),
            )
        ),
        *(
            (inspect_proposal, {**pin, "id": f"proposal:{pin['pull_request']}"})
            for pin in baseline["proposals"]
        ),
    ]
    items = []
    for inspect, pin, name, pinned in [
        (inspect_rmcp, rmcp, "Rust SDK (rmcp)", version),
        (inspect_suite, suite, suite["name"], suite["version"]),
        *((inspect, pin, pin["name"], pin["commit"][:12]) for inspect, pin in work),
    ]:
        try:
            item = inspect(pin, token)
            item.pin = {
                key: pin[key] for key in ("commit", "status", "reviewed_release") if key in pin
            }
            items.append(item)
        except (OSError, ValueError, KeyError, http.client.HTTPException) as error:
            items.append(
                Item(id=pin["id"], name=name, pinned=pinned, current="?", error=printable(f"{type(error).__name__}: {error}"))
            )
    return items


def describe(item: Item) -> list[str]:
    """The report section of one changed specification."""
    shown = [f"- `{path}`" for path in item.files[:LISTED_FILES]]
    if len(item.files) > LISTED_FILES:
        shown.append(f"- and {len(item.files) - LISTED_FILES} more")
    summary = "; ".join(item.changes)
    return [
        f"### {item.name}",
        "",
        f"{summary[0].upper()}{summary[1:]}. Labby was checked against `{item.pinned}`. "
        f"[See what changed]({item.link}).{' ' + item.notes if item.notes else ''}",
        "",
        *shown,
        *([""] if shown else []),
        f"Labby code to review: {', '.join(f'`{path}`' for path in item.code)}",
        "",
    ]


def generate_report(items: list[Item]) -> str:
    changed = [item for item in items if item.changes]
    failed = [item for item in items if item.error]
    return "\n".join(
        [
            f"**{len(changed)} of {len(items)} changed since Labby was last checked against them.**",
            "",
            *(line for item in changed for line in describe(item)),
            *(["## Could not be compared", ""] if failed else []),
            *(f"- {item.name}: `{item.error}`" for item in failed),
            *([""] if failed else []),
            "## Everything that is followed",
            "",
            "| Specification | Labby's pin | Now | Relevant change |",
            "|---|---|---|---|",
            *(
                f"| {item.name} | `{item.pinned}` | `{item.current}` | {'unknown' if item.error else 'yes' if item.changes else 'no'} |"
                for item in items
            ),
            "",
        ]
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--baseline",
        type=Path,
        default=ROOT / "tools/verification/conformance/upstream-baseline.json",
    )
    parser.add_argument("--registry", type=Path, default=ROOT / REGISTRY)
    parser.add_argument("--output", type=Path, default=Path("target/mcp-upstream-drift.md"))
    args = parser.parse_args()
    items = inspect_all(
        json.loads(args.baseline.read_text()),
        args.registry.read_text(),
        (ROOT / "Cargo.toml").read_text(),
        os.environ.get("GITHUB_TOKEN"),
    )
    report = generate_report(items)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(report)
    # Read by mcp_upstream_pr.py, which comments only on a fingerprint it has not told.
    changes = {
        item.id: {
            "fingerprint": item.fingerprint,
            "summary": f"**{item.name}**: {'; '.join(item.changes)}. [See what changed]({item.link}).",
            "update": item.update,
        }
        for item in items
        if item.changes
    }
    errors = [item.id for item in items if item.error]
    args.output.with_suffix(".json").write_text(
        json.dumps(
            {"changes": changes, "errors": errors, "pins": {item.id: item.pin for item in items}},
            indent=2,
        )
    )
    print(report, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
