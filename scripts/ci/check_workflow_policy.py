#!/usr/bin/env python3
"""Validate the repository workflow shape on a GitHub-hosted runner."""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re
import sys

import yaml


SHA = re.compile(r"^[0-9a-f]{40}$")
DOWNLOAD_ARTIFACT_SHA = "d3f86a106a0bac45b974a628896c90dbdf5c8093"
NEEDS_OUTPUT = re.compile(r"needs\.([A-Za-z0-9_-]+)\.outputs\.([A-Za-z_][A-Za-z0-9_-]*)")
NEEDS_RESULT = re.compile(r"needs\.([A-Za-z0-9_-]+)\.result")
# Jobs allowed on the organization's privileged self-hosted fleet, as
# (workflow file, job id). Each one is additionally required to be
# non-blocking and to refuse fork pull requests.
FARM_ROUTED_JOBS = {("ci.yml", "test")}
SAME_REPOSITORY_GUARD = "github.event.pull_request.head.repo.full_name == github.repository"


FARM_ACCEPTANCE_FILE = "farm-runner-smoke.yml"
# Reviewed fixed probe only; changing its body requires a new explicit review.
# This is a repository policy guard, not a trust boundary against repo writers.
FARM_ACCEPTANCE_PROBE_SHA256 = "b7958d4255b0bc96cf31d1116bc3b1d3e7345f891b8512a95dae14e3b314517c"


# Runner labels that GitHub hosts and this repository uses. Any other selector
# may match a self-hosted runner, whose labels and groups can have any name.
HOSTED_RUNNERS = {"ubuntu-24.04", "ubuntu-24.04-arm", "macos-15"}
MATRIX_RUNNER = re.compile(r"\$\{\{\s*(?:matrix\.([\w-]+)|(fromJSON)\(\s*matrix\.([\w-]+)\s*\))\s*\}\}")


def github_hosted(job: dict) -> bool:
    """True when every runner `job` can select is a known GitHub-hosted one."""
    runner = job.get("runs-on")
    selectors = [runner]
    expression = MATRIX_RUNNER.fullmatch(runner.strip()) if isinstance(runner, str) else None
    if expression:
        key = expression[1] or expression[3]
        strategy = job.get("strategy")
        matrix = strategy.get("matrix") if isinstance(strategy, dict) else None
        if not isinstance(matrix, dict):
            return False
        values, include = matrix.get(key, []), matrix.get("include", [])
        if not isinstance(values, list) or not isinstance(include, list):
            return False
        selectors = values + [entry[key] for entry in include if isinstance(entry, dict) and key in entry]
        if expression[2]:
            try:
                selectors = [json.loads(selector) for selector in selectors]
            except (TypeError, ValueError):
                return False
    labels = [label for selector in selectors for label in (selector if isinstance(selector, list) else [selector])]
    return bool(labels) and all(isinstance(label, str) and label in HOSTED_RUNNERS for label in labels)


def farm_acceptance_errors(path: pathlib.Path, workflow: dict) -> list[str]:
    error = [f"{path}: Farm acceptance must remain one manual, credentialless, fixed bounded probe"]
    if path.name != FARM_ACCEPTANCE_FILE or set(workflow) != {"name", "on", "permissions", "concurrency", "jobs"}:
        return error
    triggers = workflow.get("on")
    if not isinstance(triggers, dict) or set(triggers) != {"workflow_dispatch"}:
        return error
    dispatch = triggers["workflow_dispatch"]
    if not isinstance(dispatch, dict) or set(dispatch) != {"inputs"}:
        return error
    inputs = dispatch["inputs"]
    if not isinstance(inputs, dict) or set(inputs) != {"runner_label"}:
        return error
    label = inputs["runner_label"]
    if not isinstance(label, dict) or set(label) != {"description", "required", "type"} or label.get("required") != "true" or label.get("type") != "string":
        return error
    if workflow["permissions"] != {} or workflow["concurrency"] != {"group": "farm-native-acceptance-${{ inputs.runner_label }}", "cancel-in-progress": "false"}:
        return error
    jobs = workflow["jobs"]
    if not isinstance(jobs, dict) or set(jobs) != {"smoke"}:
        return error
    job = jobs["smoke"]
    if not isinstance(job, dict) or set(job) != {"name", "runs-on", "timeout-minutes", "permissions", "steps"}:
        return error
    if job["runs-on"] != ["self-hosted", "Linux", "X64", "${{ inputs.runner_label }}"] or job["timeout-minutes"] != "5" or job["permissions"] != {}:
        return error
    steps = job["steps"]
    if not isinstance(steps, list) or len(steps) != 1 or not isinstance(steps[0], dict):
        return error
    step = steps[0]
    if set(step) != {"name", "shell", "timeout-minutes", "env", "run"} or step["shell"] != "bash" or step["timeout-minutes"] != "1":
        return error
    if step["env"] != {"OBSERVED_RUNNER_OS": "${{ runner.os }}", "OBSERVED_RUNNER_ARCH": "${{ runner.arch }}", "REQUESTED_RUNNER_LABEL": "${{ inputs.runner_label }}"}:
        return error
    if not isinstance(step["run"], str) or hashlib.sha256(step["run"].encode()).hexdigest() != FARM_ACCEPTANCE_PROBE_SHA256:
        return error
    return []


