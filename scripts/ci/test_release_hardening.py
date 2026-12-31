#!/usr/bin/env python3
"""Executable contracts for release hardening and publication recovery."""

from __future__ import annotations

from contextlib import closing
import hashlib
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest
import yaml

from scripts.ci.mcp_registry_canonical import manifest_sha256


ROOT = Path(__file__).resolve().parents[2]
LINUX_ASSETS = ("lab-x86_64-unknown-linux-gnu.tar.gz", "lab-x86_64-unknown-linux-gnu.tar.gz.sha256")
# Ends a hung process test. Not a performance bound: a busy host needs most of it.
LOADED_HOST_SECONDS = 90


def release_row(tag: str, *, draft: bool = False, prerelease: bool = False,
                assets: tuple[str, ...] = LINUX_ASSETS, state: str = "uploaded") -> dict:
    return {
        "tag_name": tag,
        "draft": draft,
        "prerelease": prerelease,
        "assets": [{"name": name, "state": state} for name in assets],
    }


# Actions a published build may use because, called as below, they restore
# nothing from the GitHub Actions cache or a shared compiler cache. Check a new
# action's inputs and defaults before adding it.
CACHE_FREE_ACTIONS = {
    "actions/checkout", "actions/download-artifact", "actions/upload-artifact",
    "actions/attest-build-provenance", "anchore/sbom-action/download-syft",
    "dtolnay/rust-toolchain", "pnpm/action-setup", "actions/setup-node",
    "dinglebear-ai/workflows/.github/workflows/mcp-registry-publish.yml",
}
CACHE_GATE = "inputs.enable-cache == 'true'"


def publishing_workflows() -> set[str]:
    """Workflows that sign or publish, plus the local workflows they call."""
    workflows = {
        path.name: yaml.load(path.read_text(), Loader=yaml.BaseLoader)
        for path in (ROOT / ".github/workflows").glob("*.y*ml")
    }
    found = set()
    for name, workflow in workflows.items():
        jobs = workflow["jobs"].values()
        for permissions in (workflow.get("permissions"), *(job.get("permissions") for job in jobs)):
            granted = permissions if isinstance(permissions, dict) else {}
            if permissions == "write-all" or "write" in (
                granted.get(scope) for scope in ("id-token", "attestations", "packages")
            ):
                found.add(name)
        scripts = "\n".join(step.get("run", "") for job in jobs for step in job.get("steps", []))
        if re.search(r"(npm|cargo) publish|gh release (create|upload)|upload-immutable-release-assets", scripts):
            found.add(name)
    pending = list(found)
    while pending:
        for job in workflows[pending.pop()]["jobs"].values():
            use = job.get("uses", "")
            called = Path(use).name
            if use.startswith("./") and called not in found:
                found.add(called)
                pending.append(called)
    return found


def restored_caches(steps: list[dict], gated_off: bool = False) -> list[str]:
    """Name every way these steps, or the local actions they call, turn a cache on."""
    problems = []
    for step in steps:
        condition = " ".join(step.get("if", "").split())
        # Without its parenthesised groups the condition must stay a plain
        # conjunction, or another alternative could run the step.
        plain = re.sub(r"\([^()]*\)", "", condition)
        if gated_off and condition.startswith(CACHE_GATE) and "||" not in plain:
            continue
        use = step.get("uses", "")
        inputs = {
            key: "" if gated_off and re.fullmatch(
                r"\$\{\{ " + re.escape(CACHE_GATE) + r" && '[^']*' \|\| '' \}\}", value) else value
            for key, value in (step.get("with") or {}).items()
        }
        if use.startswith("./"):
            action = yaml.load((ROOT / use / "action.yml").read_text(), Loader=yaml.BaseLoader)
            off = inputs.get("enable-cache") == "false"
            if not off:
                problems.append(f"{use} is not called with enable-cache: \"false\"")
            problems += restored_caches(action["runs"]["steps"], gated_off=off)
        elif use:
            action = use.split("@")[0]
            if action not in CACHE_FREE_ACTIONS:
                problems.append(f"{use} is not a reviewed cache-free action")
            if inputs.get("cache", "false") not in ("", "false"):
                problems.append(f"{use} sets cache: {inputs['cache']}")
            # setup-node also turns its npm cache on by itself, from package.json.
            if action == "actions/setup-node" and inputs.get("package-manager-cache") != "false":
                problems.append(f"{use} leaves package-manager-cache on")
    return problems


def resolve_baseline(releases: list, merged: list[str], candidate: str = "v1.16.1",
                     assets: tuple[str, ...] = LINUX_ASSETS) -> subprocess.CompletedProcess:
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        (work / "releases.json").write_text(json.dumps(releases))
        (work / "merged.txt").write_text("\n".join(merged) + "\n")
        command = [
            sys.executable, str(ROOT / "scripts/ci/resolve-n-minus-one-baseline.py"),
            "--candidate", candidate,
            "--releases", str(work / "releases.json"),
            "--merged-tags", str(work / "merged.txt"),
        ]
        for asset in assets:
            command += ["--asset", asset]
        return subprocess.run(command, text=True, capture_output=True, check=False)


def resolve_arm_baseline(releases: list, merged: list[str], candidate: str = "v2.3.3") -> subprocess.CompletedProcess:
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        (work / "releases.json").write_text(json.dumps(releases))
        (work / "merged.txt").write_text("\n".join(merged) + "\n")
        return subprocess.run([
            sys.executable, str(ROOT / "scripts/ci/resolve_arm64_n_minus_one.py"),
            "--candidate", candidate, "--releases", str(work / "releases.json"),
            "--merged-tags", str(work / "merged.txt"),
        ], text=True, capture_output=True, check=False)


