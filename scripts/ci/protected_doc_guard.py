#!/usr/bin/env python3
"""Fail pull requests that touch protected historical documentation without approval."""

from __future__ import annotations

import argparse
import http.client
import json
import os
import sys
import urllib.parse
import urllib.request

PROTECTED_PREFIXES = ("docs/sessions/", "docs/superpowers/")
DEFAULT_APPROVAL_LABEL = "protected-docs-approved"
MAX_PR_FILES = 3000
PAGE_SIZE = 100


def protected_paths(paths: list[str]) -> list[str]:
    return sorted({path for path in paths if path.startswith(PROTECTED_PREFIXES)})


def entry_paths(entry: object) -> list[str]:
    """Return the path of a listed file and, for a moved file, the path it left."""
    if not isinstance(entry, dict):
        raise RuntimeError("GitHub pull-request file entry was not an object")
    status, previous = entry.get("status"), entry.get("previous_filename")
    paths = [entry.get("filename")]
    # A copy leaves its source unchanged, so only its own path counts.
    if status == "renamed" or (previous is not None and status != "copied"):
        paths.append(previous)
    if not all(isinstance(path, str) and path for path in paths):
        raise RuntimeError("GitHub pull-request file entry had a missing or invalid path")
    return paths


def fetch_pull_request_files(repo: str, pr_number: int, token: str) -> list[str]:
    api = os.environ.get("GITHUB_API_URL", "https://api.github.com").rstrip("/")
    repo_path = urllib.parse.quote(repo, safe="/")
    paths: list[str] = []
    for page in range(1, MAX_PR_FILES // PAGE_SIZE + 1):
        url = f"{api}/repos/{repo_path}/pulls/{pr_number}/files?per_page={PAGE_SIZE}&page={page}"
        request = urllib.request.Request(
            url,
            headers={
                "Accept": "application/vnd.github+json",
                "Authorization": f"Bearer {token}",
                "User-Agent": "labby-protected-doc-guard",
                "X-GitHub-Api-Version": "2022-11-28",
            },
        )
        with urllib.request.urlopen(request, timeout=30) as response:
            payload = json.load(response)
            has_next_page = 'rel="next"' in response.headers.get("Link", "")
        if not isinstance(payload, list):
            raise RuntimeError("GitHub pull-request files response was not a list")
        for entry in payload:
            paths.extend(entry_paths(entry))
        if len(payload) < PAGE_SIZE and not has_next_page:
            return paths
    raise RuntimeError(
        f"pull request reaches GitHub's {MAX_PR_FILES}-file API cap; "
        "cannot prove protected paths are absent"
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", required=True)
    parser.add_argument("--pr-number", required=True, type=int)
    parser.add_argument("--approved", required=True, choices=("true", "false"))
    parser.add_argument("--approval-label", default=DEFAULT_APPROVAL_LABEL)
    args = parser.parse_args()

    if args.approved == "true":
        print(f"protected-docs: explicit approval present via {args.approval_label}")
        return 0

    token = os.environ.get("GITHUB_TOKEN", "").strip()
    if not token:
        print("protected-docs: GITHUB_TOKEN is required", file=sys.stderr)
        return 2

    try:
        protected = protected_paths(fetch_pull_request_files(args.repo, args.pr_number, token))
    except (OSError, RuntimeError, ValueError, http.client.HTTPException) as exc:
        print(f"protected-docs: failed to inspect pull request files: {exc}", file=sys.stderr)
        return 2

    if not protected:
        print("protected-docs: no protected historical/work-product paths changed")
        return 0

    print(
        f"::error title=Protected documentation requires approval::Changes under docs/sessions or docs/superpowers require the maintainer label {args.approval_label}."
    )
    print("protected-docs: blocked paths:", file=sys.stderr)
    for path in protected:
        print(f"  {json.dumps(path)}", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