def external_use_errors(path: pathlib.Path, use: str) -> list[str]:
    errors = []
    if use.startswith("./"):
        return errors
    if use.startswith("docker://"):
        if "@sha256:" not in use:
            errors.append(f"{path}: mutable container action {use}")
        return errors
    if "@" not in use or not SHA.fullmatch(use.rsplit("@", 1)[1]):
        errors.append(f"{path}: mutable external action {use}")
    if use.startswith("actions/download-artifact@") and use != f"actions/download-artifact@{DOWNLOAD_ARTIFACT_SHA}":
        errors.append(
            f"{path}: actions/download-artifact must use reviewed revision "
            f"{DOWNLOAD_ARTIFACT_SHA}, found {use}"
        )
    return errors


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--release-file-regex", required=True)
    parser.add_argument("--allow-arm64", action="store_true")
    args = parser.parse_args()

    release_re = re.compile(args.release_file_regex)
    errors: list[str] = []
    root = pathlib.Path(".github/workflows")

    for path in sorted((*root.glob("*.yml"), *root.glob("*.yaml"))):
        text = path.read_text()
        data = yaml.load(text, Loader=yaml.BaseLoader) or {}
        is_release = bool(release_re.search(path.as_posix()))

        if "permissions" not in data:
            errors.append(f"{path}: missing top-level permissions")
        if not args.allow_arm64 and re.search(
            r"(?i)\b(arm64|aarch64|linux/arm64|setup-qemu)\b", text
        ):
            errors.append(f"{path}: ARM/QEMU contract is forbidden")

        for match in re.finditer(r"(?m)^\s*uses:\s*([^#\s]+)", text):
            use = match.group(1)
            errors.extend(external_use_errors(path, use))

        if path.name == FARM_ACCEPTANCE_FILE:
            errors.extend(farm_acceptance_errors(path, data))

        jobs = data.get("jobs", {})
        for name, job in jobs.items():
            if not isinstance(job, dict) or "uses" in job:
                continue
            if "timeout-minutes" not in job:
                errors.append(f"{path}:{name}: missing timeout-minutes")
            runner = str(job.get("runs-on", ""))
            farm_routed = not github_hosted(job)
            if farm_routed and path.name == FARM_ACCEPTANCE_FILE:
                # The separately reviewed manual acceptance has no PR/push
                # trigger, source checkout, secret, or product merge-gate role.
                pass
            elif farm_routed and (path.name, name) not in FARM_ROUTED_JOBS:
                errors.append(
                    f"{path}:{name}: self-hosted runner selector {runner};"
                    f" GitHub-hosted labels are {', '.join(sorted(HOSTED_RUNNERS))}"
                )
            elif farm_routed:
                # The farm is privileged (DinD on an Unraid host). A sanctioned
                # job must neither gate a merge nor execute fork-PR code.
                if job.get("continue-on-error") != "true":
                    errors.append(f"{path}:{name}: farm-routed job must set continue-on-error")
                if SAME_REPOSITORY_GUARD not in str(job.get("if", "")):
                    errors.append(f"{path}:{name}: farm-routed job must refuse fork pull requests")
            if is_release and farm_routed:
                errors.append(f"{path}:{name}: heavy release job is farm-routed")

            if "always()" in str(job.get("if", "")) and NEEDS_RESULT.search(str(job)):
                body = str(job)
                inspected = set(NEEDS_RESULT.findall(body))
                consumed = {producer for producer, _ in NEEDS_OUTPUT.findall(body)}
                needs = job.get("needs") or []
                if isinstance(needs, str):
                    needs = [needs]
                for dependency in needs:
                    if dependency not in inspected and dependency not in consumed:
                        errors.append(
                            f"{path}:{name}: aggregate gate needs `{dependency}` but never"
                            f" reads needs.{dependency}.result"
                        )

        for producer, key in sorted(set(NEEDS_OUTPUT.findall(text))):
            job = jobs.get(producer)
            if not isinstance(job, dict) or "uses" in job:
                continue
            if key not in (job.get("outputs") or {}):
                errors.append(
                    f"{path}: needs.{producer}.outputs.{key} is never declared by job"
                    f" `{producer}`"
                )

    if errors:
        print("\n".join(f"::error::{error}" for error in errors))
        return 1
    print(
        "Workflow policy satisfied: every job is GitHub-hosted except the "
        f"{len(FARM_ROUTED_JOBS)} sanctioned farm-routed job(s), which are "
        "non-blocking and refuse fork pull requests; the separate manual "
        "Farm acceptance is restricted to its reviewed fixed probe."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