class ReleaseWorkflowContractTests(unittest.TestCase):
    def test_pr_arm64_smoke_uses_exact_head_and_cannot_publish(self):
        workflow = yaml.load((ROOT / '.github/workflows/arm64-package-smoke.yml').read_text(), Loader=yaml.BaseLoader)
        # Pull requests smoke ARM64 only for packaging, toolchain, and
        # native-build inputs. Matching main pushes warm the cache.
        self.assertEqual(['pull_request', 'push', 'schedule', 'workflow_dispatch'], list(workflow['on']))
        self.assertEqual({'branches': ['main'], 'paths': workflow['on']['pull_request']['paths']},
                         workflow['on']['push'])
        self.assertTrue(workflow['on']['schedule'][0]['cron'])
        # Push, nightly, and manual runs share refs/heads/main. Only a newer
        # run of the same event may cancel one.
        self.assertEqual(
            'arm64-package-smoke-${{ github.event_name }}-${{ github.event.pull_request.number || github.ref }}',
            workflow['concurrency']['group'])
        paths = set(workflow['on']['pull_request']['paths'])
        for build_input in ('rust-toolchain.toml', '.cargo/**', 'crates/*/build.rs', '.github/actions/build-gateway-admin/**', '.github/actions/setup-rust-kache/**', '.github/workflows/release.yml'):
            self.assertIn(build_input, paths)
        # Dependency and version bumps are covered by the nightly smoke.
        for broad in ('crates/**', 'docs/**', 'plugins/**', 'scripts/**', 'Cargo.toml', 'Cargo.lock', 'crates/*/Cargo.toml'):
            self.assertNotIn(broad, paths)
        self.assertEqual({'contents': 'read'}, workflow['permissions'])
        job = workflow['jobs']['package-smoke']
        self.assertEqual('ubuntu-24.04-arm', job['runs-on'])
        steps = job['steps']
        checkout = steps[0]
        self.assertEqual('${{ github.event.pull_request.head.repo.full_name || github.repository }}', checkout['with']['repository'])
        self.assertEqual('${{ github.event.pull_request.head.sha || github.sha }}', checkout['with']['ref'])
        self.assertEqual('false', checkout['with']['persist-credentials'])
        checks = workflow['jobs']['frontend-checks']
        self.assertEqual(job['runs-on'], checks['runs-on'])
        self.assertEqual(checkout, checks['steps'][0])
        for task, phase in ((checks, 'checks'), (job, 'export')):
            self.assertNotIn('needs', task)
            web = next(step for step in task['steps'] if step.get('uses') == './.github/actions/build-gateway-admin')
            self.assertEqual(phase, web['with']['phase'])
            if phase == 'export':
                self.assertEqual('false', web['with']['enable-cache'])
        run_steps = '\n'.join(step.get('run', '') for step in steps)
        self.assertIn('cargo build --package labby --bin labby --all-features --locked --release', run_steps)
        self.assertIn('test "$(uname -m)" = aarch64', run_steps)
        self.assertIn('sha256sum --check --strict', run_steps)
        self.assertIn('tar -C candidate -xzf', run_steps)
        self.assertIn('candidate/labby --json code run', run_steps)
        self.assertNotIn('gh release', run_steps)
        self.assertNotIn('npm publish', run_steps)

    def test_native_release_and_installers_select_the_same_arm64_archive(self):
        release = yaml.load((ROOT / '.github/workflows/release.yml').read_text(), Loader=yaml.BaseLoader)
        rows = release['jobs']['build']['strategy']['matrix']['include']
        row = next(r for r in rows if r['target'] == 'aarch64-unknown-linux-gnu')
        self.assertEqual('ubuntu-24.04-arm', json.loads(row['runner']))
        source = (ROOT / 'scripts/install.sh').read_text()
        function = re.search(r'target_triple\(\) \{.*?\n\}', source, re.S).group()
        for arch in ('aarch64', 'arm64'):
            shell = 'uname() { if [ "$1" = -s ]; then echo Linux; else echo '+arch+'; fi; }; fail() { exit 1; };\n'+function+'\ntarget_triple'
            result = subprocess.run(['sh', '-c', shell], capture_output=True, text=True, check=True)
            self.assertEqual(row['archive'], 'lab-'+result.stdout.strip()+'.tar.gz')
        result = subprocess.run(['node', '-e', 'console.log(require("./packages/labby-mcp/lib/platform").targetFor("linux", "arm64").asset)'], cwd=ROOT, capture_output=True, text=True, check=True)
        self.assertEqual(row['archive'], result.stdout.strip())

    def text(self, relative: str) -> str:
        return (ROOT / relative).read_text()

    def test_release_candidates_are_qualified_before_publication(self) -> None:
        workflow = self.text(".github/workflows/release.yml")
        self.assertIn("push:\n    tags: ['v*']", workflow)
        self.assertNotIn("types: [published]", workflow)
        qualify = workflow.index("name: Qualify complete release candidate")
        publish = workflow.index("name: Publish qualified draft release")
        self.assertLess(qualify, publish)
        self.assertIn("scripts/ci/promote-release.sh", workflow[publish:])
        self.assertIn('gh release edit "$tag" --draft=false', self.text("scripts/ci/promote-release.sh"))

    def test_promotion_has_tag_env_precedes_no_publisher_and_is_recovery_guarded(self) -> None:
        workflow = yaml.load(self.text(".github/workflows/release.yml"), Loader=yaml.BaseLoader)
        release_steps = workflow["jobs"]["release"]["steps"]
        by_name = {step.get("name"): (index, step) for index, step in enumerate(release_steps)}
        promote_index, promote = by_name["Publish qualified draft release"]
        self.assertEqual("${{ github.ref_name }}", promote.get("env", {}).get("RELEASE_TAG"))
        self.assertIn("scripts/ci/promote-release.sh", promote["run"])
        for name in ("Publish validated npm launcher",):
            self.assertLess(by_name[name][0], promote_index)
        rollback_index = by_name["Roll back partial publication"][0]
        self.assertGreater(rollback_index, promote_index)
        self.assertEqual("${{ failure() }}", release_steps[rollback_index]["if"])
        self.assertNotIn("IMAGE_PUBLICATION_STARTED", release_steps[rollback_index].get("env", {}))

    def test_release_workflow_generates_one_sbom_per_subject(self) -> None:
        workflow = self.text(".github/workflows/release.yml")
        self.assertIn("scripts/ci/generate-release-sboms.sh", workflow)
        self.assertIn("lab-*.spdx.json", workflow)
        self.assertNotIn("lab-container-image", workflow)
        self.assertNotIn("ghcr.io", workflow)
        self.assertNotIn("output-file: labby.spdx.json", workflow)

    def test_failed_promotion_redrafts_release_and_records_one_compound_result(self) -> None:
        workflow = self.text(".github/workflows/release.yml")
        rollback = workflow[workflow.index("      - name: Roll back partial publication"):]
        self.assertIn('gh release edit "$RELEASE_TAG" --draft=true', rollback)
        compound = self.text("scripts/ci/compound-release-rollback.py")
        self.assertIn("github_release", compound)
        self.assertIn("compound-release-rollback.py", rollback)

    def test_release_consumers_verify_provenance_before_activation(self) -> None:
        workflow = self.text(".github/workflows/release.yml")
        self.assertIn("scripts/ci/verify-release-provenance.sh", workflow)
        self.assertIn("--repo ${{ github.repository }}", workflow)
        self.assertIn("--workflow release.yml", workflow)
        self.assertIn("--ref ${{ github.ref }}", workflow)
        helper = self.text("scripts/ci/verify-and-activate-release.sh")
        self.assertLess(helper.index("verify-release-provenance.sh"), helper.index('exec "$@"'))
        unix_installer = self.text("scripts/install.sh")
        self.assertLess(unix_installer.index('verify_release_provenance "$tmp/$asset"'), unix_installer.index('tar -xzf "$tmp/$asset"'))
        windows_installer = self.text("scripts/install.ps1")
        self.assertLess(windows_installer.index("Test-LabbyGitHubCliCommand -Executable $Verifier -Arguments $arguments"), windows_installer.index("Expand-Archive"))

    def windows_installer_function(self, name: str) -> str:
        """Source of one install.ps1 function. No CI lane can run PowerShell."""
        source = self.text("scripts/install.ps1")
        start = source.index(f"function {name} {{\n")
        return source[start:source.index("\n}\n", start)]

    def test_windows_installer_runs_the_new_binary_before_activation(self) -> None:
        install = self.windows_installer_function("Install-LabbyVerifiedBinary")
        check = install.index("Get-LabbyBinaryVersion -Path $staged")
        self.assertLess(install.index("Copy-Item $artifact $staged"), check)
        # Recovery discards a journal without a state, so a refusal changes nothing.
        self.assertLess(install.index("does not run on this system"), install.index("-State prepared"))
        self.assertLess(install.index("contains a binary that reports"), install.index("-State prepared"))
        self.assertLess(install.index("-State prepared"), install.index("-Source $staged -Destination $target"))
        self.assertIn("-ExpectedRelease $resolved", self.windows_installer_function("Install-LabbyFromRelease"))

    def test_windows_installer_keeps_the_rollback_version_on_reinstall(self) -> None:
        install = self.windows_installer_function("Install-LabbyVerifiedBinary")
        self.assertRegex(
            install,
            r"if \(\(Get-LabbyReceiptDigest -Path \$receipt\) -ne \$digest\) \{\n"
            r"\s+Copy-Item \$receipt \(Join-Path \$transaction 'new-previous\.json'\)\n\s+\}",
        )
        self.assertEqual(1, install.count("$transaction 'new-previous.json') -Destination $previous"))
        self.assertEqual(1, install.count("Copy-Item $receipt (Join-Path $transaction 'new-previous.json')"))
        restore = self.windows_installer_function("Restore-LabbyPreviousInstall")
        self.assertLess(restore.index("is already installed"), restore.index("Install-LabbyVerifiedBinary"))

    def test_release_has_executable_n_minus_one_upgrade_qualification(self) -> None:
        workflow = self.text(".github/workflows/release.yml")
        self.assertIn("name: N-1 stateful upgrade and rollback qualification", workflow)
        self.assertIn("scripts/ci/qualify-n-minus-one.sh", workflow)
        release = yaml.load(workflow, Loader=yaml.BaseLoader)
        matrix = release["jobs"]["upgrade-qualification"]["strategy"]["matrix"]["include"]
        self.assertEqual(["unix", "unix", "macos", "host-service"], [row["deployment"] for row in matrix])
        arm = next(row for row in matrix if row["archive"] == "lab-aarch64-unknown-linux-gnu.tar.gz")
        self.assertEqual("unix", arm["deployment"])
        self.assertEqual("ubuntu-24.04-arm", arm["runner"])
        self.assertEqual("lab-aarch64-unknown-linux-gnu", arm["artifact"])
        steps = release["jobs"]["upgrade-qualification"]["steps"]
        bootstrap = next(step for step in steps if step.get("name") == "Build first-release ARM64 N-1 source baseline")
        self.assertIn("mode == 'bootstrap'", bootstrap["if"])
        self.assertIn('git worktree add --detach "$source_dir" "$source_sha"', bootstrap["run"])
        self.assertIn("cargo build --package labby --bin labby --features product --locked --release", bootstrap["run"])
        qualify = next(step for step in steps if step.get("name") == "N-1 stateful upgrade and rollback qualification")
        self.assertEqual("${{ steps.previous.outputs.mode }}", qualify["env"]["LABBY_N_MINUS_ONE_BASELINE_MODE"])
        self.assertNotIn("continue-on-error", release["jobs"]["upgrade-qualification"])
        self.assertFalse(any("advisory" in row for row in matrix))
        self.assertIn('chmod -R go-w "$LABBY_HOME"', self.text("scripts/ci/n-minus-one/host-service"))
        self.assertNotIn("deployment: compose", workflow)

    def test_release_blockers_run_before_tag_creation(self) -> None:
        ci = yaml.load(self.text(".github/workflows/ci.yml"), Loader=yaml.BaseLoader)
        jobs = ci["jobs"]
        self.assertNotIn("continue-on-error", jobs["feature-slices"])
        self.assertIn("feature-slices", jobs["ci-gate"]["needs"])
        self.assertNotIn("continue-on-error", jobs["test"])
        self.assertIn("test", jobs["ci-gate"]["needs"])
        release_contract = jobs["release-contract"]
        self.assertIn("needs.changes.outputs.workflow", release_contract["if"])
        self.assertIn("scripts.ci.test_release_hardening", str(release_contract["steps"]))

    def test_first_use_harness_changes_run_their_release_contract_suites(self) -> None:
        from scripts.ci.changed_paths import classify
        ci = yaml.load(self.text(".github/workflows/ci.yml"), Loader=yaml.BaseLoader)
        commands = "\n".join(step.get("run", "") for step in ci["jobs"]["release-contract"]["steps"])
        for suite in ("test_first_use_qualification", "test_first_use_native_driver"):
            self.assertIn("scripts.ci." + suite, commands)
        for name in ("qualify-first-use.py", "first-use-native-driver.py", "test_first_use_qualification.py", "test_first_use_native_driver.py"):
            with self.subTest(path=name):
                gates = classify("pull_request", ["scripts/ci/" + name])
                self.assertTrue(gates["workflow"])
                self.assertTrue(gates["release"])
                self.assertFalse(gates["rust_compile"])

    def test_release_preflight_checks_baselines_and_credentials_before_builds(self) -> None:
        release = yaml.load(self.text(".github/workflows/release.yml"), Loader=yaml.BaseLoader)
        preflight = str(release["jobs"]["preflight"]["steps"])
        self.assertIn("MCP_PRIVATE_KEY_PRESENT", preflight)
        self.assertIn("scripts/ci/check-oidc-publisher.sh", preflight)
        self.assertIn("resolve-n-minus-one-baseline.py", preflight)
        self.assertIn("resolve_arm64_n_minus_one.py", preflight)
        self.assertIn("preflight", release["jobs"]["frontend-assets"]["needs"])

    def test_n_minus_one_baseline_is_resolved_from_published_releases(self) -> None:
        release = yaml.load(self.text(".github/workflows/release.yml"), Loader=yaml.BaseLoader)
        steps = release["jobs"]["upgrade-qualification"]["steps"]
        previous = next(step for step in steps if step.get("id") == "previous")
        run = previous["run"]
        self.assertEqual("${{ matrix.archive }}", previous["env"]["REQUIRED_ARCHIVE"])
        self.assertIn('gh api --paginate --slurp "repos/$GITHUB_REPOSITORY/releases', run)
        self.assertIn("git tag --merged HEAD", run)
        self.assertIn("scripts/ci/resolve-n-minus-one-baseline.py", run)
        self.assertIn('--asset "$REQUIRED_ARCHIVE" --asset "$REQUIRED_ARCHIVE.sha256"', run)
        # The newest tag is not a baseline: a failed release is an asset-less draft.
        self.assertNotIn("head -1", run)
        qualify = next(step for step in steps if step.get("name") == "N-1 stateful upgrade and rollback qualification")
        self.assertIn("${{ steps.previous.outputs.tag }}", qualify["run"])

    def test_arm64_baseline_bootstraps_once_then_requires_published_arm_archive(self) -> None:
        x86 = LINUX_ASSETS
        arm = ("lab-aarch64-unknown-linux-gnu.tar.gz", "lab-aarch64-unknown-linux-gnu.tar.gz.sha256")
        merged = ["v2.3.2", "v2.2.1", "v2.3.3"]
        first = resolve_arm_baseline([[release_row("v2.3.2", assets=x86),
                                       release_row("v2.2.1", assets=x86)]], merged)
        self.assertEqual(0, first.returncode, first.stderr)
        self.assertEqual("bootstrap v2.3.2", first.stdout.strip())
        later = resolve_arm_baseline([[release_row("v2.3.2", assets=x86 + arm),
                                       release_row("v2.2.1", assets=x86)]], merged)
        self.assertEqual(0, later.returncode, later.stderr)
        self.assertEqual("published v2.3.2", later.stdout.strip())
        incomplete = resolve_arm_baseline([[release_row("v2.3.2", assets=x86 + arm[:1])]], merged)
        self.assertNotEqual(0, incomplete.returncode)
        self.assertIn("lacks its checksum sidecar", incomplete.stderr)
        absent = resolve_arm_baseline([[release_row("v2.3.2", assets=())]], merged)
        self.assertNotEqual(0, absent.returncode)

    def test_arm64_source_bootstrap_retains_candidate_and_rollback_guards(self) -> None:
        adapter = self.text("scripts/ci/n-minus-one/unix")
        self.assertIn("LABBY_INSTALL_LOCAL_BINARY=\"$LABBY_N_MINUS_ONE_BASELINE_BINARY\"", adapter)
        self.assertIn("verify_installed_bootstrap_baseline; verify_persisted_state", adapter)
        self.assertIn('verify_provenance\n        stop_service', adapter)
        workflow = self.text(".github/workflows/release.yml")
        self.assertIn("LABBY_N_MINUS_ONE_BASELINE_SOURCE_SHA=$source_sha", workflow)
        self.assertIn("LABBY_N_MINUS_ONE_CANDIDATE_ARCHIVE_SHA256", workflow)

    def test_unix_bootstrap_installs_only_the_bound_local_baseline(self) -> None:
        tag = "v2.3.2"
        with tempfile.TemporaryDirectory() as tmp:
            fixture = Path(tmp) / "source"
            fixture.mkdir()
            for relative in ("scripts/ci/n-minus-one/unix", "scripts/install.sh"):
                target = fixture / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(self.text(relative))
                target.chmod(0o755)
            def git(*args):
                return subprocess.check_output(["git", *args], cwd=fixture, text=True, stderr=subprocess.DEVNULL).strip()
            git("init", "-b", "main")
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "--allow-empty", "-m", "bound baseline")
            git("tag", tag)
            source_sha = git("rev-parse", f"{tag}^{{commit}}")
            binary = Path(tmp) / "baseline-labby"
            binary.write_text("#!/bin/sh\necho 'labby 2.3.2'\n")
            binary.chmod(0o755)
            digest = hashlib.sha256(binary.read_bytes()).hexdigest()
            env = os.environ | {
                "RUNNER_TEMP": tmp,
                "LABBY_PREVIOUS_VERSION": tag,
                "LABBY_N_MINUS_ONE_BASELINE_MODE": "bootstrap",
                "LABBY_N_MINUS_ONE_BASELINE_BINARY": str(binary),
                "LABBY_N_MINUS_ONE_BASELINE_SHA256": digest,
                "LABBY_N_MINUS_ONE_BASELINE_SOURCE_SHA": source_sha,
            }
            adapter = fixture / "scripts/ci/n-minus-one/unix"
            installed = subprocess.run([str(adapter), "install-previous"], env=env, text=True,
                                       capture_output=True, check=False)
            self.assertEqual(0, installed.returncode, installed.stderr)
            self.assertEqual(binary.read_bytes(), (Path(tmp) / "labby-n-minus-one/unix/bin/labby").read_bytes())
            wrong = subprocess.run([str(adapter), "install-previous"],
                                   env=env | {"LABBY_N_MINUS_ONE_BASELINE_SHA256": "0" * 64},
                                   text=True, capture_output=True, check=False)
            self.assertNotEqual(0, wrong.returncode)

    def test_n_minus_one_baseline_skips_drafts_and_releases_without_assets(self) -> None:
        # Shape of dinglebear-ai/labby on 2026-09-11, as `gh api --paginate --slurp` pages.
        releases = [
            [
                release_row("v1.16.0", draft=True, assets=()),
                release_row("v1.15.1", draft=True, assets=()),
                release_row("v1.14.1", draft=True, assets=()),
                release_row("v1.14.1", draft=True, assets=()),
                release_row("v1.13.3"),
                release_row("rolling-latest"),
            ],
            [release_row("v1.13.2", draft=True), release_row("v1.13.1", assets=())],
        ]
        merged = ["v1.16.1", "v1.16.0", "v1.15.1", "v1.15.0", "v1.14.1", "v1.14.0", "v1.13.3", "v1.13.2", "v1.13.1"]
        result = resolve_baseline(releases, merged)
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual("v1.13.3", result.stdout.strip())
        self.assertIn("skip v1.16.0: draft", result.stderr)
        self.assertIn("skip v1.15.0: no published release", result.stderr)

    def test_n_minus_one_baseline_requires_an_older_merged_complete_stable_release(self) -> None:
        releases = [
            release_row("v1.17.0"),
            release_row("v1.15.9"),
            release_row("v1.15.0", prerelease=True),
            release_row("v1.14.2", assets=LINUX_ASSETS[:1]),
            release_row("v1.14.1", state="open"),
            release_row("v1.10.0"),
            release_row("v1.9.0"),
        ]
        merged = ["v1.17.0", "v1.16.1", "v1.15.0", "v1.14.2", "v1.14.1", "v1.10.0", "v1.9.0"]
        result = resolve_baseline(releases, merged)
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual("v1.10.0", result.stdout.strip())
        self.assertNotIn("v1.17.0", result.stderr)
        self.assertNotIn("v1.15.9", result.stderr)
        self.assertIn("skip v1.15.0: prerelease", result.stderr)
        self.assertIn(f"skip v1.14.2: missing {LINUX_ASSETS[1]}", result.stderr)
        self.assertIn("skip v1.14.1: missing", result.stderr)

    def test_n_minus_one_baseline_fails_closed_without_a_qualifying_release(self) -> None:
        darwin = ("lab-aarch64-apple-darwin.tar.gz", "lab-aarch64-apple-darwin.tar.gz.sha256")
        result = resolve_baseline([release_row("v1.13.3")], ["v1.16.1", "v1.13.3"], assets=darwin)
        self.assertNotEqual(0, result.returncode)
        self.assertEqual("", result.stdout)
        self.assertIn("::error::No published release older than v1.16.1 carries lab-aarch64-apple-darwin.tar.gz", result.stderr)
        self.assertNotEqual(0, resolve_baseline([], ["v1.16.1"]).returncode)
        self.assertNotEqual(0, resolve_baseline([release_row("v1.13.3")], ["v1.13.3"], candidate="latest").returncode)

    def test_n_minus_one_legs_can_verify_provenance_on_every_runner(self) -> None:
        release = yaml.load(self.text(".github/workflows/release.yml"), Loader=yaml.BaseLoader)
        steps = {step.get("name"): step for step in release["jobs"]["upgrade-qualification"]["steps"]}
        # The installers verify the N-1 archive and the adapters verify the
        # candidate with `gh attestation verify`, which needs a token.
        qualify = steps["N-1 stateful upgrade and rollback qualification"]
        self.assertEqual("${{ github.token }}", qualify["env"]["GH_TOKEN"])
        # GNU sha256sum escapes digests of backslash paths (every Windows path).
        verify = steps["Verify exact archive provenance before extraction"]["run"]
        bind = steps["Bind qualification to candidate binary and digest"]["run"]
        self.assertIn('sha256sum <"$archive"', verify)
        self.assertIn('sha256sum <"$candidate"', bind)
        self.assertNotIn('sha256sum "$archive"', verify)
        self.assertNotIn('sha256sum "$candidate"', bind)
        host_service = self.text("scripts/ci/n-minus-one/host-service")
        host_install = host_service[host_service.index("install-previous)"):host_service.index("seed-state)")]
        self.assertIn("sudo --preserve-env=GH_TOKEN env", host_install)
        # The unit runs as User=labby, and no release creates that user.
        self.assertIn("sudo useradd --system", host_install)
        # v1.13.3's `setup host-service status` rejects -y.
        self.assertIn("local prefix=(host service)", host_service)
        self.assertIn("prefix=(setup host-service)", host_service)
        self.assertIn('sudo /usr/local/bin/labby "${prefix[@]}" status --json', host_service)
        self.assertIn('"$candidate" host service install --install-self -y', host_service)
        # v1.13.3's unit refuses to start unless every ReadWritePaths entry exists.
        self.assertIn("/home/labby/{.labby,.local,.cache,.config,.npm,.codex,.claude,.gemini,downloads}", host_install)
        diagnostics = steps["Show N-1 diagnostics on failure"]
        self.assertEqual("failure()", diagnostics["if"])
        self.assertIn("scripts/ci/n-minus-one-diagnostics.sh", diagnostics["run"])

    def test_n_minus_one_state_lives_where_older_releases_read_it(self) -> None:
        # v1.13.3 reads .env and auth.db from $HOME/.labby regardless of LABBY_HOME.
        unix = self.text("scripts/ci/n-minus-one/unix")
        self.assertIn('labby_home="$user_home/.labby"', unix)
        self.assertEqual(2, unix.count('LABBY_HOME="$labby_home"'))
        self.assertEqual(2, unix.count('HOME="$user_home" LABBY_HOME="$labby_home"'))
        self.assertIn('scripts/ci/verified-process.py" identity', unix)
        self.assertIn('scripts/ci/verified-process.py" stop', unix)
        windows = self.text("scripts/ci/n-minus-one/windows")
        self.assertIn('labby_home="$user_home/.labby"', windows)
        self.assertEqual(1, windows.count("\\$env:HOME='$pwsh_user_home'; \\$env:LABBY_HOME='$pwsh_labby_home'"))
        # With the daemon running, `gateway list` answers through v1.16's access gate.
        for name in ("unix", "windows", "macos"):
            self.assertNotIn("--json gateway list", self.text(f"scripts/ci/n-minus-one/{name}"), name)
        self.assertIn("icacls '$pwsh_user_home' /inheritance:r", windows)
        # From v1.16 a bearer-mode install without an access store answers
        # gateway admin actions with setup-required; `help` stays public.
        for name in ("unix", "windows", "macos", "host-service"):
            adapter = self.text(f"scripts/ci/n-minus-one/{name}")
            self.assertIn('{"action":"help","params":{}}', adapter, name)
            self.assertNotIn('"action":"gateway.list"', adapter, name)
        # Keep the service's output so the failure diagnostics can print it.
        self.assertIn("-RedirectStandardOutput '$pwsh_work_root", windows)
        self.assertIn("-RedirectStandardError '$pwsh_work_root", windows)
        self.assertIn('"$root"/*/service*.log', self.text("scripts/ci/n-minus-one-diagnostics.sh"))

    def test_n_minus_one_installs_remain_noninteractive_and_bootstrap_owner(self) -> None:
        for name in ("unix", "macos", "host-service"):
            adapter = self.text(f"scripts/ci/n-minus-one/{name}")
            previous = adapter[adapter.index("install-previous)"):adapter.index("seed-state)")]
            self.assertIn("LABBY_INSTALL_NO_SETUP=1", previous, name)
        for name in ("unix", "macos"):
            adapter = self.text(f"scripts/ci/n-minus-one/{name}")
            upgrade = adapter[adapter.index("upgrade)"):adapter.index("verify-candidate)")]
            self.assertIn("LABBY_INSTALL_NO_SETUP=1", upgrade, name)
            self.assertIn("setup --bootstrap-static-owner", upgrade, name)
            self.assertIn("LABBY_AUTH_MODE=bearer", adapter, name)

    @unittest.skipUnless(sys.platform.startswith("linux"), "pidfd is Linux-specific")
    def test_unix_restart_waits_for_prior_daemon_exit_before_replacement(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            runner_temp = Path(tmp)
            work = runner_temp / "labby-n-minus-one" / "unix"
            install = work / "bin"
            commands = runner_temp / "commands"
            install.mkdir(parents=True)
            commands.mkdir()
            proc_root = runner_temp / "proc"
            proc_root.mkdir()
            identity_ready = runner_temp / "identity-ready"
            ready = runner_temp / "old-ready"
            stopped = runner_temp / "old-stopped"
            old = subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    "import os,signal,time,pathlib\n"
                    f"p=pathlib.Path({str(stopped)!r})\n"
                    f"ready=pathlib.Path({str(ready)!r})\n"
                    f"identity=pathlib.Path({str(identity_ready)!r})\n"
                    f"proc=pathlib.Path({str(proc_root)!r})/str(os.getpid())\n"
                    "while not identity.exists(): time.sleep(.01)\n"
                    "signal.signal(signal.SIGTERM, lambda *_: (time.sleep(.4), p.touch(), __import__('shutil').rmtree(proc), os._exit(0)))\n"
                    "ready.touch()\n"
                    "time.sleep(30)\n",
                ]
            )
            reaper = threading.Thread(target=old.wait, daemon=True)
            reaper.start()
            old_proc = proc_root / str(old.pid)
            old_proc.mkdir()
            (old_proc / "stat").write_text(f"{old.pid} (labby) S {'0 ' * 18}12345\n")
            (old_proc / "exe").symlink_to(install / "labby")
            identity_ready.touch()
            deadline = time.monotonic() + LOADED_HOST_SECONDS
            while not ready.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            self.assertTrue(ready.exists(), "old daemon did not install its TERM handler")
            (work / "labby.pid").write_text(f"{old.pid}\t12345\t{install / 'labby'}\n")
            (install / "labby").write_text(
                "#!/bin/sh\n"
                f"proc={str(proc_root)!r}/$$\n"
                "mkdir -p \"$proc\"\n"
                "start=$(sed 's/.*) //' /proc/$$/stat | awk '{print $20}')\n"
                f"printf '%s (labby) S {'0 ' * 18}%s\\n' \"$$\" \"$start\" >\"$proc/stat\"\n"
                "ln -s \"$0\" \"$proc/exe\"\n"
                "trap 'rm -rf \"$proc\"; exit 0' TERM\n"
                f"test -f {str(stopped)!r} || exit 42\n"
                "sleep 30\n"
            )
            (install / "labby").chmod(0o755)
            # Readiness precedes publication of the verified identity file.
            # The following identity check remains the authority that the
            # ready listener is the expected candidate executable.
            (commands / "curl").write_text("#!/bin/sh\nexit 0\n")
            (commands / "curl").chmod(0o755)
            env = os.environ | {
                "RUNNER_TEMP": str(runner_temp),
                "LABBY_N_MINUS_ONE_PROC_ROOT": str(proc_root),
                "LABBY_N_MINUS_ONE_LAUNCH_PROC_ROOT": "/proc",
                "PATH": f"{commands}:{os.environ['PATH']}",
            }
            try:
                subprocess.run(
                    [str(ROOT / "scripts/ci/n-minus-one/unix"), "restart"],
                    check=True,
                    env=env,
                    timeout=LOADED_HOST_SECONDS,
                )
                self.assertTrue(stopped.exists())
            finally:
                pid_path = work / "labby.pid"
                if pid_path.exists():
                    os.kill(int(pid_path.read_text().split("\t", 1)[0]), 15)
                if old.poll() is None:
                    old.kill()
                reaper.join(timeout=2)

    @unittest.skipUnless(sys.platform.startswith("linux"), "pidfd is Linux-specific")
    def test_unix_restart_refuses_reused_or_uninspectable_pid(self) -> None:
        for case in ("identity-mismatch", "unknown-proc"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                runner_temp = Path(tmp)
                work = runner_temp / "labby-n-minus-one" / "unix"
                proc_root = runner_temp / "proc"
                work.mkdir(parents=True)
                victim = subprocess.Popen(["sleep", "30"])
                proc = proc_root / str(victim.pid)
                proc.mkdir(parents=True)
                if case == "identity-mismatch":
                    (proc / "stat").write_text(
                        f"{victim.pid} (other) S {'0 ' * 18}99999\n"
                    )
                    (proc / "exe").symlink_to("/usr/bin/other")
                else:
                    # A missing proc entry is confirmed process teardown. A
                    # malformed entry models a live PID whose identity cannot
                    # be verified and must therefore fail closed.
                    (proc / "stat").write_text("malformed\n")
                (work / "labby.pid").write_text(
                    f"{victim.pid}\t12345\t{work / 'bin/labby'}\n"
                )
                env = os.environ | {
                    "RUNNER_TEMP": str(runner_temp),
                    "LABBY_N_MINUS_ONE_PROC_ROOT": str(proc_root),
                }
                try:
                    result = subprocess.run(
                        [str(ROOT / "scripts/ci/n-minus-one/unix"), "restart"],
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=5,
                    )
                    self.assertNotEqual(0, result.returncode)
                    self.assertIsNone(victim.poll(), "unverified PID was signaled")
                    expected = (
                        "process identity changed; refusing to signal it"
                        if case == "identity-mismatch"
                        else "malformed process stat"
                    )
                    self.assertIn(expected, result.stderr)
                finally:
                    victim.terminate()
                    victim.wait(timeout=2)

    def test_verified_process_classifies_zombie_and_partial_proc_teardown(self) -> None:
        helper = ROOT / "scripts/ci/verified-process.py"
        with tempfile.TemporaryDirectory() as tmp:
            proc_root = Path(tmp)
            proc = proc_root / "123"
            proc.mkdir()
            stat = proc / "stat"
            stat.write_text(f"123 (labby worker) Z {'0 ' * 18}12345\n")
            zombie = subprocess.run(
                [str(helper), "identity", "--pid", "123", "--proc-root", str(proc_root),
                 "--executable", "/tmp/labby"],
                capture_output=True,
            )
            self.assertEqual(1, zombie.returncode)

            stat.write_text(f"123 (labby worker) S {'0 ' * 18}12345\n")
            partial = subprocess.run(
                [str(helper), "identity", "--pid", "123", "--proc-root", str(proc_root),
                 "--executable", "/tmp/labby"],
                capture_output=True,
                text=True,
            )
            self.assertEqual(2, partial.returncode)
            self.assertIn("cannot read process executable", partial.stderr)

    @unittest.skipUnless(sys.platform.startswith("linux"), "pidfd is Linux-specific")
    def test_verified_stop_waits_while_an_exiting_process_has_no_executable_link(self) -> None:
        helper = ROOT / "scripts/ci/verified-process.py"
        for exits, timeout, expected in ((True, 60, 0), (False, 1, 2)):
            with self.subTest(exits=exits), tempfile.TemporaryDirectory() as tmp:
                proc_root = Path(tmp)
                # On TERM the link goes first; the rest of the entry follows if the process exits.
                victim = subprocess.Popen(
                    [
                        sys.executable, "-c",
                        "import os,pathlib,shutil,signal,time\n"
                        f"proc=pathlib.Path({str(proc_root)!r})/str(os.getpid())\n"
                        "def stop(*_):\n"
                        "    (proc/'exe').unlink()\n"
                        "    time.sleep(.5)\n"
                        f"    if {exits}:\n"
                        "        shutil.rmtree(proc)\n"
                        "        os._exit(0)\n"
                        "signal.signal(signal.SIGTERM, stop)\n"
                        "proc.mkdir()\n"
                        "(proc/'exe').symlink_to('/tmp/labby')\n"
                        "(proc/'stat').write_text(f\"{os.getpid()} (labby) S {'0 ' * 18}12345\\n\")\n"
                        "print('ready', flush=True)\n"
                        "while True: time.sleep(30)\n",
                    ],
                    stdout=subprocess.PIPE, text=True,
                )
                try:
                    self.assertEqual("ready\n", victim.stdout.readline())
                    stopped = subprocess.run(
                        [str(helper), "stop", "--pid", str(victim.pid), "--proc-root", str(proc_root),
                         "--start", "12345", "--executable", "/tmp/labby", "--timeout", str(timeout)],
                        capture_output=True, text=True, timeout=LOADED_HOST_SECONDS,
                    )
                    self.assertEqual(expected, stopped.returncode, stopped.stderr)
                    if not exits:
                        self.assertIn("did not stop", stopped.stderr)
                finally:
                    victim.kill()
                    victim.wait(timeout=LOADED_HOST_SECONDS)
                    victim.stdout.close()

    def test_initial_identity_failure_exits_before_daemon_launch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            runner_temp = Path(tmp)
            work = runner_temp / "labby-n-minus-one" / "unix"
            install = work / "bin"
            install.mkdir(parents=True)
            launched = runner_temp / "daemon-launched"
            (install / "labby").write_text(
                f"#!/bin/sh\ntouch {str(launched)!r}\nsleep 30\n"
            )
            (install / "labby").chmod(0o755)
            result = subprocess.run(
                [str(ROOT / "scripts/ci/n-minus-one/unix"), "authenticated-action"],
                env=os.environ | {
                    "RUNNER_TEMP": str(runner_temp),
                    "LABBY_N_MINUS_ONE_PROC_ROOT": str(runner_temp / "unreadable-proc"),
                },
                capture_output=True,
                text=True,
                timeout=5,
            )
            self.assertNotEqual(0, result.returncode)
            self.assertFalse(launched.exists())
            self.assertFalse((work / "labby.pid").exists())

    @unittest.skipUnless(sys.platform.startswith("linux"), "pidfd is Linux-specific")
    def test_startup_cleanup_refuses_reused_child_pid_and_accepts_disappearance(self) -> None:
        helper = ROOT / "scripts/ci/verified-process.py"
        with tempfile.TemporaryDirectory() as tmp:
            proc_root = Path(tmp)
            victim = subprocess.Popen(["sleep", "30"])
            proc = proc_root / str(victim.pid)
            proc.mkdir()
            (proc / "stat").write_text(
                f"{victim.pid} (replacement) S {'0 ' * 18}99999\n"
            )
            (proc / "exe").symlink_to("/usr/bin/sleep")
            try:
                reused = subprocess.run(
                    [str(helper), "stop", "--pid", str(victim.pid),
                     "--proc-root", str(proc_root), "--start", "12345"],
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(2, reused.returncode)
                self.assertIn("identity changed; refusing to signal", reused.stderr)
                self.assertIsNone(victim.poll())
            finally:
                victim.terminate()
                victim.wait(timeout=2)

            disappeared = subprocess.run(
                [str(helper), "stop", "--pid", "999999",
                 "--proc-root", str(proc_root), "--start", "12345"],
                capture_output=True,
            )
            self.assertEqual(0, disappeared.returncode)

    @unittest.skipUnless(sys.platform.startswith("linux"), "proc identity is Linux-specific")
    def test_unix_start_identity_failure_cleans_unpublished_child(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            runner_temp = Path(tmp)
            work = runner_temp / "labby-n-minus-one" / "unix"
            install = work / "bin"
            commands = runner_temp / "commands"
            install.mkdir(parents=True)
            commands.mkdir()
            launched = runner_temp / "launched-pid"
            (install / "labby").write_text(
                f"#!/bin/sh\necho $$ > {str(launched)!r}\nsleep 30\n"
            )
            (install / "labby").chmod(0o755)
            (commands / "curl").write_text("#!/bin/sh\nexit 0\n")
            (commands / "curl").chmod(0o755)
            result = subprocess.run(
                [str(ROOT / "scripts/ci/n-minus-one/unix"), "authenticated-action"],
                env=os.environ | {
                    "RUNNER_TEMP": str(runner_temp),
                    "PATH": f"{commands}:{os.environ['PATH']}",
                },
                capture_output=True,
                text=True,
                timeout=LOADED_HOST_SECONDS,
            )
            self.assertNotEqual(0, result.returncode)
            pid = int(launched.read_text())
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)
            self.assertFalse((work / "labby.pid").exists())

    def test_release_sboms_satisfy_the_manifest_contract(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            for archive in ("lab-x86_64-unknown-linux-gnu.tar.gz", "lab-aarch64-unknown-linux-gnu.tar.gz", "lab-aarch64-apple-darwin.tar.gz"):
                payload = work / "labby"
                payload.write_text("binary")
                with tarfile.open(work / archive, "w:gz") as tar:
                    tar.add(payload, arcname="labby")
                payload.unlink()
            for name in ("labby-install.sh",):
                (work / name).write_text("installer")
            for name in list(work.iterdir()):
                (work / f"{name.name}.sha256").write_text(f"{'0' * 64}  {name.name}\n")
            syft = work / "fake-syft"
            syft.write_text('#!/usr/bin/env bash\nfor arg; do [[ "$arg" == spdx-json=* ]] && printf \'{"creationInfo":{}}\' > "${arg#spdx-json=}"; done\n')
            syft.chmod(0o755)
            env = os.environ | {"SYFT_BIN": str(syft), "RELEASE_TAG": "v1.2.3", "GITHUB_REPOSITORY": "acme/labby"}
            subprocess.run(["bash", str(ROOT / "scripts/ci/generate-release-sboms.sh")], cwd=work, env=env, check=True)
            for sbom in ("lab-x86_64-unknown-linux-gnu.spdx.json", "lab-aarch64-unknown-linux-gnu.spdx.json", "lab-aarch64-apple-darwin.spdx.json",
                         "labby-install.sh.spdx.json"):
                self.assertTrue((work / sbom).is_file(), sbom)
            self.assertEqual([], sorted(path.name for path in work.glob("*.spdx.json.spdx.json")))
            # Same subject globs as the release workflow's manifest step.
            patterns = ("lab-*.tar.gz", "lab-*.sha256", "lab-*.spdx.json", "labby-install.sh.spdx.json",
                        "labby-install.sh", "labby-install.sh.sha256")
            subjects = [str(path) for pattern in patterns for path in sorted(work.glob(pattern))]
            result = subprocess.run(
                [sys.executable, str(ROOT / "scripts/ci/create-release-manifest.py"), "--tag", "v1.2.3",
                 "--repository", "acme/labby", "--mcp-manifest-sha256", "b" * 64,
                 "--output", str(work / "release-manifest.json"), *subjects],
                cwd=work, text=True, capture_output=True, check=False,
            )
            self.assertEqual(0, result.returncode, result.stderr)

    def test_release_job_rerun_reuses_uploaded_assets_and_still_rejects_drift(self) -> None:
        # Syft stamps a new time and namespace on every scan and names the
        # document after the scanned path unless --source-name is given. Every
        # job attempt adds one attestation for the same digest.
        syft_source = '''#!/usr/bin/env python3
import datetime, json, os, sys, uuid
args = sys.argv[1:]
path = args[0].removeprefix("dir:")
name = args[args.index("--source-name") + 1] if "--source-name" in args else path
output = next(arg for arg in args if arg.startswith("spdx-json=")).removeprefix("spdx-json=")
json.dump({"spdxVersion": "SPDX-2.3", "name": name,
           "documentNamespace": f"https://anchore.com/syft/dir/{name}-{uuid.uuid4()}",
           "creationInfo": {"created": datetime.datetime.now().isoformat(), "creators": ["Tool: syft"]},
           "packages": [{"name": item, "versionInfo": os.environ["CATALOG"]} for item in sorted(os.listdir(path))]},
          open(output, "w"))
'''
        gh_source = '''#!/usr/bin/env python3
import hashlib, os, pathlib, shutil, sys, uuid
args = sys.argv[1:]
work = pathlib.Path(os.environ["FIXTURE"])
digest = lambda path: hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()
option = lambda name: args[args.index(name) + 1]
if args == ["--version"]:
    print("gh version 2.102.0")
elif args == ["attestation", "verify", "--help"]:
    pass
elif args[:2] == ["release", "download"]:
    asset = work / "remote" / option("--pattern")
    if not asset.is_file():
        sys.exit(1)
    shutil.copy(asset, option("--dir"))
elif args[:2] == ["release", "upload"]:
    target = work / "remote" / pathlib.Path(args[3]).name
    if target.exists():
        sys.exit("asset already exists")
    shutil.copy(args[3], target)
elif args[:2] == ["attestation", "download"]:
    shutil.copy(work / "attested" / digest(args[2]), f"sha256-{digest(args[2])}.jsonl")
elif args[:2] == ["attestation", "verify"]:
    if digest(args[2]) not in pathlib.Path(option("--bundle")).read_text():
        sys.exit("bundle does not attest this artifact")
else:
    sys.exit(f"unexpected call: {args}")
'''
        archive = "lab-x86_64-unknown-linux-gnu.tar.gz"
        with tempfile.TemporaryDirectory() as tmp:
            fixture = Path(tmp)
            remote = fixture / "remote"; remote.mkdir()
            attested = fixture / "attested"; attested.mkdir()
            tools = fixture / "bin"; tools.mkdir()
            for name, source in (("syft", syft_source), ("gh", gh_source)):
                (tools / name).write_text(source); (tools / name).chmod(0o755)
            built = fixture / "built"; built.mkdir()

            def package(mtime: int) -> None:
                (built / "labby").write_text("binary")
                os.utime(built / "labby", (mtime, mtime))
                with tarfile.open(built / archive, "w:gz") as tar:
                    tar.add(built / "labby", arcname="labby")
                value = hashlib.sha256((built / archive).read_bytes()).hexdigest()
                (built / f"{archive}.sha256").write_text(f"{value}  {archive}\n")

            def attempt(catalog: str = "1.0") -> subprocess.CompletedProcess:
                # The steps of the release job from the SBOMs to the bundles.
                with tempfile.TemporaryDirectory() as checkout:
                    work = Path(checkout)
                    for name in (archive, f"{archive}.sha256"):
                        (work / name).write_bytes((built / name).read_bytes())
                    (work / "labby-install.sh").write_text("installer")
                    (work / "labby-install.sh.sha256").write_text("digest")
                    env = os.environ | {
                        "PATH": f"{tools}:{os.environ['PATH']}", "GH_VERIFIER": str(tools / "gh"),
                        "FIXTURE": str(fixture), "CATALOG": catalog, "SYFT_BIN": str(tools / "syft"),
                        "RELEASE_TAG": "v1.2.3", "GITHUB_REPOSITORY": "acme/labby",
                    }
                    script = f'''set -euo pipefail
ci={ROOT}/scripts/ci
"$ci/generate-release-sboms.sh"
files=(lab-*.tar.gz lab-*.sha256 lab-*.spdx.json labby-install.sh labby-install.sh.sha256 labby-install.sh.spdx.json)
python3 "$ci/create-release-manifest.py" --tag v1.2.3 --repository acme/labby \\
  --mcp-manifest-sha256 {"b" * 64} "${{files[@]}}"
files+=(release-manifest.json)
"$ci/upload-immutable-release-assets.sh" -- "${{files[@]}}"
for file in "${{files[@]}}"; do
  digest=$(sha256sum "$file" | cut -d" " -f1)
  echo "$digest $RANDOM$RANDOM$RANDOM" >> "$FIXTURE/attested/$digest"
done
"$ci/export-release-attestation-bundles.sh" "${{files[@]}}"
"$ci/upload-immutable-release-assets.sh" -- *.sigstore.jsonl
'''
                    return subprocess.run(["bash", "-c", script], cwd=work, env=env, text=True, capture_output=True)

            def assets() -> dict[str, bytes]:
                return {path.name: path.read_bytes() for path in remote.iterdir()}

            package(1_000_000_000)
            first = attempt()
            self.assertEqual(0, first.returncode, first.stderr)
            uploaded = assets()
            self.assertEqual(14, len(uploaded))

            # The failed job runs again, after a complete and a partial upload.
            again = attempt()
            self.assertEqual(0, again.returncode, again.stderr)
            self.assertEqual(uploaded, assets())
            for name in ("release-manifest.json", "labby-install.sh.spdx.json"):
                (remote / name).unlink()
            partial = attempt()
            self.assertEqual(0, partial.returncode, partial.stderr)
            self.assertEqual(uploaded, assets())

            digest = hashlib.sha256(uploaded[archive]).hexdigest()
            sbom = json.loads(uploaded["lab-x86_64-unknown-linux-gnu.spdx.json"])
            self.assertIn(digest, sbom["documentNamespace"])
            self.assertRegex(sbom["creationInfo"]["created"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
            self.assertEqual([{"name": "labby", "versionInfo": "1.0"}], sbom["packages"])

            # A scan with another result is drift, not noise.
            drift = attempt(catalog="2.0")
            self.assertEqual(73, drift.returncode)
            self.assertIn(".spdx.json", drift.stderr)
            # An uploaded bundle that does not attest the artifact is not reused.
            bundle = remote / f"{archive}.sigstore.jsonl"
            bundle.write_text("other")
            foreign = attempt()
            self.assertEqual(73, foreign.returncode)
            self.assertIn(bundle.name, foreign.stderr)
            self.assertEqual("other", bundle.read_text())
            bundle.write_bytes(uploaded[bundle.name])

            # A rebuilt archive never replaces the uploaded one, and one that
            # does go up never keeps the SBOM of the archive it replaced.
            package(1_100_000_000)
            rebuilt = attempt()
            self.assertEqual(73, rebuilt.returncode)
            self.assertIn(archive, rebuilt.stderr)
            self.assertEqual(uploaded, assets())
            for name in (archive, f"{archive}.sha256"):
                (remote / name).unlink()
            stale = attempt()
            self.assertEqual(73, stale.returncode)
            self.assertIn("lab-x86_64-unknown-linux-gnu.spdx.json", stale.stderr)

            # The documented way out: empty the draft, then run again.
            for path in remote.iterdir():
                path.unlink()
            emptied = attempt()
            self.assertEqual(0, emptied.returncode, emptied.stderr)

    def test_only_stable_preflight_requires_the_registry_key(self) -> None:
        release = yaml.load(self.text(".github/workflows/release.yml"), Loader=yaml.BaseLoader)
        step = next(step for step in release["jobs"]["preflight"]["steps"]
                    if step.get("name") == "Validate publication credentials before building")
        # npm authenticates through OIDC, so no npm secret gates a release any
        # more. Only the stable channel still needs the MCP registry key.
        for tag, mcp, expected in (("v2.7.0-dev.1", "false", 0),
                                    ("v2.7.0-dev.1", "true", 0),
                                    ("v2.7.0", "false", 1),
                                    ("v2.7.0", "true", 0),
                                    ("HEAD", "true", 1)):
            with self.subTest(tag=tag, mcp=mcp):
                result = subprocess.run(["bash", "-c", step["run"]], cwd=ROOT,
                                        env=os.environ | {"RELEASE_TAG": tag,
                                             "MCP_PRIVATE_KEY_PRESENT": mcp},
                                        capture_output=True, text=True)
                self.assertEqual(expected, int(result.returncode != 0), result.stderr)

    def test_npm_publication_is_tokenless_and_oidc_capable(self) -> None:
        text = self.text(".github/workflows/release.yml")
        # A lingering token would silently re-enable token auth and mask a
        # broken trusted-publisher configuration.
        self.assertNotIn("NODE_AUTH_TOKEN", text)
        self.assertNotIn("NPM_TOKEN", text)
        self.assertNotIn("npm whoami >/dev/null", text)
        release = yaml.load(text, Loader=yaml.BaseLoader)
        for name, job in release["jobs"].items():
            runs = [step.get("run", "") for step in job.get("steps", [])]
            if not any("npm publish" in r or "promote-npm-pointer.py" in r for r in runs):
                continue
            self.assertEqual("write", job.get("permissions", {}).get("id-token"),
                             f"{name} authenticates to npm but cannot mint an OIDC token")
            self.assertTrue(any("npm install -g npm@" in r for r in runs),
                            f"{name} must pin an npm that speaks OIDC")
            self.assertTrue(any("check-oidc-publisher.sh" in r for r in runs),
                            f"{name} must assert OIDC readiness before publishing")

    def test_oidc_readiness_is_asserted_only_where_npm_is_pinned(self) -> None:
        # check-oidc-publisher.sh enforces a single npm floor everywhere, and
        # the runner's bundled npm is below it, so a job that asserts readiness
        # without pinning first fails its own check.
        release = yaml.load(self.text(".github/workflows/release.yml"), Loader=yaml.BaseLoader)
        for name, job in release["jobs"].items():
            runs = [step.get("run", "") for step in job.get("steps", [])]
            checks = [i for i, r in enumerate(runs) if "check-oidc-publisher.sh" in r]
            pins = [i for i, r in enumerate(runs) if "npm install -g npm@" in r]
            if not checks and not pins:
                continue
            self.assertTrue(checks and pins,
                            f"{name} must both pin npm and assert OIDC readiness, not one of the two")
            self.assertLess(min(pins), min(checks),
                            f"{name} asserts OIDC readiness before pinning an npm that satisfies it")

    def test_release_consumer_provenance_check_has_a_token(self) -> None:
        release = yaml.load(self.text(".github/workflows/release.yml"), Loader=yaml.BaseLoader)
        steps = {step.get("name"): step for step in release["jobs"]["release"]["steps"]}
        self.assertEqual("${{ github.token }}", steps["Verify release provenance as a consumer"]["env"]["GH_TOKEN"])

    def test_release_has_machine_readable_manifest_and_reconciler(self) -> None:
        workflow = self.text(".github/workflows/release.yml")
        reminder = self.text(".github/workflows/release-publish-reminder.yml")
        self.assertIn("scripts/ci/create-release-manifest.py", workflow)
        self.assertIn("release-manifest.json", workflow)
        self.assertIn("scripts/ci/reconcile-release.py", reminder)
        self.assertIn('python3 scripts/ci/release_channel.py "$tag" >/dev/null 2>&1 || continue', reminder)
        self.assertIn("manage-release-incident.sh", reminder)
        self.assertIn("Release publication is incomplete", self.text("scripts/ci/manage-release-incident.sh"))
        for surface in ("github", "npm", "mcp"):
            self.assertIn(f'"{surface}"', self.text("scripts/ci/reconcile-release.py"))
        self.assertNotIn('"ghcr"', self.text("scripts/ci/reconcile-release.py"))

    def test_candidate_publishers_are_called_before_stable_promotion(self) -> None:
        release = yaml.load(self.text(".github/workflows/release.yml"), Loader=yaml.BaseLoader)
        jobs = release["jobs"]
        self.assertEqual("./.github/workflows/mcp-registry.yml", jobs["mcp-candidate"]["uses"])
        self.assertIn("mcp-candidate", jobs["release"]["needs"])
        # The MCP Registry verifies the npm version it references, so npm's
        # candidate publication must finish before mcp-candidate starts.
        self.assertIn("npm-candidate", jobs["mcp-candidate"]["needs"])
        self.assertIn("npm-candidate", jobs["release"]["needs"])
        for gate in ("upgrade-qualification",):
            self.assertIn(gate, jobs["npm-candidate"]["needs"])
        publish = next(step for step in jobs["npm-candidate"]["steps"] if step.get("name") == "Publish candidate-tagged npm launcher")
        self.assertIn('--tag "candidate-$version"', publish["run"])
        self.assertEqual("${{ github.workspace }}", publish["env"]["LABBY_RELEASE_ASSET_DIR"])
        registry = self.text(".github/workflows/mcp-registry.yml")
        self.assertIn("workflow_call:", registry)
        self.assertNotIn("types: [published]", registry)

    def test_immutable_release_assets_are_never_clobbered(self) -> None:
        release = self.text(".github/workflows/release.yml")
        self.assertNotIn("--clobber", release)
        self.assertIn("upload-immutable-release-assets.sh", release)

    def test_mcp_observer_never_copies_expected_digest(self) -> None:
        observer = self.text("scripts/ci/observe-release.py")
        self.assertNotIn('observed["mcp"] = dist["mcp"]', observer)
        self.assertIn("manifest_sha256(server)", observer)
        self.assertIn("mcp_registry_canonical.py server.json", self.text(".github/workflows/mcp-registry.yml"))

    def test_lifecycle_inventory_routes_every_script_and_public_copy(self) -> None:
        inventory = json.loads(self.text("scripts/ci/lifecycle-scripts.json"))
        paths = inventory["shell"] + inventory["powershell"] + inventory["public_copies"]
        self.assertEqual(len(paths), len(set(paths)))
        for path in paths:
            self.assertTrue((ROOT / path).is_file(), path)
        checker = self.text("scripts/ci/check-lifecycle-scripts.sh")
        self.assertIn("lifecycle-scripts.json", checker)
        classifier = self.text("scripts/ci/changed_paths.py")
        for path in ("scripts/ci/lifecycle-scripts.json", "scripts/ci/check-lifecycle-scripts.sh", "scripts/ci/test_release_hardening.py"):
            self.assertIn(path, classifier)
        for path in paths:
            with tempfile.TemporaryDirectory() as tmp:
                changed = Path(tmp) / "changed"; output = Path(tmp) / "output"
                changed.write_text(path + "\n")
                subprocess.run(["python3", str(ROOT / "scripts/ci/changed_paths.py"), "--event", "pull_request", "--changed-files", str(changed), "--output", str(output)], check=True, stdout=subprocess.DEVNULL)
                routed = dict(line.split("=", 1) for line in output.read_text().splitlines())
                self.assertEqual("true", routed["workflow"], path)

    def test_lifecycle_inventory_is_self_reconciling(self) -> None:
        checker = self.text("scripts/ci/check-lifecycle-scripts.sh")
        self.assertIn("untracked lifecycle shell entrypoint", checker)
        self.assertIn("untracked lifecycle PowerShell entrypoint", checker)
        self.assertIn("-name '*.ps1'", checker)
        self.assertIn("rglob", checker)

    def test_release_set_keeps_older_incomplete_version_failed(self) -> None:
        helper = ROOT / "scripts/ci/reconcile-release-set.py"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for tag, complete in (("v1.0.0", False), ("v1.1.0", True)):
                directory = root / tag
                directory.mkdir()
                (directory / "reconciliation.json").write_text(json.dumps({"complete": complete}))
            output = root / "aggregate.json"
            result = subprocess.run(["python3", str(helper), "--reports", str(root), "--output", str(output)], check=False)
            self.assertNotEqual(0, result.returncode)
            reports = json.loads(output.read_text())["versions"]
            self.assertEqual(["v1.0.0", "v1.1.0"], [row["tag"] for row in reports])

    def test_irreversible_publications_remain_visible_and_stable_pointer_is_last(self) -> None:
        release = self.text(".github/workflows/release.yml")
        candidate = release.index('npm publish --provenance --access public --tag "candidate-$version"')
        promote = release.index("scripts/ci/promote-release.sh")
        stable = release.index("scripts/ci/promote-npm-pointer.py promote")
        self.assertLess(candidate, promote)
        self.assertLess(promote, stable)
        reminder = self.text(".github/workflows/release-publish-reminder.yml")
        self.assertIn("[.tag_name, .draft] | @tsv", reminder)
        self.assertIn("draft release is missing release-manifest.json", reminder)

    def test_every_npm_publication_is_provenance_attested(self) -> None:
        text = self.text(".github/workflows/release.yml")
        publishes = [line.strip() for line in text.splitlines()
                     if "npm publish " in line and not line.strip().startswith("#")]
        self.assertTrue(publishes, "release.yml must publish the npm launcher")
        for line in publishes:
            self.assertIn("--provenance", line, f"npm publish without provenance: {line}")
        release = yaml.load(text, Loader=yaml.BaseLoader)
        for name, job in release["jobs"].items():
            if not any("npm publish" in step.get("run", "") for step in job.get("steps", [])):
                continue
            self.assertEqual(
                "write",
                job.get("permissions", {}).get("id-token"),
                f"job {name} publishes to npm but cannot mint a provenance attestation",
            )

    def test_stable_promotion_is_serialized_and_restored_before_redraft(self):
        release = yaml.load(self.text(".github/workflows/release.yml"), Loader=yaml.BaseLoader)
        job = release["jobs"]["release"]
        self.assertEqual(job["concurrency"]["group"], "labby-stable-release-promotion")
        self.assertEqual(job["concurrency"]["cancel-in-progress"], "false")
        rollback = next(step["run"] for step in job["steps"] if step.get("name") == "Roll back partial publication")
        self.assertLess(rollback.index("promote-npm-pointer.py rollback"), rollback.index('gh release edit "$RELEASE_TAG" --draft=true'))
        self.assertIn('if [[ "$npm_rc" != 0 ]]', rollback)

    def test_n_minus_one_uses_real_runtime_schema_not_probe_tables(self) -> None:
        helper = self.text("scripts/ci/n-minus-one-durable-state.py")
        self.assertNotIn("n1_compatibility_probe", helper)
        for table in ("registered_clients", "access_security_events", "upstream_calls"):
            self.assertIn(table, helper)

    def test_shared_cache_policy_is_fail_closed_and_ref_scoped(self) -> None:
        workflow = self.text(".github/workflows/ci.yml")
        action = self.text(".github/actions/setup-rust-kache/action.yml")
        self.assertIn("scripts/ci/check-cache-boundary.py", workflow)
        self.assertIn("github.run_id", workflow)
        self.assertIn("s3-prefix: ${{ env.KACHE_S3_PREFIX }}/${{ github.run_id }}", action)
        self.assertNotIn("KACHE_S3_ACCESS_KEY: ${{ secrets.KACHE_S3_ACCESS_KEY }}", workflow)
        self.assertIn("KACHE_S3_PREFIX_ENFORCED", workflow)
        self.assertIn("KACHE_S3_PREFIX_ENFORCED", self.text("scripts/ci/check-cache-boundary.py"))

    def test_published_builds_restore_no_cache(self) -> None:
        names = publishing_workflows()
        self.assertLessEqual({"release.yml", "mcp-registry.yml"}, names)
        for name in sorted(names):
            for job_name, job in yaml.load(self.text(f".github/workflows/{name}"), Loader=yaml.BaseLoader)["jobs"].items():
                steps = job.get("steps", [])
                if job.get("uses") and not job["uses"].startswith("./"):
                    steps = [{"uses": job["uses"]}]
                with self.subTest(workflow=name, job=job_name):
                    self.assertEqual([], restored_caches(steps))

    def test_ordinary_ci_keeps_its_caches(self) -> None:
        for name in ("setup-rust-kache", "build-gateway-admin"):
            with self.subTest(action=name):
                action = yaml.load(self.text(f".github/actions/{name}/action.yml"), Loader=yaml.BaseLoader)
                self.assertEqual("true", action["inputs"]["enable-cache"]["default"])
        for job in yaml.load(self.text(".github/workflows/ci.yml"), Loader=yaml.BaseLoader)["jobs"].values():
            for step in job.get("steps", []):
                if step.get("uses") == "./.github/actions/build-gateway-admin":
                    self.assertNotIn("enable-cache", step.get("with", {}))

    def test_cache_check_recognises_each_way_to_turn_a_cache_on(self) -> None:
        node = "actions/setup-node@" + "0" * 40
        on = {
            "cache action": {"uses": "actions/cache/restore@" + "0" * 40},
            "Cargo cache": {"uses": "Swatinem/rust-cache@" + "0" * 40},
            "setup-node pnpm": {"uses": node, "with": {"cache": "pnpm", "package-manager-cache": "false"}},
            "setup-node default": {"uses": node, "with": {"node-version": "24"}},
            "pnpm store": {"uses": "pnpm/action-setup@" + "0" * 40, "with": {"cache": "true"}},
            "Rust action default": {"uses": "./.github/actions/setup-rust-kache"},
            "web action default": {"uses": "./.github/actions/build-gateway-admin"},
            "computed switch": {
                "uses": "./.github/actions/setup-rust-kache",
                "with": {"enable-cache": "${{ runner.os == 'Linux' }}"},
            },
        }
        for label, step in on.items():
            with self.subTest(label):
                self.assertTrue(restored_caches([step]))
        gated = {"uses": "Swatinem/rust-cache@" + "0" * 40, "if": CACHE_GATE + " && runner.os == 'Linux'"}
        self.assertEqual([], restored_caches([gated], gated_off=True))
        self.assertTrue(restored_caches([gated], gated_off=False))
        gated["if"] += " || runner.os == 'macOS'"
        self.assertTrue(restored_caches([gated], gated_off=True))

    def test_pull_request_workflow_has_no_repository_cache_secret_reference(self) -> None:
        workflows = "\n".join(path.read_text() for path in (ROOT / ".github/workflows").glob("*.yml"))
        self.assertNotIn("secrets.KACHE_S3_ACCESS_KEY", workflows)
        self.assertNotIn("secrets.KACHE_S3_SECRET_KEY", workflows)

    def test_pull_request_jobs_do_not_receive_shared_kache_credentials(self) -> None:
        workflow = self.text(".github/workflows/ci.yml")
        header = workflow[: workflow.index("jobs:")]
        self.assertIn('KACHE_S3_ACCESS_KEY: ""', header)
        self.assertIn('KACHE_S3_SECRET_KEY: ""', header)
        self.assertNotIn("secrets.KACHE_S3_", workflow)

    def test_ci_runs_centralized_lifecycle_static_analysis(self) -> None:
        workflow = self.text(".github/workflows/ci.yml")
        self.assertIn("scripts/ci/check-lifecycle-scripts.sh", workflow)
        self.assertNotIn("PSScriptAnalyzer", workflow)
        self.assertNotIn("Invoke-ScriptAnalyzer", workflow)

class PromotionDurabilityTests(unittest.TestCase):
    def npm_helper(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location("npm_pointer", ROOT / "scripts/ci/promote-npm-pointer.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def test_npm_verification_tolerates_delay_and_transient_errors(self):
        from unittest.mock import patch
        helper = self.npm_helper()
        with patch.object(helper, "latest", side_effect=["1.0.0", subprocess.CalledProcessError(1, "npm"), "1.1.0"]) as read, patch.object(helper.time, "sleep") as sleep:
            helper.verify_latest("@example/pkg", "1.1.0")
        self.assertEqual(3, read.call_count)
        self.assertEqual(2, sleep.call_count)

    def test_npm_verification_exhausts_and_supports_removed_pointer(self):
        from unittest.mock import patch
        helper = self.npm_helper()
        with patch.object(helper, "latest", return_value="1.0.0") as read, patch.object(helper.time, "sleep") as sleep:
            with self.assertRaisesRegex(ValueError, "timed out"):
                helper.verify_latest("@example/pkg", "1.1.0")
        self.assertEqual(20, read.call_count)
        self.assertEqual(19, sleep.call_count)
        with patch.object(helper, "latest", side_effect=["1.1.0", None]), patch.object(helper.time, "sleep"):
            helper.verify_latest("@example/pkg", None)


class ReleaseHelperTests(unittest.TestCase):
    def text(self, relative: str) -> str:
        return (ROOT / relative).read_text()

    def test_mcp_digest_matches_registry_default_false_omissions(self) -> None:
        # The public v2.2.1 entry dropped these false flags and previously
        # produced a different digest despite describing the same package.
        submitted = {
            "name": "ai.dinglebear/labby",
            "packages": [{
                "identifier": "@dinglebear/labby",
                "packageArguments": [{
                    "value": "mcp", "isRequired": True,
                    "isSecret": False, "isRepeated": False,
                }],
                "environmentVariables": [{
                    "name": "LABBY_LOG", "isRequired": False,
                    "isSecret": False,
                }],
                "enabled": False,
            }],
        }
        served = json.loads(json.dumps(submitted))
        argument = served["packages"][0]["packageArguments"][0]
        argument.pop("isSecret")
        argument.pop("isRepeated")
        variable = served["packages"][0]["environmentVariables"][0]
        variable.pop("isRequired")
        variable.pop("isSecret")
        self.assertEqual(manifest_sha256(submitted), manifest_sha256(served))
        served["packages"][0]["enabled"] = True
        self.assertNotEqual(manifest_sha256(submitted), manifest_sha256(served))

    def test_immutable_uploader_reuses_equal_bytes_and_rejects_drift(self) -> None:
        helper = ROOT / "scripts/ci/upload-immutable-release-assets.sh"
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp); remote = work / "remote"; remote.mkdir(); local = work / "asset"; local.write_text("same")
            gh = work / "gh"
            gh.write_text("#!/bin/sh\nif [ \"$1 $2\" = \"release download\" ]; then cp \"$REMOTE/$5\" \"$7/$5\"; else echo \"$*\" >>\"$CALL_LOG\"; fi\n")
            gh.chmod(0o755); (remote / "asset").write_text("same")
            env = os.environ | {"PATH": f"{work}:{os.environ['PATH']}", "REMOTE": str(remote), "CALL_LOG": str(work / "calls"), "RELEASE_TAG": "v1"}
            self.assertEqual(0, subprocess.run([str(helper), "--", str(local)], env=env).returncode)
            local.write_text("different")
            self.assertEqual(73, subprocess.run([str(helper), "--", str(local)], env=env, stderr=subprocess.DEVNULL).returncode)

    def test_compound_rollback_fails_when_any_surface_fails(self) -> None:
        helper = ROOT / "scripts/ci/compound-release-rollback.py"
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp); output = work / "out.json"
            command = ["python3", str(helper), "--npm-pointer-rc", "7", "--github-rc", "0", "--npm-candidate-published", "false", "--mcp-version-published", "false", "--output", str(output)]
            self.assertNotEqual(0, subprocess.run(command, stdout=subprocess.DEVNULL).returncode)
            result = json.loads(output.read_text())
            self.assertEqual("failed", result["status"])
            self.assertEqual("failed", result["npm_pointer"]["status"])
            command[command.index("--npm-pointer-rc") + 1] = "0"
            command[command.index("--github-rc") + 1] = "1"
            self.assertNotEqual(0, subprocess.run(command, stdout=subprocess.DEVNULL).returncode)
            self.assertEqual("failed", json.loads(output.read_text())["github_release"]["status"])
            command[command.index("--github-rc") + 1] = "0"
            self.assertEqual(0, subprocess.run(command, stdout=subprocess.DEVNULL).returncode)
            self.assertNotIn("image_registry", json.loads(output.read_text()))

    def test_early_release_failure_retains_published_candidate_inventory(self) -> None:
        release = yaml.load(self.text(".github/workflows/release.yml"), Loader=yaml.BaseLoader)
        job = release["jobs"]["release"]
        self.assertIn("npm-candidate", job["needs"])
        rollback = next(step["run"] for step in job["steps"] if step.get("name") == "Roll back partial publication")
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            output = work / "rollback.json"
            # No local release steps have completed, so no receipts exist.
            # Block external commands even if a future workflow edit calls one.
            for name in ("gh", "npm", "node"):
                stub = work / name
                stub.write_text("#!/bin/sh\nexit 88\n")
                stub.chmod(0o755)
            result = subprocess.run(
                ["bash", "-c", rollback.replace("/tmp/", "${TEST_RECEIPT_ROOT}/").replace("${{ needs.mcp-candidate.result == 'success' }}", "true")],
                cwd=ROOT, capture_output=True, text=True,
                env={**os.environ, "PATH": f"{work}:{os.environ['PATH']}",
                     "TEST_RECEIPT_ROOT": str(work), "ROLLBACK_STATUS_FILE": str(output)},
            )
            self.assertNotEqual(0, result.returncode)
            receipt = json.loads(output.read_text())
            self.assertEqual("manual_reconciliation_required", receipt["npm_candidate"]["status"])
            self.assertEqual("manual_reconciliation_required", receipt["mcp_version"]["status"])

    def test_compound_rollback_never_hides_irreversible_registry_identity(self) -> None:
        helper = ROOT / "scripts/ci/compound-release-rollback.py"
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp); output = work / "out.json"
            command = ["python3", str(helper), "--github-rc", "0", "--npm-candidate-published", "true", "--mcp-version-published", "true", "--output", str(output)]
            self.assertNotEqual(0, subprocess.run(command, stdout=subprocess.DEVNULL).returncode)
            result = json.loads(output.read_text())
            self.assertEqual("manual_reconciliation_required", result["npm_candidate"]["status"])
            self.assertEqual("manual_reconciliation_required", result["mcp_version"]["status"])
    def test_release_incident_is_idempotently_created_updated_and_closed(self) -> None:
        script = ROOT / "scripts/ci/manage-release-incident.sh"
        cases = (
            (
                "update exact issue",
                "false",
                '[{"number":9,"title":"Release publication is incomplete soon"}]\n[{"number":17,"title":"Release publication is incomplete","user":{"login":"github-actions[bot]"}}]',
                ("api|--method|PATCH|repos/acme/labby/issues/17", "FIELD|body=The aggregate release reconciler found a mismatch."),
                ("api|--method|POST|repos/acme/labby/issues",),
            ),
            (
                "close exact issue",
                "true",
                '[{"number":17,"title":"Release publication is incomplete","user":{"login":"github-actions[bot]"}}]',
                (
                    "api|--method|POST|repos/acme/labby/issues/17/comments",
                    "api|--method|PATCH|repos/acme/labby/issues/17",
                    "FIELD|body=All release distributions now match the immutable manifest.",
                    "FIELD|state=closed",
                ),
                ("api|--method|POST|repos/acme/labby/issues|",),
            ),
            (
                "create when only fuzzy issue and exact-title pull request exist",
                "false",
                '[{"number":21,"title":"Release publication is incomplete soon"},{"number":22,"title":"Release publication is incomplete","user":{"login":"github-actions[bot]"},"pull_request":{"url":"https://example.test/pr/22"}}]',
                (
                    "api|--method|POST|repos/acme/labby/issues",
                    "FIELD|title=Release publication is incomplete",
                    "FIELD|body=The aggregate release reconciler found a mismatch.",
                ),
                ("api|--method|PATCH|repos/acme/labby/issues/21", "api|--method|PATCH|repos/acme/labby/issues/22"),
            ),
            (
                "complete with no exact issue",
                "true",
                '[{"number":21,"title":"Release publication is incomplete soon"}]',
                (),
                ("api|--method|POST|", "api|--method|PATCH|"),
            ),
        )
        for name, complete, issues, expected, forbidden in cases:
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp:
                work = Path(tmp)
                log = work / "calls"
                gh = work / "gh"
                gh.write_text(
                    "#!/bin/sh\n"
                    "printf '%s|%s|%s|%s\\n' \"$1\" \"$2\" \"$3\" \"$4\" >> \"$CALL_LOG\"\n"
                    "for arg in \"$@\"; do\n"
                    "  case \"$arg\" in state=*|title=*|body=*) printf 'FIELD|%s\\n' \"$arg\" >> \"$CALL_LOG\";; esac\n"
                    "done\n"
                    "if [ \"$1\" = api ] && [ \"$2\" = --paginate ]; then\n"
                    "  printf '%s\\n' \"$GH_ISSUES_JSON\"\n"
                    "fi\n"
                )
                gh.chmod(0o755)
                (work / "reconciliation.json").write_text('{"complete":false}')
                env = os.environ | {
                    "PATH": f"{work}:{os.environ['PATH']}",
                    "CALL_LOG": str(log),
                    "GH_ISSUES_JSON": issues,
                    "GITHUB_SERVER_URL": "https://github.test",
                    "GITHUB_REPOSITORY": "acme/labby",
                    "GITHUB_RUN_ID": "1",
                }
                result = subprocess.run(
                    ["bash", str(script), complete],
                    cwd=work,
                    env=env,
                    text=True,
                    capture_output=True,
                    check=False,
                )
                self.assertEqual(0, result.returncode, result.stderr)
                calls = log.read_text()
                self.assertIn("api|--paginate|repos/acme/labby/issues?state=open&per_page=100|", calls)
                for fragment in expected:
                    self.assertIn(fragment, calls)
                for fragment in forbidden:
                    self.assertNotIn(fragment, calls)

        helper = script.read_text()
        self.assertNotIn("gh issue", helper)
        self.assertNotIn("head -1", helper)
        self.assertIn("gh api --paginate", helper)
        self.assertIn('has("pull_request") | not', helper)

    def test_cache_boundary_denies_pr_credentials_and_partial_capabilities(self) -> None:
        script = str(ROOT / "scripts/ci/check-cache-boundary.py")
        base = ["python3", script, "--event", "pull_request", "--ref", "refs/pull/1/merge", "--run-id", "42"]
        for env in (
            {"KACHE_S3_ACCESS_KEY": "access", "KACHE_S3_SECRET_KEY": "secret"},
            {"KACHE_S3_ACCESS_KEY": "access"},
        ):
            self.assertNotEqual(0, subprocess.run(base, env=os.environ | env, check=False).returncode)
        trusted = ["python3", script, "--event", "push", "--ref", "refs/heads/main", "--run-id", "42"]
        capability = {"KACHE_S3_ACCESS_KEY": "access", "KACHE_S3_SECRET_KEY": "secret", "KACHE_S3_PREFIX": "rust/main"}
        self.assertNotEqual(0, subprocess.run(trusted, env=os.environ | capability, check=False).returncode)
        capability["KACHE_S3_PREFIX_ENFORCED"] = "true"
        self.assertEqual(0, subprocess.run(trusted, env=os.environ | capability, check=False).returncode)
        # Only a caller that opts in may write from a nightly run, and only on main.
        for event, ref, extra, accepted in (
            ("schedule", "refs/heads/main", [], False),
            ("schedule", "refs/heads/main", ["--allow-nightly"], True),
            ("schedule", "refs/heads/topic", ["--allow-nightly"], False),
            ("workflow_dispatch", "refs/heads/main", ["--allow-nightly"], False),
            ("pull_request", "refs/pull/1/merge", ["--allow-nightly"], False),
        ):
            command = ["python3", script, "--event", event, "--ref", ref, "--run-id", "42", *extra]
            result = subprocess.run(command, env=os.environ | capability, check=False)
            self.assertEqual(accepted, result.returncode == 0, (event, ref, extra))

    def test_provenance_verifier_pins_identity_and_offline_trust_inputs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            log = work / "calls"
            gh = work / "gh"
            gh.write_text("#!/bin/sh\ncase \"$*\" in --version) echo 'gh version 2.102.0'; exit 0;; 'attestation verify --help') exit 0;; esac\nprintf '%s\\n' \"$*\" > \"$CALL_LOG\"\n")
            gh.chmod(0o755)
            artifact = work / "artifact"
            bundle = work / "bundle.jsonl"
            root = work / "trusted-root.jsonl"
            for path in (artifact, bundle, root):
                path.write_text("fixture")
            env = os.environ | {"PATH": f"{work}:{os.environ['PATH']}", "CALL_LOG": str(log), "GH_VERIFIER": str(gh)}
            result = subprocess.run(
                [
                    "bash", str(ROOT / "scripts/ci/verify-release-provenance.sh"),
                    "--repo", "acme/labby", "--workflow", "release.yml",
                    "--ref", "refs/tags/v1.2.3", "--artifact", str(artifact),
                    "--bundle", str(bundle), "--trusted-root", str(root),
                ], env=env, check=False,
            )
            self.assertEqual(0, result.returncode)
            call = log.read_text()
            self.assertIn("--repo acme/labby", call)
            self.assertIn("--signer-workflow acme/labby/.github/workflows/release.yml", call)
            self.assertIn("--source-ref refs/tags/v1.2.3", call)
            self.assertIn("--deny-self-hosted-runners", call)
            self.assertIn(f"--bundle {bundle}", call)
            self.assertIn(f"--custom-trusted-root {root}", call)

    def test_provenance_verifier_rejects_wrong_online_and_offline_identity(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp); artifact = work / "artifact"; artifact.write_text("fixture")
            gh = work / "gh"
            gh.write_text(
                "#!/bin/sh\n"
                "case \"$*\" in --version) echo 'gh version 2.102.0'; exit 0;; 'attestation verify --help') exit 0;; esac\n"
                "case \" $* \" in\n"
                "*'--repo acme/labby '*'--signer-workflow acme/labby/.github/workflows/release.yml '*'--source-ref refs/tags/v1.2.3 '*) exit 0;;\n"
                "*) exit 9;; esac\n"
            )
            gh.chmod(0o755)
            env = os.environ | {"PATH": f"{work}:{os.environ['PATH']}", "GH_VERIFIER": str(gh)}
            base = ["bash", str(ROOT / "scripts/ci/verify-release-provenance.sh"), "--workflow", "release.yml", "--ref", "refs/tags/v1.2.3", "--artifact", str(artifact)]
            self.assertEqual(0, subprocess.run(base + ["--repo", "acme/labby"], env=env, check=False).returncode)
            self.assertNotEqual(0, subprocess.run(base + ["--repo", "evil/labby"], env=env, check=False).returncode)
            bundle = work / "bundle"; root = work / "root"; bundle.write_text("x"); root.write_text("x")
            wrong = base + ["--repo", "evil/labby", "--bundle", str(bundle), "--trusted-root", str(root)]
            self.assertNotEqual(0, subprocess.run(wrong, env=env, check=False).returncode)

    def test_n_minus_one_driver_fails_closed_when_adapter_stage_is_missing(self) -> None:
        result = subprocess.run(
            ["bash", str(ROOT / "scripts/ci/qualify-n-minus-one.sh"), "unix", "v1.0.0", "v1.1.0"],
            text=True,
            capture_output=True,
            env={"PATH": os.environ["PATH"]},
            check=False,
        )
        self.assertNotEqual(0, result.returncode)
        self.assertIn("LABBY_N_MINUS_ONE_INSTALL_PREVIOUS", result.stderr)

    def test_n_minus_one_requires_provenance_authenticated_action_and_restart(self) -> None:
        driver = (ROOT / "scripts/ci/qualify-n-minus-one.sh").read_text()
        for stage in ("verify_provenance", "authenticated_action", "restart", "verify_restart"):
            self.assertIn(stage, driver)

    def test_manifest_and_reconciler_bind_exact_subject_digests(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            subject = work / "lab-linux.tar.gz"
            subject.write_bytes(b"candidate")
            sbom = work / "lab-linux.spdx.json"
            sbom.write_bytes(b"sbom")
            manifest = work / "manifest.json"
            subprocess.run(
                [
                    "python3", str(ROOT / "scripts/ci/create-release-manifest.py"),
                    "--tag", "v1.2.3", "--repository", "acme/labby",
                    "--mcp-manifest-sha256", "2" * 64,
                    "--output", str(manifest), str(subject), str(sbom),
                ],
                check=True,
            )
            row = json.loads(manifest.read_text())["subjects"][0]
            observed = work / "observed.json"
            manifest_data = json.loads(manifest.read_text())
            verified = [{"subject": item["subject"], "status": "verified"} for item in manifest_data["attestations"]]
            observed.write_text(json.dumps({"subjects": [row, row["sbom"]], "attestations": verified, "distributions": manifest_data["distributions"]}))
            command = ["python3", str(ROOT / "scripts/ci/reconcile-release.py"), "--manifest", str(manifest), "--observed", str(observed)]
            self.assertEqual(0, subprocess.run(command, check=False).returncode)
            row["sha256"] = "0" * 64
            observed.write_text(json.dumps({"subjects": [row, row["sbom"]], "attestations": verified, "distributions": manifest_data["distributions"]}))
            failed = subprocess.run(command, text=True, capture_output=True, check=False)
            self.assertNotEqual(0, failed.returncode)
            self.assertIn('"mismatched": ["lab-linux.tar.gz"]', failed.stdout)

    def test_manifest_binds_archive_sboms_without_an_image_distribution(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            archive = work / "lab-linux.tar.gz"
            archive_sbom = work / "lab-linux.spdx.json"
            for path, data in ((archive, b"archive"), (archive_sbom, b"archive-sbom")):
                path.write_bytes(data)
            manifest = work / "manifest.json"
            result = subprocess.run([
                "python3", str(ROOT / "scripts/ci/create-release-manifest.py"),
                "--tag", "v1.2.3", "--repository", "acme/labby", "--output", str(manifest),
                "--mcp-manifest-sha256", "2" * 64,
                str(archive), str(archive_sbom),
            ], text=True, capture_output=True, check=False)
            self.assertEqual(0, result.returncode, result.stderr)
            data = json.loads(manifest.read_text())
            subject = next(row for row in data["subjects"] if row["name"] == archive.name)
            self.assertEqual(archive_sbom.name, subject["sbom"]["name"])
            self.assertEqual({"github", "npm", "mcp"}, set(data["distributions"]))
            rejected = subprocess.run([
                "python3", str(ROOT / "scripts/ci/create-release-manifest.py"),
                "--tag", "v1.2.3", "--repository", "acme/labby", "--output", str(manifest),
                "--mcp-manifest-sha256", "2" * 64,
                "--image", "ghcr.io/acme/labby", str(archive), str(archive_sbom),
            ], text=True, capture_output=True, check=False)
            self.assertNotEqual(0, rejected.returncode, "the manifest no longer accepts a container image")

    def test_manifest_rejects_an_invalid_mcp_hash(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp); archive = work / "lab.tar.gz"; sbom = work / "lab.spdx.json"
            archive.write_bytes(b"a"); sbom.write_bytes(b"s")
            base = ["python3", str(ROOT / "scripts/ci/create-release-manifest.py"), "--tag", "v1.0.0", "--repository", "a/b", "--mcp-manifest-sha256", "2" * 64, str(archive), str(sbom)]
            broken = list(base)
            broken[broken.index("--mcp-manifest-sha256") + 1] = "bad"
            self.assertNotEqual(0, subprocess.run(broken, check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode)

    def test_version_release_manifest_omits_independent_image(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            archive = work / "lab.tar.gz"
            sbom = work / "lab.spdx.json"
            archive.write_bytes(b"binary archive")
            sbom.write_bytes(b"sbom")
            manifest = work / "release-manifest.json"
            subprocess.run([
                "python3", str(ROOT / "scripts/ci/create-release-manifest.py"),
                "--tag", "v1.2.3", "--repository", "dinglebear-ai/labby",
                "--mcp-manifest-sha256", "a" * 64,
                "--output", str(manifest), str(archive), str(sbom),
            ], check=True)
            data = json.loads(manifest.read_text())
            self.assertEqual({"github", "npm", "mcp"}, set(data["distributions"]))
            observed = work / "observed.json"
            observed.write_text(json.dumps({
                "subjects": [data["subjects"][0], data["subjects"][0]["sbom"]],
                "distributions": data["distributions"],
                "attestations": [{"subject": row["subject"], "status": "verified"} for row in data["attestations"]],
            }))
            result = subprocess.run([
                "python3", str(ROOT / "scripts/ci/reconcile-release.py"),
                "--manifest", str(manifest), "--observed", str(observed),
            ], capture_output=True, text=True, check=False)
            self.assertEqual(0, result.returncode, result.stdout + result.stderr)

    def test_reconciler_requires_every_distribution_and_exact_subject(self) -> None:
        expected = {
            "schema": "ai.dinglebear.labby/release-manifest/v1", "tag": "v1.2.3",
            "subjects": [{"name": "a", "sha256": "1" * 64, "sbom": {"name": "a.spdx.json", "sha256": "2" * 64}}],
            "distributions": {name: {"identity": name} for name in ("github", "npm", "incus", "mcp")},
        }
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp); manifest = work / "manifest"; observed = work / "observed"
            manifest.write_text(json.dumps(expected))
            for missing in (None, "npm", "incus", "mcp"):
                current = json.loads(json.dumps(expected))
                current["distributions"].pop(missing, None)
                current["subjects"].append(expected["subjects"][0]["sbom"])
                observed.write_text(json.dumps(current))
                result = subprocess.run(["python3", str(ROOT / "scripts/ci/reconcile-release.py"), "--manifest", str(manifest), "--observed", str(observed)], check=False)
                self.assertEqual(0 if missing is None else 1, result.returncode, missing)

    def test_observer_has_authoritative_remote_probe_for_every_surface(self) -> None:
        observer = (ROOT / "scripts/ci/observe-release.py").read_text()
        for contract in ("gh release", "npm", "incus", "registry.modelcontextprotocol.io/v0.1"):
            self.assertIn(contract, observer)

    def test_upgrade_qualification_consumes_exact_built_candidate(self) -> None:
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        job = workflow[workflow.index("  upgrade-qualification:"):workflow.index("  npm-candidate:")]
        self.assertIn("actions/download-artifact@", job)
        self.assertIn("LABBY_N_MINUS_ONE_CANDIDATE_BINARY", job)
        self.assertIn("LABBY_N_MINUS_ONE_CANDIDATE_SHA256", job)
        self.assertNotIn("LABBY_ALLOW_SOURCE_FALLBACK=1", job)

    def test_n_minus_one_verifies_attested_archive_before_extraction(self) -> None:
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        build = workflow[workflow.index("  build:"):workflow.index("  upgrade-qualification:")]
        self.assertIn("actions/attest-build-provenance@", build)
        self.assertIn("subject-path: ${{ matrix.archive }}", build)
        qualification = workflow[workflow.index("  upgrade-qualification:"):workflow.index("  npm-candidate:")]
        verify = qualification.index("verify-release-provenance.sh")
        extract = qualification.index("tar -C candidate")
        self.assertLess(verify, extract)
        self.assertIn("LABBY_N_MINUS_ONE_CANDIDATE_ARCHIVE", qualification)
        self.assertIn("LABBY_N_MINUS_ONE_CANDIDATE_ARCHIVE_SHA256", qualification)
        self.assertIn("LABBY_N_MINUS_ONE_CANDIDATE_BINDING", qualification)

    def test_all_n_minus_one_adapters_exist_and_are_executable(self) -> None:
        for name in ("unix", "windows", "macos", "host-service"):
            path = ROOT / "scripts/ci/n-minus-one" / name
            self.assertTrue(path.is_file(), name)
            self.assertTrue(os.access(path, os.X_OK), name)
            adapter = path.read_text()
            self.assertIn("LABBY_N_MINUS_ONE_CANDIDATE_ARCHIVE", adapter, name)
            self.assertIn("verify-provenance", adapter, name)

    def test_host_service_resets_start_budget_only_after_rollback_proof(self) -> None:
        text = self.text("scripts/ci/n-minus-one/host-service")
        helper = text[text.index("begin_candidate_phase() {"):text.index("require_fixture() {")]
        for failure in ("", "version", "state", "auth", "reset"):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as tmp:
                calls = Path(tmp) / "calls"
                harness = r'''set -eu
LABBY_PREVIOUS_VERSION=v1.13.3
record() { printf '%s\n' "$1" >>"$CALLS"; test "$FAILURE" != "$1"; }
version() { test "$1" = v1.13.3; record version; }
customized_state() { record state; }
authenticated_action() { record auth; }
sudo() { test "$*" = 'systemctl reset-failed labby.service'; record reset; }
'''
                result = subprocess.run(["bash", "-c", harness + helper + "begin_candidate_phase"],
                                        env={**os.environ, "CALLS": str(calls), "FAILURE": failure},
                                        capture_output=True, text=True, timeout=10)
                expected = ["version", "state", "auth", "reset"]
                if failure:
                    expected = expected[:expected.index(failure) + 1]
                self.assertEqual(calls.read_text().splitlines(), expected)
                self.assertEqual(result.returncode, 1 if failure else 0, result.stderr)
        upgrade = text[text.index("  upgrade)"):text.index("  verify-candidate)")]
        self.assertLess(upgrade.index("recover_state restore"), upgrade.index("begin_candidate_phase"))
        self.assertLess(upgrade.index("begin_candidate_phase"), upgrade.index('-- sudo "$candidate"'))

    def test_host_service_verify_stages_require_a_running_service(self) -> None:
        running = {"installed": True, "active_state": "active", "local_ready": True, "local_ready_error": None}
        absent = {"installed": False, "active_state": None, "local_ready": None, "local_ready_error": "no answer"}
        down = "labby.service is not running: "
        reports = {
            "running": (running, 0, None),
            "absent": (absent, 0, down + 'installed is false, expected true; active_state is null, expected "active"; '
                       "local_ready is null, expected true (no answer)"),
            "stopped": ({**running, "active_state": "inactive"}, 0, down + 'active_state is "inactive"'),
            "stopped-exit-1": ({**running, "active_state": "inactive"}, 1, down + 'active_state is "inactive"'),
            "not-ready": ({**running, "local_ready": False}, 0, down + "local_ready is false"),
            "wrong-type": ({**running, "local_ready": 1.5}, 0, down + "local_ready is 1.5"),
            "field-missing": ({"installed": True, "local_ready": True}, 0, down + "active_state is null"),
            "empty": ("", 0, "labby.service status is not JSON"),
            "text": ("installed : yes", 0, "labby.service status is not JSON"),
            "list": ([], 0, "labby.service status is not a JSON object"),
            "command-failed": (running, 1, "labby.service status command failed"),
        }
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            scripts, commands = work / "scripts/ci", work / "commands"
            home, state = work / "labby-home", work / "labby-n-minus-one/host-service"
            for directory in (scripts / "n-minus-one", commands, home, state):
                directory.mkdir(parents=True)
            # Run whole stages of the real adapter against a stub binary and home.
            adapter = scripts / "n-minus-one/host-service"
            adapter.write_text(self.text("scripts/ci/n-minus-one/host-service")
                               .replace("/usr/local/bin/labby", str(commands / "labby"))
                               .replace("/home/labby/.labby", str(home)))
            (scripts / "n-minus-one-token.sh").write_text(self.text("scripts/ci/n-minus-one-token.sh"))
            (scripts / "n-minus-one-durable-state.py").write_text("")
            stubs = {
                "uname": "echo Linux",
                "ps": "echo systemd",
                "systemctl": "exit 97",
                "sudo": 'exec "$@"',
                # HTTP keeps answering: only the status fields tell the cases apart.
                "curl": 'case "$*" in *snippets.get*) echo preserved-state;; esac',
                "labby": """case "$*" in
  --version) echo "labby $VERSION" ;;
  'host service --help') test "$GRAMMAR" = current ;;
  'host service status --json') test "$GRAMMAR" = current && cat "$REPORT" && exit "$STATUS_EXIT" ;;
  'setup host-service status --json') test "$GRAMMAR" = older && cat "$REPORT" && exit "$STATUS_EXIT" ;;
  *) exit 98 ;;
esac""",
            }
            for name, body in stubs.items():
                (commands / name).write_text(f"#!/bin/sh\n{body}\n")
                (commands / name).chmod(0o755)
            # verify-rollback also requires the setting that the rollback stage adds.
            (home / ".env").write_text("LABBY_MCP_HTTP_TOKEN=fixture\nN_MINUS_ONE_OPERATOR_SETTING=kept\n")
            (home / "config.toml").write_text("config_version = 1\n")
            (state / "baseline-token").write_text("fixture\n")
            (state / "full-durable-state.tar.gz").write_text("fixture")
            digest = hashlib.sha256((home / "config.toml").read_bytes()).hexdigest()
            (state / "state.sha256").write_text(f"{digest}  config.toml\n")
            report = work / "report"
            stages = (("verify-previous", "2.9.1", "current"), ("verify-previous", "1.13.3", "older"),
                      ("verify-candidate", "3.0.0", "current"), ("verify-restart", "3.0.0", "current"),
                      ("verify-rollback", "2.9.1", "current"))
            for stage, version, grammar in stages:
                for case, (body, status_exit, message) in reports.items():
                    with self.subTest(stage=stage, grammar=grammar, case=case):
                        report.write_text(body if isinstance(body, str) else json.dumps(body))
                        result = subprocess.run(
                            ["bash", str(adapter), stage], text=True, capture_output=True, timeout=30,
                            env={**os.environ, "PATH": f"{commands}:{os.environ['PATH']}", "RUNNER_TEMP": str(work),
                                 "VERSION": version, "GRAMMAR": grammar, "REPORT": str(report),
                                 "STATUS_EXIT": str(status_exit), "LABBY_PREVIOUS_VERSION": f"v{version}",
                                 "LABBY_CANDIDATE_VERSION": f"v{version}"},
                        )
                        if message is None:
                            self.assertEqual(0, result.returncode, result.stdout + result.stderr)
                        else:
                            self.assertNotEqual(0, result.returncode)
                            self.assertIn(message, result.stderr)

    def test_baseline_credentials_survive_formatting_but_reject_rotation(self) -> None:
        for adapter in ("host-service",):
            with self.subTest(adapter=adapter), tempfile.TemporaryDirectory() as tmp:
                work = Path(tmp)
                env_file = work / "fixture.env"
                env_file.write_text("LABBY_MCP_HTTP_TOKEN=original-fixture-token\n")
                # Load the real adapter definitions without running host setup.
                text = self.text(f"scripts/ci/n-minus-one/{adapter}")
                definitions = text.split("require_fixture()", 1)[0]
                definitions = re.sub(r"^repo_root=.*$", 'repo_root="$1"', definitions, flags=re.M)
                fixture = r'''
fixture_env="$2/fixture.env"
baseline_token_path="$2/evidence/baseline-token"
sudo() { sed -n 's/^LABBY_MCP_HTTP_TOKEN=//p' "$fixture_env"; }
curl() {
    [[ "$*" == *"/ready"* ]] && return 0
    # The candidate accepts its current credential; continuity must be
    # enforced before curl, rather than relying on an authentication failure.
    if [[ "$*" == *"Authorization: Bearer original-fixture-token"* ]]; then
        printf 'original\n' >>"$fixture_env.calls"
    else
        printf 'replacement\n' >>"$fixture_env.calls"
    fi
}
'''
                checks = r'''
capture_baseline_token
printf '# rewritten formatting\r\n\r\nLABBY_MCP_HTTP_TOKEN=original-fixture-token\r\n' >"$fixture_env"
authenticated_action
call snippets '{"action":"help"}'
printf 'LABBY_MCP_HTTP_TOKEN=replacement-fixture-token\n' >"$fixture_env"
if authenticated_action || call snippets '{"action":"help"}'; then exit 91; fi
# Repeated seed attempts cannot rewrite retained authority.
if capture_baseline_token; then exit 92; fi
rm "$baseline_token_path"
if authenticated_action; then exit 93; fi
'''
                result = subprocess.run(
                    ["bash", "-c", definitions + fixture + checks, "fixture", str(ROOT), str(work)],
                    env={**os.environ, "RUNNER_TEMP": str(work)}, text=True, capture_output=True,
                )
                self.assertEqual(0, result.returncode, result.stderr)
                self.assertEqual("original\noriginal\n", (work / "fixture.env.calls").read_text())
                self.assertNotIn("original-fixture-token", result.stdout + result.stderr)
                self.assertNotIn("replacement-fixture-token", result.stdout + result.stderr)

    def test_service_adapters_wait_for_delayed_http_listener(self) -> None:
        class ReadyHandler(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.end_headers()

            def log_message(self, *_args):
                pass

        for adapter in ("host-service",):
            with self.subTest(adapter=adapter):
                server = HTTPServer(("127.0.0.1", 0), ReadyHandler, bind_and_activate=False)
                server.server_bind()
                server.timeout = 5
                ready_url = f"http://127.0.0.1:{server.server_address[1]}/ready"
                def serve():
                    threading.Event().wait(0.2)
                    server.server_activate()
                    server.handle_request()
                thread = threading.Thread(target=serve)
                thread.start()
                text = self.text(f"scripts/ci/n-minus-one/{adapter}")
                helper = text[text.index("wait_ready() {"):text.index("authenticated_action() {")]
                helper = helper.replace("http://127.0.0.1:8765/ready", ready_url)
                try:
                    result = subprocess.run(
                        ["bash", "-c", 'set -eu; '
                         + helper + "wait_ready"],
                        text=True, capture_output=True, timeout=10,
                    )
                    self.assertEqual(0, result.returncode, result.stderr)
                finally:
                    thread.join(timeout=6)
                    server.server_close()
                self.assertFalse(thread.is_alive())

    def test_baseline_credential_capture_is_private_and_rejects_ambiguous_input(self) -> None:
        helper = ROOT / "scripts/ci/n-minus-one-token.sh"
        for token in ("", "first\nsecond", "first\n\n", "fixture-token"):
            with self.subTest(token=token), tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "evidence" / "baseline-token"
                result = subprocess.run(
                    ["bash", "-c", 'set -euo pipefail; baseline_token_path="$2"; source "$1"; '
                     'read_current_token() { printf "%s" "$FIXTURE_TOKEN"; }; capture_baseline_token',
                     "fixture", str(helper), str(path)],
                    env={**os.environ, "FIXTURE_TOKEN": token}, text=True, capture_output=True,
                )
                if token == "fixture-token":
                    self.assertEqual(0, result.returncode, result.stderr)
                    self.assertEqual(0o600, path.stat().st_mode & 0o777)
                    self.assertEqual(0o700, path.parent.stat().st_mode & 0o777)
                    self.assertEqual("fixture-token\n", path.read_text())
                else:
                    self.assertNotEqual(0, result.returncode)
                    self.assertFalse(path.exists())

    def test_all_n_minus_one_adapters_verify_every_durable_class(self) -> None:
        helper = self.text("scripts/ci/n-minus-one-durable-state.py")
        for state_class in ("auth.db", "access.db", "usage.db", "skills/", "artifacts/", "snippets/"):
            self.assertIn(state_class, helper)
        for name in ("unix", "windows", "macos", "host-service"):
            self.assertIn("n-minus-one-durable-state.py", self.text(f"scripts/ci/n-minus-one/{name}"), name)

    def test_durable_state_probe_detects_each_missing_class(self) -> None:
        helper = ROOT / "scripts/ci/n-minus-one-durable-state.py"
        with tempfile.TemporaryDirectory() as tmp:
            schemas = {
                "auth.db": "CREATE TABLE registered_clients(client_id TEXT PRIMARY KEY,redirect_uris TEXT NOT NULL,created_at INTEGER NOT NULL)",
                "access.db": "CREATE TABLE access_security_events(event_id TEXT PRIMARY KEY,occurred_at INTEGER NOT NULL,event_kind TEXT NOT NULL,decision TEXT NOT NULL,reason_code TEXT NOT NULL,target_fingerprint BLOB NOT NULL,peer_fingerprint BLOB,metadata_json TEXT NOT NULL)",
                "usage.db": "CREATE TABLE upstream_calls(id INTEGER PRIMARY KEY AUTOINCREMENT,ts_unix INTEGER NOT NULL,upstream_name TEXT NOT NULL,tool_name TEXT NOT NULL,capability TEXT NOT NULL,operation TEXT NOT NULL,subject_scoped INTEGER NOT NULL,actor TEXT NOT NULL,outcome TEXT NOT NULL,elapsed_ms INTEGER NOT NULL,response_bytes INTEGER)",
            }
            for name, schema in schemas.items():
                with closing(sqlite3.connect(Path(tmp) / name)) as database, database:
                    database.execute(schema)
            subprocess.run(["python3", str(helper), "seed", tmp], check=True)
            self.assertEqual(0, subprocess.run(["python3", str(helper), "verify", tmp]).returncode)
            for database, statement in (
                ("auth.db", "DELETE FROM registered_clients"),
                ("access.db", "DELETE FROM access_security_events"),
                ("usage.db", "DELETE FROM upstream_calls"),
            ):
                with closing(sqlite3.connect(Path(tmp) / database)) as connection, connection:
                    connection.execute(statement)
                self.assertNotEqual(0, subprocess.run(["python3", str(helper), "verify", tmp], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode, database)
                subprocess.run(["python3", str(helper), "seed", tmp], check=True)
            for relative in ("auth.db", "access.db", "usage.db", "skills/n-minus-one/SKILL.md", "artifacts/n-minus-one/probe.txt", "snippets/n-minus-one/probe.txt"):
                target = Path(tmp) / relative
                saved = target.read_bytes()
                target.unlink()
                self.assertNotEqual(0, subprocess.run(["python3", str(helper), "verify", tmp], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode, relative)
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(saved)

    def test_durable_state_seed_secures_nested_directories(self) -> None:
        helper = ROOT / "scripts/ci/n-minus-one-durable-state.py"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with closing(sqlite3.connect(root / "auth.db")) as database, database:
                database.execute("CREATE TABLE registered_clients(client_id TEXT PRIMARY KEY, redirect_uris TEXT, created_at INTEGER)")
            directories = (root, root / "skills", root / "skills/n-minus-one",
                           root / "artifacts", root / "artifacts/n-minus-one",
                           root / "snippets", root / "snippets/n-minus-one")
            for directory in directories:
                directory.mkdir(parents=True, exist_ok=True)
                directory.chmod(0o777)
            result = subprocess.run([sys.executable, str(helper), "seed", tmp], capture_output=True, text=True)
            self.assertEqual(0, result.returncode, result.stderr)
            for directory in directories:
                self.assertEqual(0o700, directory.stat().st_mode & 0o777, str(directory))

    def test_durable_state_seeds_only_what_an_older_baseline_created(self) -> None:
        helper = ROOT / "scripts/ci/n-minus-one-durable-state.py"
        # v1.13.3 in bearer mode: no auth.db, no access.db, and an older usage schema.
        old_usage = "CREATE TABLE upstream_calls(id INTEGER PRIMARY KEY AUTOINCREMENT,ts_unix INTEGER NOT NULL,upstream_name TEXT NOT NULL,tool_name TEXT NOT NULL,actor TEXT NOT NULL DEFAULT 'unattributed',outcome TEXT NOT NULL,elapsed_ms INTEGER NOT NULL)"
        with tempfile.TemporaryDirectory() as tmp:
            with closing(sqlite3.connect(Path(tmp) / "usage.db")) as database, database:
                database.execute(old_usage)
            seed = subprocess.run([sys.executable, str(helper), "seed", tmp], text=True, capture_output=True, check=False)
            self.assertEqual(0, seed.returncode, seed.stderr)
            self.assertIn("not in N-1, not verified: auth.db", seed.stderr)
            self.assertIn("not in N-1, not verified: access.db", seed.stderr)
            manifest = json.loads((Path(tmp) / "n-minus-one-seeded.json").read_text())
            self.assertEqual(["usage.db"], manifest["seeded"])
            self.assertEqual(0, subprocess.run([sys.executable, str(helper), "verify", tmp], capture_output=True).returncode)
            # The usage store prunes rows older than its retention window, so
            # the seeded row must carry a current timestamp.
            with closing(sqlite3.connect(Path(tmp) / "usage.db")) as database, database:
                database.execute("DELETE FROM upstream_calls WHERE ts_unix < CAST(strftime('%s','now') AS INTEGER) - 86400")
            self.assertEqual(0, subprocess.run([sys.executable, str(helper), "verify", tmp], capture_output=True).returncode)
            # The candidate migrates usage.db in place; the seeded row must survive that.
            with closing(sqlite3.connect(Path(tmp) / "usage.db")) as database, database:
                database.execute("ALTER TABLE upstream_calls ADD COLUMN response_bytes INTEGER")
            self.assertEqual(0, subprocess.run([sys.executable, str(helper), "verify", tmp], capture_output=True).returncode)
            with closing(sqlite3.connect(Path(tmp) / "usage.db")) as database, database:
                database.execute("DELETE FROM upstream_calls")
            self.assertNotEqual(0, subprocess.run([sys.executable, str(helper), "verify", tmp], capture_output=True).returncode)
            (Path(tmp) / "n-minus-one-seeded.json").unlink()
            self.assertNotEqual(0, subprocess.run([sys.executable, str(helper), "verify", tmp], capture_output=True).returncode)
        with tempfile.TemporaryDirectory() as tmp:
            none = subprocess.run([sys.executable, str(helper), "seed", tmp], text=True, capture_output=True, check=False)
            self.assertNotEqual(0, none.returncode)
            self.assertIn("created none of the durable databases", none.stderr)
        with tempfile.TemporaryDirectory() as tmp:
            with closing(sqlite3.connect(Path(tmp) / "usage.db")) as database, database:
                database.execute(old_usage.replace("elapsed_ms INTEGER NOT NULL)", "elapsed_ms INTEGER NOT NULL,unknown_required TEXT NOT NULL)"))
            unknown = subprocess.run([sys.executable, str(helper), "seed", tmp], text=True, capture_output=True, check=False)
            self.assertNotEqual(0, unknown.returncode)
            self.assertIn("cannot seed usage.db/upstream_calls", unknown.stderr)

    def test_n_minus_one_adapters_preserve_final_authenticated_proof(self) -> None:
        self.assertFalse((ROOT / "scripts/ci/n-minus-one/compose").exists())
        macos = self.text("scripts/ci/n-minus-one/macos")
        seed = macos[macos.index("seed-state)"):macos.index("verify-previous)")]
        self.assertIn("service uninstall; seed_persisted_state; service install", seed)

    def test_recovery_capture_is_private_and_refuses_to_replace_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "labby"
            binary.write_text('#!/bin/sh\nset -eu\ntest -s "$LABBY_RECOVERY_KEY_PATH"\n'
                              'test "$LABBY_HOME" = "$EXPECTED_STATE"\n'
                              'printf "%s\\n" "$*" >> "$CALLS"\n')
            binary.chmod(0o755)
            recovery = root / "recovery"
            state = root / "state"
            state.mkdir()
            env = os.environ | {"EXPECTED_STATE": str(state), "CALLS": str(root / "calls")}
            helper = ROOT / "scripts/ci/n-minus-one-recovery.sh"
            args = ["bash", str(helper), "capture", str(binary), str(state), str(recovery)]
            first = subprocess.run(args, env=env, capture_output=True, text=True)
            self.assertEqual(0, first.returncode, first.stderr)
            key = recovery / "key"
            before = key.read_bytes()
            self.assertGreaterEqual(len(before), 32)
            self.assertEqual(0o600, key.stat().st_mode & 0o777)
            self.assertEqual(0o700, recovery.stat().st_mode & 0o777)
            repeat = subprocess.run(args, env=env, capture_output=True, text=True)
            self.assertNotEqual(0, repeat.returncode)
            self.assertEqual(before, key.read_bytes())
            restored = subprocess.run(["bash", str(helper), "restore", str(binary), str(state), str(recovery)],
                                      env=env, capture_output=True, text=True)
            self.assertEqual(0, restored.returncode, restored.stderr)
            self.assertEqual([f"state export --output {recovery}/bundle", f"state restore --bundle {recovery}/bundle --yes"],
                             (root / "calls").read_text().splitlines())

    def test_recovery_capture_repairs_inherited_write_bits(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            shims = root / "shims"
            shims.mkdir()
            dd = shims / "dd"
            dd.write_text(
                '#!/bin/sh\n/bin/dd "$@" || exit\n'
                'for arg in "$@"; do case "$arg" in of=*) chmod 0666 "${arg#of=}";; esac; done\n'
            )
            dd.chmod(0o755)
            binary = root / "labby"
            binary.write_text("#!/bin/sh\nexit 0\n")
            binary.chmod(0o755)
            state = root / "state"
            state.mkdir()
            recovery = root / "recovery"
            env = os.environ | {"PATH": f"{shims}:{os.environ['PATH']}"}
            helper = ROOT / "scripts/ci/n-minus-one-recovery.sh"
            capture = subprocess.run(
                ["bash", str(helper), "capture", str(binary), str(state), str(recovery)],
                env=env, capture_output=True, text=True,
            )
            self.assertEqual(0, capture.returncode, capture.stderr)
            self.assertEqual(0o700, recovery.stat().st_mode & 0o777)
            self.assertEqual(0o600, (recovery / "key").stat().st_mode & 0o777)

    @unittest.skipUnless(sys.platform == "linux", "requires Linux service-account execution")
    def test_service_recovery_uses_state_owner_and_private_accessible_candidate(self) -> None:
        import pwd
        # A root-run export on a service-owned installation is rejected by
        # InstallationPaths. Exercise real uid switching and filesystem access,
        # including a candidate that the service account cannot traverse.
        owner = pwd.getpwnam("nobody")
        sudo = [] if os.geteuid() == 0 else ["sudo", "-n"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            root.chmod(0o755)
            source = root / "runner-private"
            source.mkdir(mode=0o700)
            binary = source / "candidate"
            binary.write_text(
                '#!/usr/bin/python3\nimport os, pathlib, sys\n'
                'state = pathlib.Path(os.environ["LABBY_HOME"])\n'
                'key = pathlib.Path(os.environ["LABBY_RECOVERY_KEY_PATH"])\n'
                'assert os.geteuid() == state.stat().st_uid, "wrong recovery uid"\n'
                'assert key.stat().st_uid == os.geteuid(), "wrong key owner"\n'
                'assert len(key.read_bytes()) == 32\n'
                'assert key.stat().st_mode & 0o777 == 0o600\n'
                'assert pathlib.Path(sys.argv[0]).parent.stat().st_mode & 0o777 == 0o700\n'
                'if sys.argv[1:3] == ["state", "export"]:\n'
                '    pathlib.Path(sys.argv[4]).write_text(state.joinpath("config.toml").read_text())\n'
                'elif sys.argv[1:3] == ["state", "restore"]:\n'
                '    state.joinpath("config.toml").write_text(pathlib.Path(sys.argv[4]).read_text())\n'
                'else: sys.exit(64)\n'
            )
            binary.chmod(0o755)
            state = root / "state"
            state.mkdir(mode=0o700)
            (state / "config.toml").write_text("baseline-state\n")
            recovery = root / "recovery"
            helper = ROOT / "scripts/ci/n-minus-one-recovery.sh"
            args = ["bash", str(helper), "capture", str(binary), str(state), str(recovery), owner.pw_name]
            try:
                subprocess.run(sudo + ["chown", "-R", str(owner.pw_uid), str(state)], check=True)
                capture = subprocess.run(sudo + args, text=True, capture_output=True)
                self.assertEqual(0, capture.returncode, capture.stdout + capture.stderr)
                self.assertEqual(owner.pw_uid, recovery.stat().st_uid)
                self.assertEqual(0o700, recovery.stat().st_mode & 0o777)
                # Inspect the private artifacts only as their owner (also on CI,
                # where this test itself is an unprivileged runner user).
                inspect = sudo + ["runuser", "-u", owner.pw_name, "--"]
                self.assertEqual(str(owner.pw_uid), subprocess.check_output(
                    inspect + ["stat", "-c", "%u", str(recovery / "key")], text=True).strip())
                key_before = subprocess.check_output(inspect + ["sha256sum", str(recovery / "key")])
                repeat = subprocess.run(sudo + args, text=True, capture_output=True)
                self.assertNotEqual(0, repeat.returncode)
                self.assertEqual(key_before, subprocess.check_output(inspect + ["sha256sum", str(recovery / "key")]))
                subprocess.run(inspect + ["sh", "-c", 'printf "migrated-state\\n" > "$1/config.toml"', "fixture", str(state)], check=True)
                args[2] = "restore"
                restored = subprocess.run(sudo + args, text=True, capture_output=True)
                self.assertEqual(0, restored.returncode, restored.stdout + restored.stderr)
                self.assertEqual(b"baseline-state\n", subprocess.check_output(inspect + ["cat", str(state / "config.toml")]))
            finally:
                subprocess.run(sudo + ["chown", "-R", f"{os.getuid()}:{os.getgid()}", tmp], check=True)

    def test_macos_state_check_accepts_new_keys_but_rejects_changed_credentials(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp) / "labby-n-minus-one/macos"
            state = work / "home/.labby"
            state.mkdir(parents=True)
            (work / "bin").mkdir()
            binary = work / "bin/labby"
            binary.write_text('#!/bin/sh\necho "labby 2.1.2"\n')
            binary.chmod(0o755)
            mocks = Path(tmp) / "commands"
            mocks.mkdir()
            for name, body in {"uname": "echo Darwin", "launchctl": "exit 0"}.items():
                path = mocks / name
                path.write_text(f"#!/bin/sh\n{body}\n")
                path.chmod(0o755)
            (state / "config.toml").write_text("config_version = 1\n")
            with closing(sqlite3.connect(state / "usage.db")) as db:
                db.execute("CREATE TABLE upstream_calls(id INTEGER PRIMARY KEY, ts_unix INTEGER, upstream_name TEXT, tool_name TEXT, actor TEXT, outcome TEXT)")
            subprocess.run([sys.executable, str(ROOT / "scripts/ci/n-minus-one-durable-state.py"), "seed", str(state)],
                           check=True, capture_output=True)
            digest = hashlib.sha256((state / "config.toml").read_bytes()).hexdigest()
            (work / "persisted-state.sha256").write_text(f"{digest}  config.toml\n")
            env = os.environ | {"RUNNER_TEMP": tmp, "LABBY_CANDIDATE_VERSION": "v2.1.2", "PATH": f"{mocks}:{os.environ['PATH']}"}
            args = ["bash", str(ROOT / "scripts/ci/n-minus-one/macos"), "verify-candidate"]
            for token, expected in (("0" * 64, 0), ("1" * 64, 1)):
                with self.subTest(token_preserved=expected == 0):
                    (state / ".env").write_text(f"LABBY_AUTH_MODE=bearer\nLABBY_MCP_HTTP_TOKEN={token}\nLABBY_ACTOR_KEY_SECRET=fixture\n")
                    result = subprocess.run(args, env=env, capture_output=True, text=True)
                    self.assertEqual(expected, result.returncode, result.stdout + result.stderr)

    def test_post_rollback_requires_restart_and_authenticated_action(self) -> None:
        driver = (ROOT / "scripts/ci/qualify-n-minus-one.sh").read_text()
        self.assertIn("post_rollback_stages=(restart verify_rollback authenticated_action)", driver)

    def test_reconciliation_observation_failure_still_opens_incident(self) -> None:
        workflow = (ROOT / ".github/workflows/release-publish-reminder.yml").read_text()
        job = workflow[workflow.index("  reconcile:"):]
        self.assertIn("id: observe", job)
        self.assertIn("continue-on-error: true", job)
        self.assertIn("observation failed", job)
        self.assertIn("steps.observe.outcome == 'success'", job)

    def test_release_manifest_and_reconciler_cover_checksums_and_attestations(self) -> None:
        workflow = self.text(".github/workflows/release.yml")
        self.assertIn("lab-*.sha256", workflow)
        manifest = self.text("scripts/ci/create-release-manifest.py")
        self.assertIn('"auxiliary"', manifest)
        observer = self.text("scripts/ci/observe-release.py")
        self.assertIn("verify-release-provenance.sh", observer)
        reconciler = self.text("scripts/ci/reconcile-release.py")
        self.assertIn("attestation_errors", reconciler)

    def test_mcp_semantic_observation_can_converge_without_inventing_digest(self) -> None:
        observer = self.text("scripts/ci/observe-release.py")
        self.assertNotIn('"status": "semantic_only"', observer)
        self.assertIn("manifest_sha256", observer)
        reconciler = self.text("scripts/ci/reconcile-release.py")
        self.assertNotIn("semantic_only", reconciler)

    def test_reconciler_runs_immediately_after_release(self) -> None:
        reminder = self.text(".github/workflows/release-publish-reminder.yml")
        self.assertIn('workflows: ["Release", "release-please"]', reminder)

    def test_existing_auto_merge_is_paused_before_release_please_refreshes(self) -> None:
        workflow = self.text(".github/workflows/release-please.yml")
        pause = workflow.index("stabilize-release-pr:")
        release = workflow.index("  release-please:", pause)
        self.assertLess(pause, release)
        self.assertIn("needs: stabilize-release-pr", workflow[release:])
        self.assertIn("--disable-auto", workflow[pause:release])
        self.assertIn("auto_merge_pr", workflow[pause:release])

    def test_release_please_preserves_checks_when_main_has_not_advanced(self) -> None:
        workflow = yaml.safe_load(self.text(".github/workflows/release-please.yml"))
        jobs = workflow["jobs"]
        pause = jobs["stabilize-release-pr"]
        self.assertIn("skip_refresh", pause["outputs"])
        script = pause["steps"][0]["run"]
        self.assertIn("pulls/$number/commits?per_page=1", script)
        self.assertIn(".[0].parents[0].sha", script)
        self.assertIn("git/ref/heads/main", script)
        self.assertIn("$GITHUB_EVENT_NAME\" == workflow_run", script)
        self.assertIn("skip_refresh=true", script)
        for job in ("release-please", "sync-release-version"):
            self.assertIn("needs.stabilize-release-pr.outputs.skip_refresh != 'true'", jobs[job]["if"])

    def test_release_metadata_sync_repairs_partial_release_please_failure(self) -> None:
        workflow = self.text(".github/workflows/release-please.yml")
        sync = workflow[workflow.index("  sync-release-version:") :]
        self.assertIn("if: ${{ always() && !cancelled()", sync)
        self.assertNotIn("needs.release-please.outputs.prs_created == 'true'", sync)
        self.assertIn("gh pr list", sync)
        self.assertIn("Patch release metadata and regenerate Cargo.lock", sync)

    def test_release_metadata_sync_updates_every_manifest_on_every_version_bump(self) -> None:
        workflow = yaml.safe_load(self.text(".github/workflows/release-please.yml"))
        steps = workflow["jobs"]["sync-release-version"]["steps"]
        patch = next(step["run"] for step in steps if step.get("name", "").startswith("Patch release metadata"))
        self.assertIn('python3 scripts/ci/sync-release-version.py . "$new_version"', patch)
        helper = ROOT / "scripts/ci/sync-release-version.py"
        paths = ["Cargo.toml", "packages/labby-mcp/package.json", "server.json"]
        # The verification workspace pins labby-model at the exact release
        # version; the patch script refuses to run without that manifest.
        pinned = "tools/verification/hosts/labby/Cargo.toml"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            supporting = ["Cargo.lock", "tools/verification/Cargo.lock",
                          ".release-please-manifest.json", "apm.yml", "plugins/labby/apm.yml"]
            supporting += [str(path.relative_to(ROOT)) for path in (ROOT / "crates").glob("*/Cargo.toml")]
            for path in paths + supporting + [pinned, "scripts/sync-npm-release-version.py"]:
                target = root / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(self.text(path))
            for version in ["1.19.0", "1.20.0"]:
                subprocess.run([sys.executable, str(helper), str(root), version], text=True, cwd=root, check=True)
                for path in paths:
                    text = (root / path).read_text()
                    if path.endswith(".json"):
                        self.assertEqual(json.loads(text)["version"], version, path)
                    else:
                        self.assertIn(f'version = "{version}"', text, path)
                self.assertIn(f'labby-model = {{ version = "={version}"', (root / pinned).read_text(), pinned)
                first = {path: (root / path).read_bytes() for path in paths}
                subprocess.run([sys.executable, str(helper), str(root), version], text=True, cwd=root, check=True)
                self.assertEqual(first, {path: (root / path).read_bytes() for path in paths})
        self.assertNotIn("cargo update", patch)
        commit = next(step["run"] for step in steps if step.get("name") == "Commit and push if changed")
        staged = commit.split("paths=(", 1)[1].split(")", 1)[0].split()
        for path in paths:
            self.assertIn(path, staged)

    def test_preflight_version_extraction_tolerates_release_please_marker(self) -> None:
        # release-please can annotate a version line with a trailing
        # "# x-release-please-version" comment. Without the trailing ".*" the
        # sed leaves that comment glued to the captured version and every tag
        # fails the version check.
        workflow = self.text(".github/workflows/release.yml")
        extractions = [
            line.strip()
            for line in workflow.splitlines()
            if "sed -n" in line and 's/^version = "' in line
        ]
        self.assertEqual(1, len(extractions), extractions)
        for extraction in extractions:
            self.assertIn(r'\)".*/\1/p', extraction, extraction)
        # The published sed must return a bare version with and without the marker.
        with tempfile.TemporaryDirectory() as tmp:
            manifest = Path(tmp) / "Cargo.toml"
            for line, expected in (
                ('version = "1.21.0" # x-release-please-version', "1.21.0"),
                ('version = "2.0.0"', "2.0.0"),
            ):
                manifest.write_text(line + "\n", encoding="utf-8")
                result = subprocess.run(
                    ["sed", "-n", r's/^version = "\([^"]*\)".*/\1/p', str(manifest)],
                    text=True,
                    capture_output=True,
                    check=True,
                )
                self.assertEqual(expected, result.stdout.strip(), line)

    def test_version_sync_gate_passes_on_the_checkout(self) -> None:
        result = subprocess.run(["bash", "scripts/check-version-sync.sh"], cwd=ROOT,
                                text=True, capture_output=True, check=False)
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)

    def test_release_auto_merge_is_restored_only_for_verified_remote_head(self) -> None:
        workflow = self.text(".github/workflows/release-please.yml")
        sync = workflow[workflow.index("  sync-release-version:") :]
        verification = sync.index("Verify the remote release head and restore auto-merge")
        self.assertLess(sync.index("git push origin"), verification)
        self.assertIn("headRefOid", sync[verification:])
        self.assertIn("for attempt in {1..12}", sync[verification:])
        self.assertIn("sleep 5", sync[verification:])
        self.assertIn("did not converge after metadata sync", sync[verification:])
        self.assertIn('--match-head-commit "$observed"', sync[verification:])
        self.assertIn('"$RELEASE_PLEASE_RESULT" == success', sync[verification:])


if __name__ == "__main__":
    unittest.main()
