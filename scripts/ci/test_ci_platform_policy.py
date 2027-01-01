from pathlib import Path
import ast
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest

import yaml

from scripts.ci import check_workflow_policy as policy


ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"
WORKFLOW_DIR = ROOT / ".github" / "workflows"


class CiPlatformPolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.workflow = WORKFLOW.read_text(encoding="utf-8")

    def test_behavioral_recipe_collectors_provision_the_repository_task_runner(self) -> None:
        workflow = yaml.safe_load(self.workflow)
        for name in ("actionlint", "lifecycle-static-analysis"):
            with self.subTest(job=name):
                steps = workflow["jobs"][name]["steps"]
                collector = next(
                    i for i, step in enumerate(steps)
                    if "test_default_web_build.py" in step.get("run", "")
                    or "check-lifecycle-scripts.sh" in step.get("run", "")
                )
                provisions = [
                    step for step in steps[:collector]
                    if step.get("uses", "").startswith("jdx/mise-action@")
                    and "just" in step.get("with", {}).get("install_args", "").split()
                ]
                self.assertTrue(provisions, f"{name} runs real Justfile fixtures and needs pinned just")
                self.assertRegex((ROOT / ".mise.toml").read_text(), r'(?m)^just = "[0-9.]+"$')

    def test_no_workflow_has_a_windows_runner_or_manual_backdoor(self) -> None:
        for path in WORKFLOW_DIR.glob("*.y*ml"):
            with self.subTest(workflow=path.name):
                text = path.read_text(encoding="utf-8")
                workflow = yaml.load(text, Loader=yaml.BaseLoader)
                self.assertNotIn("run_windows", text)
                for name, job in (workflow.get("jobs") or {}).items():
                    self.assertNotIn("windows", str(job.get("runs-on", "")).lower(), name)
                    self.assertNotIn("windows", str(job.get("strategy", {}).get("matrix", {})).lower(), name)
                for name in ("test-windows", "windows-installer"):
                    self.assertNotIn(name, workflow.get("jobs", {}))

    def test_test_build_needs_only_the_export_while_frontend_checks_run(self) -> None:
        jobs = yaml.safe_load(self.workflow)["jobs"]
        self.assertEqual(jobs["frontend-assets"]["if"], jobs["frontend-checks"]["if"])
        action_path = "./.github/actions/build-gateway-admin"
        for job, phase in (("frontend-assets", "export"), ("frontend-checks", "checks")):
            self.assertEqual(jobs[job]["needs"], "changes")
            step = next(s for s in jobs[job]["steps"] if s.get("uses") == action_path)
            self.assertEqual(step["with"]["phase"], phase)
            if phase == "export":
                self.assertEqual(step["env"]["NEXT_BUILD_ID"],
                                 "${{ hashFiles('apps/web/**', 'docs/**/*.md', 'scripts/install.sh') }}")
        action = yaml.safe_load((ROOT / action_path / "action.yml").read_text())
        self.assertEqual(action["inputs"]["phase"]["default"], "all")
        commands = {s["run"]: s.get("if") for s in action["runs"]["steps"] if "run" in s}
        for command in ("pnpm run test:install-script", "pnpm run test:unit", "pnpm exec tsc --noEmit"):
            self.assertEqual(commands[command], "inputs.phase != 'export'")
        self.assertEqual(commands["pnpm exec next typegen"], "inputs.phase == 'checks'")
        self.assertEqual(commands["pnpm build"], "inputs.phase != 'checks' && steps.export.outputs.cache-hit != 'true'")
        restore = {s["id"]: s for s in action["runs"]["steps"] if s.get("uses", "").startswith("actions/cache/restore@")}
        self.assertIn("env.NEXT_BUILD_ID", restore["export"]["with"]["key"])
        self.assertIn("inputs.enable-cache == 'true'", restore["export"]["if"])
        self.assertNotIn("restore-keys", restore["export"]["with"])
        self.assertEqual(restore["turbo"]["with"]["path"], "apps/web/.next/cache")
        saves = [s for s in action["runs"]["steps"] if s.get("uses", "").startswith("actions/cache/save@")]
        self.assertCountEqual([s["with"]["path"] for s in saves], [s["with"]["path"] for s in restore.values()])
        for step in saves:
            self.assertIn("github.ref == 'refs/heads/main'", step["if"])
        cached = next(cmd for cmd in commands if "pnpm run postbuild" in cmd)
        self.assertIn("pnpm run prebuild", cached)
        self.assertEqual(commands[cached], "steps.export.outputs.cache-hit == 'true'")
        for build, consumer in (("test-build", "test"), ("libraries-test-build", "libraries-test"),
                                ("gateway-test-build", "gateway-slice-tests")):
            self.assertEqual(jobs[build]["steps"], jobs["test-build"]["steps"])
            needs = ["changes", "frontend-assets", "libraries-test-build"]
            if build == "libraries-test-build":
                self.assertCountEqual(jobs[build]["needs"], ["changes", "frontend-assets"])
            else:
                self.assertEqual(jobs[build]["needs"], "changes")
                needs.append(build)
            self.assertCountEqual(jobs[consumer]["needs"], needs)
        libraries = jobs["libraries-test-build"]
        self.assertEqual(libraries["strategy"]["matrix"]["suite"],
                         """${{ fromJSON(needs.changes.outputs.extended == 'true' && needs.changes.outputs.rust_compile == 'true' && '["labby","gateway"]' || '["labby"]') }}""")
        download = next(s for s in libraries["steps"] if s.get("uses", "").startswith("actions/download-artifact@"))
        self.assertEqual(download["if"], "matrix.archive != 'integration'")
        self.assertEqual(download["with"], {"name": "gateway-admin-out", "path": "apps/web/out"})

    def test_nextest_install_matches_the_repository_pin(self) -> None:
        version = re.search(r'"cargo:cargo-nextest" = "([^"]+)"', (ROOT / ".mise.toml").read_text())[1]
        jobs = yaml.safe_load(self.workflow)["jobs"]
        for job in ("test-build", "gateway-slice-tests", "test", "mcp-conformance", "verification"):
            tools = [s.get("with", {}).get("tool") for s in jobs[job]["steps"]
                     if s.get("uses", "").startswith("taiki-e/install-action@")]
            self.assertIn(f"cargo-nextest@{version}", tools, job)

    def test_macos_installer_runs_each_contract_once(self) -> None:
        job = yaml.safe_load(self.workflow)["jobs"]["macos-installer"]
        suites = job["strategy"]["matrix"]["suite"]
        self.assertCountEqual(suites, ["updater", "recovery", "installer"])
        for command, suite in (("self_update::tests", "updater"), ("gateway_auto_reconnect", "recovery"),
                               ("scripts/tests/installers.sh", "installer"),
                               ("scripts/tests/release-attestation-bundles.sh", "installer"),
                               ("scripts/tests/test_npm_release_version.py", "installer")):
            steps = [step for step in job["steps"] if command in step.get("run", "")]
            self.assertEqual([step.get("if") for step in steps], [f"matrix.suite == '{suite}'"])
            if suite == "recovery":
                self.assertIn("-- --test-threads=1", steps[0]["run"])

    def test_heavy_rust_caches_have_one_main_only_writer(self) -> None:
        action = yaml.safe_load((ROOT / ".github/actions/setup-rust-kache/action.yml").read_text())
        rust_cache = next(s for s in action["runs"]["steps"] if s.get("uses", "").startswith("Swatinem/rust-cache@"))
        self.assertEqual("${{ github.ref == 'refs/heads/main' && inputs.save-cache == 'true' }}", rust_cache["with"]["save-if"])
        self.assertEqual("${{ inputs.cache-key }}", rust_cache["with"]["shared-key"])
        jobs = yaml.safe_load(self.workflow)["jobs"]
        setup = {
            name: next(s for s in jobs[name]["steps"] if s.get("uses") == "./.github/actions/setup-rust-kache")["with"]
            for name in ("test-build", "clippy", "doctests", "rustdoc",
                         "mcp-regressions", "mcp-conformance")
        }
        for reader in ("doctests", "mcp-regressions", "mcp-conformance"):
            self.assertEqual(setup[reader], {"cache-key": "labby-test-build", "save-cache": "false"})
        self.assertEqual(setup["test-build"]["save-cache"], "${{ matrix.suite == 'labby' && matrix.archive == 'integration' }}")
        self.assertEqual(setup["test-build"]["cache-key"], "labby-test-build")
        keys = {"labby-test-build", setup["clippy"]["cache-key"], setup["rustdoc"]["cache-key"]}
        self.assertEqual(len(keys), 3)

    def test_kache_uses_anonymous_minio_for_same_repo_prs_only(self) -> None:
        jobs = yaml.safe_load(self.workflow)["jobs"]
        steps = jobs["test-build"]["steps"]
        remote = next(s for s in steps if s.get("id") == "minio")
        kache = next(s for s in steps if s.get("uses", "").startswith("kunobi-ninja/kache-action@"))
        inputs = kache["with"]
        for job in ("macos-installer", "test-build", "gateway-test-build", "libraries-test-build"):
            environment = jobs[job]["environment"]
            self.assertFalse(environment["deployment"])
            self.assertEqual(environment["name"], "${{ github.event_name == 'push' && github.ref == 'refs/heads/main' && matrix.suite != 'installer' && 'labby-kache-main' || 'labby-kache-read' }}")
            self.assertIn(remote, jobs[job]["steps"])
            self.assertIn(kache, jobs[job]["steps"])
        mcp = jobs["mcp-conformance"]
        self.assertEqual(mcp["environment"], {"name": "labby-kache-read", "deployment": False})
        self.assertIn(remote, mcp["steps"])
        self.assertIn(kache, mcp["steps"])
        self.assertEqual(mcp["strategy"]["matrix"]["include"],
                         [{"lane": "protocol", "archive": "integration",
                           "suite": "${{ github.event_name == 'pull_request' && 'labby' || '' }}"}])
        self.assertEqual(inputs["manifest-key"], "${{ matrix.suite }}-${{ matrix.archive }}")
        self.assertLess(steps.index(remote), steps.index(kache))
        self.assertIn("anonymous = true", remote["run"])
        self.assertIn("KACHE_CONFIG=", remote["run"])
        self.assertIn("check-cache-boundary.py", remote["run"])
        self.assertEqual(inputs["s3-bucket"], "${{ steps.minio.outputs.bucket }}")
        self.assertEqual(inputs["s3-endpoint"], "${{ steps.minio.outputs.endpoint }}")
        # The post action inherits step env again when saving manifests.
        self.assertEqual(kache["env"]["KACHE_S3_BUCKET"], inputs["s3-bucket"])
        self.assertEqual(kache["env"]["KACHE_S3_ENDPOINT"], inputs["s3-endpoint"])
        self.assertEqual(inputs["github-cache"], "true")
        self.assertIn("labby-gateway", inputs["cache-key-prefix"])
        self.assertIn("labby-libraries", inputs["cache-key-prefix"])
        arm = yaml.safe_load((WORKFLOW_DIR / "arm64-package-smoke.yml").read_text())["jobs"]["package-smoke"]
        self.assertFalse(arm["environment"]["deployment"])
        self.assertEqual(arm["environment"]["name"],
                         "${{ (github.event_name == 'push' || github.event_name == 'schedule') && github.ref == 'refs/heads/main' && 'labby-kache-main' || 'labby-kache-read' }}")
        arm_remote = next(s for s in arm["steps"] if s.get("id") == "minio")
        arm_cache = next(s for s in arm["steps"] if s.get("uses") == kache["uses"])
        self.assertEqual(arm["env"]["KACHE_S3_BUCKET"], remote["env"]["KACHE_S3_BUCKET"])
        self.assertEqual(arm["env"]["KACHE_S3_PREFIX"], remote["env"]["KACHE_S3_PREFIX"])
        self.assertIn("anonymous = true", arm_remote["run"])
        self.assertIn("check-cache-boundary.py", arm_remote["run"])
        # Only the ARM64 smoke also writes from its nightly run on main.
        self.assertIn("--allow-nightly", arm_remote["run"])
        self.assertNotIn("--allow-nightly", self.workflow)
        self.assertEqual(arm_cache["with"]["version"], inputs["version"])
        for key, secret in (("s3-access-key-id", "ID"), ("s3-secret-access-key", "SECRET")):
            self.assertEqual(arm_cache["with"][key],
                             "${{ (github.event_name == 'push' || github.event_name == 'schedule') && github.ref == 'refs/heads/main' "
                             f"&& secrets.LABBY_CACHE_WRITER_{secret} || '' }}}}")
        self.assertEqual(arm_cache["with"]["manifest-key"], "arm64-package-release")
        self.assertEqual(arm_cache["with"]["cache-executables"], "true")
        manual = {"github.event_name": "workflow_dispatch", "github.ref": "refs/heads/main"}
        self.assertFalse(evaluate_condition(arm_cache["with"]["save-cache"], manual))
        for event, head, ref, minio in (
            ("pull_request", "acme/labby", "refs/pull/1/merge", True),
            ("pull_request", "fork/labby", "refs/pull/2/merge", False),
            ("push", "", "refs/heads/main", True),
            ("schedule", "", "refs/heads/main", False),
            ("workflow_dispatch", "", "refs/heads/topic", False),
        ):
            context = {"github.event_name": event, "github.repository": "acme/labby",
                       "github.event.pull_request.head.repo.full_name": head, "github.ref": ref}
            arm_writes = event in ("push", "schedule")
            self.assertEqual(evaluate_condition(arm_remote["if"], context), minio or arm_writes)
            self.assertEqual(evaluate_condition(arm_cache["if"], context), minio or arm_writes)
            self.assertEqual(evaluate_condition(arm_cache["with"]["save-cache"], context), arm_writes)
            for key in ("s3-access-key-id", "s3-secret-access-key"):
                self.assertIn("github.event_name == 'push' && github.ref == 'refs/heads/main' && secrets.LABBY_CACHE_WRITER_", inputs[key])
            for lane in mcp["strategy"]["matrix"]["lane"]:
                read = lane == "protocol" and event == "pull_request" and minio
                suite = "labby" if lane == "protocol" and event == "pull_request" else ""
                values = {**context, "matrix.suite": suite, "matrix.archive": "integration",
                          "steps.minio.outputs.bucket": "labby-ci-kache" if read else ""}
                self.assertEqual(evaluate_condition(remote["if"], values), read)
                self.assertEqual(evaluate_condition(kache["if"], values), read)
                self.assertFalse(read and evaluate_condition(inputs["save-cache"], values))
            for suite, archive in (("labby", "labby"), ("labby", "integration"), ("labby", "libraries"),
                                   ("gateway", "labby"), ("gateway", "integration"),
                                   ("updater", "macos"), ("recovery", "macos"), ("installer", "macos")):
                use_minio = minio and suite != "installer"
                context.update({"matrix.suite": suite, "matrix.archive": archive,
                                "steps.minio.outputs.bucket": "labby-ci-kache" if use_minio else ""})
                self.assertEqual(evaluate_condition(remote["if"], context), use_minio)
                enabled = evaluate_condition(kache["if"], context)
                self.assertEqual(enabled, use_minio or suite == "gateway" or archive == "libraries")
                saves = enabled and evaluate_condition(inputs["save-cache"], context)
                self.assertEqual(saves, (event == "push" and suite != "installer") or (event == "schedule" and (suite, archive) in
                                 {("gateway", "integration"), ("labby", "libraries")}))

    def test_cleanup_only_deletes_closed_pr_merge_ref_caches(self) -> None:
        workflow = yaml.load((WORKFLOW_DIR / "cleanup-pr-cache.yml").read_text(), Loader=yaml.BaseLoader)
        self.assertEqual(workflow["on"], {"pull_request_target": {"types": ["closed"]}})
        self.assertEqual(workflow["permissions"], {"actions": "write"})
        [step] = workflow["jobs"]["cleanup"]["steps"]
        self.assertNotIn("uses", step)
        self.assertEqual(step["env"]["PR_NUMBER"], "${{ github.event.pull_request.number }}")
        self.assertIn('--ref "refs/pull/$PR_NUMBER/merge"', step["run"])

    def test_labby_library_shards_receive_the_matching_code_mode_runner(self) -> None:
        jobs = yaml.safe_load(self.workflow)["jobs"]
        upload = next(s for s in jobs["test-build"]["steps"] if s.get("with", {}).get("name") == "${{ matrix.suite }}-test-cli")
        self.assertEqual(upload["if"], "matrix.archive == 'integration'")
        self.assertEqual(upload["with"]["path"], "target/debug/labby")
        for job, suite in (("gateway-slice-tests", "gateway"), ("test", "labby")):
            self.assertIn("gateway-test-build" if suite == "gateway" else "test-build", jobs[job]["needs"])
            steps = jobs[job]["steps"]
            self.assertTrue(any(s.get("with", {}).get("name", "").startswith(f"nextest-archive-{suite}-") for s in steps))
            download = next(s for s in steps if s.get("with", {}).get("name") == f"{suite}-test-cli")
            self.assertEqual(download["with"]["path"], "target/debug")
            chmod = next(s for s in steps if s.get("run") == "chmod 755 target/debug/labby")
            for step in (download, chmod):
                self.assertEqual(step["if"], "startsWith(matrix.shard, 'unit-')")
            self.assertLess(steps.index(download), steps.index(chmod))
            self.assertFalse(any(re.search(r"cargo (build|test)", s.get("run", "")) for s in steps))

        steps = jobs["test"]["steps"]
        chmod = next(s for s in steps if s.get("run") == "chmod 755 target/debug/labby")
        tools = next(s for s in steps if s.get("run") == "scripts/ci/run-test-shard.sh route-tools archive")
        self.assertEqual(tools["if"], "matrix.shard == 'unit-2' && needs.changes.outputs.extended == 'true'")
        self.assertLess(steps.index(chmod), steps.index(tools))

    def test_lifecycle_analysis_keeps_shell_checks_without_powershell(self) -> None:
        steps = yaml.safe_load(self.workflow)["jobs"]["lifecycle-static-analysis"]["steps"]
        self.assertTrue(any(step.get("run") == "scripts/ci/check-lifecycle-scripts.sh" for step in steps))
        for step in steps:
            self.assertNotEqual("pwsh", step.get("shell"))
            self.assertNotIn("Pester", step.get("run", ""))
            self.assertNotIn("PSScriptAnalyzer", step.get("run", ""))

    def test_self_hosted_runner_is_only_used_by_the_exact_manual_acceptance(self) -> None:
        # Every product, release, and gate job is GitHub-hosted. The self-hosted
        # fleet is privileged (DinD on an Unraid host), so only the reviewed
        # fixed probe may target it.
        for path in WORKFLOW_DIR.glob("*.y*ml"):
            text = path.read_text(encoding="utf-8")
            if path.name == policy.FARM_ACCEPTANCE_FILE:
                self.assertEqual(policy.farm_acceptance_errors(path, yaml.load(text, Loader=yaml.BaseLoader)), [])
                continue
            workflow = yaml.safe_load(text)
            for name, job in (workflow.get("jobs") or {}).items():
                runner = job.get("runs-on")
                labels = runner if isinstance(runner, list) else [runner]
                self.assertFalse(
                    any(str(label).startswith("ci-pool-") or label == "self-hosted" for label in labels),
                    f"{path.name}:{name} may not use the self-hosted fleet",
                )

    def test_ci_gate_waits_for_required_suites_but_not_advisory_jobs(self) -> None:
        gate = yaml.safe_load(self.workflow)["jobs"]["ci-gate"]["needs"]
        for job in ("rust-coverage", "live-e2e-core"):
            self.assertNotIn(job, yaml.safe_load(self.workflow)["jobs"], f"{job} must run independently of CI")
            self.assertNotIn(job, gate, f"{job} remains advisory")
        for job in ("test", "feature-slices", "clippy"):
            self.assertIn(job, gate)


class MergePathFailureReportTests(unittest.TestCase):
    """Suites pull requests skip must not fail silently on main or schedule."""

    def setUp(self) -> None:
        self.workflow = yaml.load(
            (WORKFLOW_DIR / "merge-path-failures.yml").read_text(encoding="utf-8"),
            Loader=yaml.BaseLoader,
        )

    def test_watches_every_merge_path_workflow_by_its_real_name(self) -> None:
        trigger = self.workflow["on"]["workflow_run"]
        self.assertEqual(trigger["types"], ["completed"])
        self.assertEqual(trigger["branches"], ["main"])
        names = {
            yaml.load(path.read_text(encoding="utf-8"), Loader=yaml.BaseLoader)["name"]
            for path in WORKFLOW_DIR.glob("*.y*ml")
        }
        for watched in ("CI", "Live E2E", "Rust coverage", "Native Linux ARM64 package smoke", "CodeQL", "MCP upstream drift"):
            with self.subTest(workflow=watched):
                self.assertIn(watched, trigger["workflows"])
                self.assertIn(watched, names, "a renamed workflow would silently stop being watched")
        self.assertEqual(set(trigger["workflows"]) - names, set())

    def test_reports_only_push_and_schedule_outcomes_without_checkout(self) -> None:
        self.assertEqual(self.workflow["permissions"], {"actions": "read", "issues": "write"})
        job = self.workflow["jobs"]["report"]
        condition = job["if"]
        self.assertIn('["push", "schedule"]', condition)
        self.assertIn('["success", "failure", "timed_out"]', condition)
        uses = [step.get("uses", "") for step in job["steps"]]
        self.assertFalse(any(use.startswith("actions/checkout@") for use in uses))
        script = job["steps"][0]["with"]["script"]
        self.assertIn("state: 'closed'", script, "a recovered run must close the issue")
        self.assertIn("merge-path-failure:${run.workflow_id}", script)


class AlertIssueOwnerTests(unittest.TestCase):
    """Automated alerts update and close only issues github-actions[bot] opened.

    Each selector is executed as shipped, against a stubbed GitHub API. The
    REST API reports issues opened with GITHUB_TOKEN as `github-actions[bot]`.
    """

    MERGE_PATH_MARKER = "<!-- merge-path-failure:7 -->"
    SELECTORS = {
        "merge-path-failures.yml": {"title": "Main-branch failure: CI", "body": MERGE_PATH_MARKER},
        "release-publish-reminder.yml": {"title": "Draft release is waiting to be published"},
        "mcp-upstream-drift.yml": {"title": "MCP upstream drift requires Labby updates"},
        "manage-release-incident.sh": {"title": "Release publication is incomplete"},
    }
    RUN_SCRIPT = """
const fixture = JSON.parse(process.argv[1]);
const writes = [];
const write = (kind) => async (args) => {
  writes.push([kind, args.issue_number ?? null]);
  return { data: { number: 99 } };
};
const issues = {
  listForRepo: async () => ({ data: fixture.issues }),
  create: write('create'), update: write('update'), createComment: write('comment'),
  addAssignees: async () => ({}),
};
const repos = { listReleases: async () => ({ data: fixture.releases }) };
const actions = { listJobsForWorkflowRun: async () => ({ data: [] }) };
const github = {
  rest: { issues, repos, actions },
  paginate: async (call, args) => (await call(args)).data,
};
const context = {
  repo: { owner: 'acme', repo: 'labby' }, serverUrl: 'https://github.test', workflow: 'w', runId: 1,
  payload: { workflow_run: {
    id: 1, workflow_id: 7, name: 'CI', event: 'push', run_number: 1,
    html_url: 'https://github.test/run', head_sha: '0123456789abcdef', conclusion: fixture.conclusion,
  } },
};
const core = { info() {}, notice() {} };
const AsyncFunction = Object.getPrototypeOf(async () => {}).constructor;
new AsyncFunction('github', 'context', 'core', 'require', fixture.script)(github, context, core, require)
  .then(() => console.log(JSON.stringify(writes)))
  .catch((error) => { console.error(error); process.exit(1); });
"""

    def writes(self, selector: str, issues: list[dict], *, failing: bool) -> list[list]:
        """Run one selector and return its issue writes as [kind, issue number]."""
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            env = dict(os.environ)
            if selector.endswith(".sh"):
                (work / "reconciliation.json").write_text("{}", encoding="utf-8")
                gh = work / "gh"
                gh.write_text(
                    '#!/bin/sh\nif [ "$2" = --paginate ]; then printf "%s" "$ISSUES"; '
                    'else echo "$3 $4" >>"$CALLS"; fi\n',
                    encoding="utf-8",
                )
                gh.chmod(0o755)
                calls = work / "calls"
                calls.touch()
                env |= {
                    "PATH": f"{work}:{env['PATH']}", "ISSUES": json.dumps(issues), "CALLS": str(calls),
                    "GITHUB_REPOSITORY": "acme/labby", "GITHUB_SERVER_URL": "https://github.test",
                    "GITHUB_RUN_ID": "1",
                }
                command = ["bash", str(ROOT / "scripts/ci" / selector), "false" if failing else "true"]
            else:
                (work / "target").mkdir()
                (work / "target/mcp-upstream-drift.md").write_text("drift", encoding="utf-8")
                changes = {"core": {"fingerprint": "f", "summary": "s"}} if failing else {}
                (work / "target/mcp-upstream-drift.json").write_text(
                    json.dumps({"changes": changes, "errors": []}), encoding="utf-8")
                workflow = yaml.safe_load((WORKFLOW_DIR / selector).read_text(encoding="utf-8"))
                script = next(
                    step["with"]["script"] for job in workflow["jobs"].values() for step in job["steps"]
                    if "listForRepo" in step.get("with", {}).get("script", "")
                )
                draft = {"id": 1, "draft": True, "tag_name": "v1", "created_at": "2026-01-01T00:00:00Z", "assets": []}
                fixture = {
                    "script": script, "issues": issues, "releases": [draft] if failing else [],
                    "conclusion": "failure" if failing else "success",
                }
                command = ["node", "-e", self.RUN_SCRIPT, json.dumps(fixture)]
            result = subprocess.run(command, cwd=work, env=env, capture_output=True, text=True, check=False)
            self.assertEqual(0, result.returncode, result.stderr)
            if not selector.endswith(".sh"):
                return json.loads(result.stdout)
            writes = []
            for line in calls.read_text(encoding="utf-8").splitlines():
                method, path = line.split()
                number = re.search(r"/issues/(\d+)", path)
                kind = "comment" if path.endswith("/comments") else "update" if method == "PATCH" else "create"
                writes.append([kind, int(number[1]) if number else None])
            return writes

    def issues_by_others(self, selector: str) -> list[dict]:
        alert = {"body": None} | self.SELECTORS[selector]
        bot = {"login": "github-actions[bot]", "type": "Bot"}
        return [
            alert | {"number": 1, "user": {"login": "someone", "type": "User"}},
            alert | {"number": 2, "user": {"login": "github-actions", "type": "User"}},
            alert | {"number": 3, "user": {"login": "another-app[bot]", "type": "Bot"}},
            alert | {"number": 4, "user": None},
            alert | {"number": 5, "user": bot, "pull_request": {}},
            {"number": 6, "title": "Unrelated", "body": None, "user": bot},
        ]

    def test_issue_opened_by_anyone_else_is_never_the_alert(self) -> None:
        for selector in self.SELECTORS:
            with self.subTest(selector=selector):
                others = self.issues_by_others(selector)
                self.assertEqual([["create", None]], self.writes(selector, others, failing=True))
                self.assertEqual([], self.writes(selector, others, failing=False))

    def test_alert_opened_by_the_workflow_token_is_reused_and_closed(self) -> None:
        for selector, alert in self.SELECTORS.items():
            with self.subTest(selector=selector):
                own = alert | {"number": 17, "user": {"login": "github-actions[bot]", "type": "Bot"}}
                issues = [*self.issues_by_others(selector), own]
                kinds = {
                    "merge-path-failures.yml": ["comment"],
                    "mcp-upstream-drift.yml": ["comment", "update"],
                }.get(selector, ["update"])
                self.assertEqual([[kind, 17] for kind in kinds], self.writes(selector, issues, failing=True))
                self.assertEqual(
                    [["comment", 17], ["update", 17]], self.writes(selector, issues, failing=False)
                )

    def test_every_open_issue_selector_is_covered(self) -> None:
        sources = [*WORKFLOW_DIR.glob("*.y*ml"), *(ROOT / "scripts").rglob("*.sh")]
        listing = re.compile(r"issues\.listForRepo|/issues\?|gh issue list|search\.issues")
        found = {path.name for path in sources if listing.search(path.read_text(encoding="utf-8"))}
        self.assertEqual(set(self.SELECTORS), found)


def evaluate_condition(expression: str | None, context: dict) -> bool:
    """Evaluate the comparison/boolean subset used by the routed product jobs."""
    if expression is None:
        return True
    source = expression.strip().removeprefix("${{").removesuffix("}}").strip()
    source = source.replace("!cancelled()", "false" if context.get("cancelled") else "true")
    token = re.compile(r"'[^']*'|[A-Za-z_][A-Za-z0-9_.-]*|&&|\|\||==|!=|[()]")
    converted = []
    cursor = 0
    for match in token.finditer(source):
        if source[cursor:match.start()].strip():
            raise ValueError(f"unsupported job condition: {source}")
        value = match.group()
        if value in ("&&", "||"):
            converted.append("and" if value == "&&" else "or")
        elif value in ("true", "false"):
            converted.append(str(value == "true"))
        elif value[0].isalpha():
            converted.append(repr(context.get(value, "")))
        else:
            converted.append(value)
        cursor = match.end()
    if source[cursor:].strip():
        raise ValueError(f"unsupported job condition: {source}")
    tree = ast.parse(" ".join(converted), mode="eval")
    allowed = (ast.Expression, ast.BoolOp, ast.Compare, ast.Constant, ast.And, ast.Or, ast.Eq, ast.NotEq)
    if any(not isinstance(node, allowed) for node in ast.walk(tree)):
        raise ValueError("unsupported expression node")
    return bool(eval(compile(tree, "<workflow condition>", "eval"), {"__builtins__": {}}, {}))


class ProductRoutingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.jobs = yaml.safe_load(WORKFLOW.read_text())["jobs"]

    def context(self, event: str, fork: bool, files: list[str]) -> dict:
        from scripts.ci.changed_paths import classify
        output = classify(event, files)
        context = {
            "github.event_name": event,
            "github.repository": "acme/labby",
            "github.event.pull_request.head.repo.full_name": "contributor/labby" if fork else "acme/labby",
        }
        context.update({"needs.changes.outputs." + key: str(value).lower() for key, value in output.items()})
        return context

    def run_aggregate(self, context: dict, **results: str) -> subprocess.CompletedProcess:
        gate = self.jobs["ci-gate"]
        context = {**context, **{"needs." + job + ".result": results.get(job, "success") for job in gate["needs"]}}
        step = next(step for step in gate["steps"] if step["name"] == "verify required jobs passed or were intentionally skipped")
        interpolate = lambda text: re.sub(r"\$\{\{\s*([^{}]+?)\s*\}\}", lambda match: str(context.get(match[1].strip(), "")), text)
        return subprocess.run(
            ["bash", "-c", interpolate(step["run"])],
            env={**os.environ, **{key: interpolate(value) for key, value in step.get("env", {}).items()}},
            text=True, capture_output=True, timeout=10, check=False,
        )

    def test_fork_product_routing_has_a_classifier_and_test_lane(self) -> None:
        for files, expected in [(["crates/labby-gateway/src/gateway/dispatch.rs"], "test"), (["apps/web/app/(admin)/gateway/page.tsx"], "gateway-admin-browser")]:
            with self.subTest(files=files):
                context = self.context("pull_request", True, files)
                self.assertTrue(evaluate_condition(self.jobs["changes"].get("if"), context))
                self.assertTrue(evaluate_condition(self.jobs[expected].get("if"), context))
                result = self.run_aggregate(context, **{expected: "skipped"})
                self.assertNotEqual(0, result.returncode, result.stdout + result.stderr)

    def test_classifier_skip_fails_even_on_a_fork(self) -> None:
        result = self.run_aggregate(self.context("pull_request", True, ["README.md"]), changes="skipped")
        self.assertNotEqual(0, result.returncode, result.stdout + result.stderr)

    def test_unrouted_product_skip_is_intentional(self) -> None:
        context = self.context("pull_request", False, ["docs/services/ACCESS.md"])
        result = self.run_aggregate(context, test="skipped")
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)

    def test_routed_frontend_and_archive_jobs_must_succeed(self) -> None:
        context = self.context("pull_request", False, ["crates/labby/src/lib.rs"])
        for name in ("frontend-assets", "frontend-checks", "test-build", "test", "libraries-test-build", "libraries-test"):
            self.assertTrue(evaluate_condition(self.jobs[name]["if"], context))
            for result in ("failure", "skipped", "cancelled"):
                self.assertNotEqual(self.run_aggregate(context, **{name: result}).returncode, 0, (name, result))

    def test_docs_runs_the_ci_contract_only_without_workspace_tests(self) -> None:
        docs = self.jobs["docs-check"]
        contract = next(step for step in docs["steps"] if "--test ci_changed_paths" in step.get("run", ""))
        download = next(s for s in docs["steps"] if s.get("with", {}).get("name") == "labby-test-cli")
        self.assertIn("test-build", docs["needs"])
        self.assertIn("!cancelled()", docs["if"])
        self.assertIn("just --set docs_cli target/debug/labby docs-check", docs["steps"][-1]["run"])
        for path in ("docs/services/ACCESS.md", "crates/labby/src/lib.rs"):
            context = self.context("pull_request", False, [path])
            self.assertTrue(evaluate_condition(docs["if"], context))
            self.assertFalse(evaluate_condition(docs["if"], dict(context, cancelled=True)))
            workspace = evaluate_condition(self.jobs["test"]["if"], context)
            self.assertEqual(evaluate_condition(contract["if"], context), not workspace)
            self.assertEqual(evaluate_condition(download["if"], context), workspace)
            self.assertNotEqual(self.run_aggregate(context, **{"docs-check": "skipped"}).returncode, 0)

    def test_gateway_archive_and_gate_follow_extended_rust_routing(self) -> None:
        condition = self.jobs["gateway-test-build"]["if"]
        for path in ("crates/labby/src/lib.rs", ".github/workflows/ci.yml", "docs/services/ACCESS.md"):
            context = self.context("pull_request", False, [path])
            routed = evaluate_condition(self.jobs["gateway-slice-tests"]["if"], context)
            self.assertEqual(evaluate_condition(condition, context), routed)
            for job in ("gateway-test-build", "gateway-slice-tests"):
                result = self.run_aggregate(context, **{job: "skipped"})
                self.assertEqual(result.returncode != 0, routed)

    def test_code_mode_smoke_requires_the_test_cli(self) -> None:
        smoke = self.jobs["codemode-runner-smoke"]
        self.assertEqual(smoke["needs"], "changes")
        build = self.jobs["test-build"]
        sandbox = next(s for s in build["steps"] if "target/debug/labby --json code run" in s.get("run", ""))
        for path in ("crates/labby-codemode/src/lib.rs", ".github/workflows/ci.yml"):
            context = self.context("pull_request", False, [path])
            self.assertTrue(evaluate_condition(smoke["if"], context))
            self.assertTrue(evaluate_condition(build["if"], context))
            for suite in ("labby", "gateway"):
                for archive in ("labby", "libraries", "integration"):
                    context.update({"matrix.suite": suite, "matrix.archive": archive})
                    self.assertEqual(evaluate_condition(sandbox["if"], context), (suite, archive) == ("labby", "integration"))
            self.assertNotEqual(self.run_aggregate(context, **{"codemode-runner-smoke": "skipped"}).returncode, 0)

    def test_files_copied_into_the_npm_package_collect_its_check(self) -> None:
        from scripts.ci.changed_paths import classify

        # check-package.js compares these repository files with the package, copies included.
        shipped = ["README.md", "LICENSE", "LICENSE-MIT", "LICENSE.txt", "licence.md", "server.json", "packages/labby-mcp/README.md"]
        for event in ("pull_request", "push"):
            for path in shipped:
                with self.subTest(event=event, path=path):
                    self.assertTrue(classify(event, [path])["npm"])
        # Same names elsewhere are not copied, and prose keeps its light routing.
        for path in ("docs/README.md", "plugins/labby/LICENSE", "LICENSES/MIT.txt", "README.md.bak", "CHANGELOG.md"):
            with self.subTest(path=path):
                self.assertFalse(classify("pull_request", [path])["npm"])
        for path in ("README.md", "LICENSE"):
            for key in ("rust_compile", "web", "release", "workflow"):
                self.assertFalse(classify("pull_request", [path])[key], f"{path} {key}")
        steps = self.jobs["npm-launcher"]["steps"]
        self.assertTrue(any("npm run check --prefix packages/labby-mcp" in step.get("run", "") for step in steps))
        for path in ("README.md", "LICENSE"):
            context = self.context("pull_request", False, [path])
            self.assertTrue(evaluate_condition(self.jobs["npm-launcher"]["if"], context), path)
            for outcome in ("failure", "cancelled"):
                gate = self.run_aggregate(context, **{"npm-launcher": outcome})
                self.assertNotEqual(0, gate.returncode, f"{path} {outcome}")
                self.assertIn(f"npm-launcher concluded {outcome}", gate.stderr)
            passed = self.run_aggregate(context)
            self.assertEqual(0, passed.returncode, passed.stdout + passed.stderr)

    def test_identity_reader_changes_collect_the_real_python_suite(self) -> None:
        command = "python3 crates/labby/tests/fixtures/snippets/worktree-identity.test.py"
        steps = self.jobs["docs-check"]["steps"]
        collectors = [step for step in steps if command in step.get("run", "")]
        self.assertEqual(len(collectors), 1, "collect the real reader, beyond mocked snippet fixtures")
        self.assertEqual(collectors[0]["run"].strip(), command, "preserve the suite's exit status")
        for path in (
            "crates/labby/tests/fixtures/snippets/worktree-identity.py",
            "crates/labby/tests/fixtures/snippets/worktree-identity-reader.py",
            "crates/labby/tests/fixtures/snippets/worktree-identity.test.py",
        ):
            with self.subTest(path=path):
                context = self.context("pull_request", False, [path])
                self.assertTrue(evaluate_condition(self.jobs["docs-check"].get("if"), context))

    def test_identity_reader_qualification_failure_blocks_the_required_gate(self) -> None:
        context = self.context("pull_request", False, ["crates/labby/tests/fixtures/snippets/worktree-identity.py"])
        failed = self.run_aggregate(context, **{"docs-check": "failure"})
        self.assertNotEqual(0, failed.returncode, failed.stdout + failed.stderr)


class DriftIssueTests(unittest.TestCase):
    """The drift report keeps one issue and comments only on what is new."""

    RUN_SCRIPT = """
const fixture = JSON.parse(process.argv[1]);
const writes = [];
const issues = {
  listForRepo: async ({ per_page = 30, page = 1 }) => ({
    data: fixture.issues.slice((page - 1) * per_page, page * per_page),
  }),
  create: async ({ body, assignees }) => writes.push({ call: 'create', body, assignees }),
  update: async ({ issue_number, body, state }) => writes.push({ call: 'update', issue_number, body, state }),
  createComment: async ({ issue_number, body }) => writes.push({ call: 'comment', issue_number, body }),
  addAssignees: async ({ issue_number, assignees }) => writes.push({ call: 'assign', issue_number, assignees }),
};
const github = {
  rest: { issues },
  paginate: async (list, args) => {
    const all = [];
    for (let page = 1; ; page += 1) {
      const { data } = await list({ ...args, page });
      all.push(...data);
      if (data.length < args.per_page) return all;
    }
  },
};
const context = { repo: { owner: 'acme', repo: 'labby' } };
const AsyncFunction = Object.getPrototypeOf(async () => {}).constructor;
new AsyncFunction('github', 'context', 'require', fixture.script)(github, context, require)
  .then(() => console.log(JSON.stringify(writes)))
  .catch((error) => { console.error(error); process.exit(1); });
"""

    DRIFT = {
        "number": 999, "title": "MCP upstream drift requires Labby updates",
        "user": {"login": "github-actions[bot]", "type": "Bot"}, "body": None,
    }

    def writes(self, issues: list[dict], errors: tuple[str, ...] = (), **changes: str) -> list[dict]:
        """Run the shipped step with `changes` as {specification: fingerprint}."""
        workflow = yaml.safe_load((WORKFLOW_DIR / "mcp-upstream-drift.yml").read_text(encoding="utf-8"))
        step = next(s for s in workflow["jobs"]["inspect"]["steps"] if s.get("name") == "Update the alert issue")
        self.assertEqual("${{ !inputs.dry_run && github.ref == 'refs/heads/main' }}", step["if"])
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "target"
            target.mkdir()
            (target / "mcp-upstream-drift.md").write_text("report", encoding="utf-8")
            (target / "mcp-upstream-drift.json").write_text(json.dumps({
                "changes": {
                    name: {"fingerprint": fingerprint, "summary": f"{name} changed"}
                    for name, fingerprint in changes.items()
                },
                "errors": errors,
            }), encoding="utf-8")
            fixture = json.dumps({"script": step["with"]["script"], "issues": issues})
            result = subprocess.run(
                ["node", "-e", self.RUN_SCRIPT, fixture], cwd=tmp, capture_output=True, text=True, check=False,
            )
        self.assertEqual(0, result.returncode, result.stderr)
        return json.loads(result.stdout)

    def test_the_open_issue_is_found_behind_newer_issues(self) -> None:
        others = [{"number": number, "title": f"Issue {number}"} for number in range(1, 251)]
        self.assertEqual(["create"], [write["call"] for write in self.writes(others, core="1")])
        for position in (0, 99, 100, 250):
            with self.subTest(position=position):
                writes = self.writes(others[:position] + [self.DRIFT] + others[position:], core="1")
                self.assertEqual({999}, {write["issue_number"] for write in writes})

    def test_only_a_new_change_is_told(self) -> None:
        [created] = self.writes([], core="1", skills="1")
        self.assertEqual(["jmagar"], created["assignees"])
        open_issue = self.DRIFT | {"body": created["body"]}

        # The same changes a week later: the report is refreshed, nobody is told.
        self.assertEqual(["update"], [w["call"] for w in self.writes([open_issue], core="1", skills="1")])
        # One was dealt with: still nothing to tell.
        self.assertEqual(["update"], [w["call"] for w in self.writes([open_issue], core="1")])

        assign, comment, update = self.writes([open_issue], core="1", skills="2", tasks="1")
        self.assertEqual("assign", assign["call"])
        self.assertEqual("New since the last check:\n\n- skills changed\n- tasks changed", comment["body"])
        again = self.writes([self.DRIFT | {"body": update["body"]}], core="1", skills="2", tasks="1")
        self.assertEqual(["update"], [write["call"] for write in again])

    def test_a_failed_comparison_neither_closes_the_issue_nor_repeats_old_news(self) -> None:
        [created] = self.writes([], core="1", skills="1")
        open_issue = self.DRIFT | {"body": created["body"]}
        self.assertEqual([], self.writes([open_issue], errors=("core", "skills")))
        [update] = self.writes([open_issue], errors=("skills",), core="1")
        recovered = self.writes([self.DRIFT | {"body": update["body"]}], core="1", skills="1")
        self.assertEqual(["update"], [write["call"] for write in recovered])

    def test_the_issue_closes_when_nothing_is_left(self) -> None:
        self.assertEqual([], self.writes([]))
        comment, update = self.writes([self.DRIFT])
        self.assertEqual(("comment", "closed"), (comment["call"], update["state"]))


class ChangedPathResolutionTests(unittest.TestCase):
    """The changed-file list names every path a change adds, edits, or removes."""

    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.temp = Path(temp.name)
        self.repo = self.temp / "repo"
        self.repo.mkdir()
        self.env = {
            **{key: value for key, value in os.environ.items() if not key.startswith("GIT_")},
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_SYSTEM": os.devnull,
        }
        self.git("init", "-q")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        for path in ("crates/labby-gateway/src/lib.rs", "apps/web/lib/utils.ts", "docs/guide.md"):
            self.write(path)
        self.base = self.commit()

    def git(self, *args: str) -> str:
        return subprocess.check_output(["git", *args], cwd=self.repo, env=self.env, text=True).strip()

    def write(self, path: str) -> None:
        # Raw bytes, so a name that is not valid UTF-8 can be created too.
        target = os.path.join(os.fsencode(self.repo), os.fsencode(path))
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with open(target, "wb") as handle:
            handle.write(b"".join(b"%s line %d\n" % (os.fsencode(path), line) for line in range(20)))

    def commit(self) -> str:
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", "change")
        return self.git("rev-parse", "HEAD")

    def move(self, source: str, target: str) -> None:
        (self.repo / target).parent.mkdir(parents=True, exist_ok=True)
        self.git("mv", source, target)

    def run_classifier(self, *args: str, **env: str) -> dict[str, str]:
        output = self.temp / "outputs"
        subprocess.run(
            [sys.executable, str(ROOT / "scripts/ci/changed_paths.py"), *args, "--output", str(output)],
            cwd=self.repo, env={**self.env, **env}, check=True, stdout=subprocess.DEVNULL,
        )
        return dict(line.split("=", 1) for line in output.read_text().splitlines())

    def route(self, event: str = "pull_request") -> tuple[list[str], dict[str, str]]:
        """Commit the working tree and classify it the way the `changes` job does."""
        head = self.commit()
        listing = self.temp / "changed-files.txt"
        env = {"HEAD_SHA": head}
        env.update({"PR_BASE_SHA": self.base, "PR_HEAD_SHA": head} if event == "pull_request"
                   else {"PUSH_BEFORE_SHA": self.base, "GITHUB_REF": "refs/heads/main"})
        routed = self.run_classifier("--event", event, "--write-changed-files", str(listing), **env)
        # The branch classifier reads the same list back; it must see the same paths.
        self.assertEqual(routed, self.run_classifier("--event", event, "--changed-files", str(listing)))
        return os.fsdecode(listing.read_bytes()).split("\n")[:-1], routed

    def test_a_moved_file_routes_the_tree_it_left(self) -> None:
        self.move("crates/labby-gateway/src/lib.rs", "attic/lib.rs")
        self.move("apps/web/lib/utils.ts", "attic/utils.ts")
        # A user's or runner's Git configuration must not change the list.
        for setting in ("false", "true", "copies"):
            with self.subTest(diff_renames=setting):
                self.git("config", "diff.renames", setting)
                paths, routed = self.route()
                self.assertEqual(
                    ["apps/web/lib/utils.ts", "attic/lib.rs", "attic/utils.ts", "crates/labby-gateway/src/lib.rs"],
                    sorted(paths),
                )
                for key in ("rust_compile", "rust_test", "docs_check", "security", "web", "release"):
                    self.assertEqual("true", routed[key], key)

    def test_a_moved_file_routes_on_push_events(self) -> None:
        self.move("crates/labby-gateway/src/lib.rs", "attic/lib.rs")
        paths, routed = self.route("push")
        self.assertIn("crates/labby-gateway/src/lib.rs", paths)
        self.assertEqual("true", routed["rust_test"])

    def test_removing_or_renaming_a_packaged_root_file_routes_npm(self) -> None:
        for name in ("README.md", "LICENSE"):
            self.write(name)
        self.base = self.commit()
        for event in ("pull_request", "push"):
            for name in ("README.md", "LICENSE"):
                for target in (None, "attic/moved.txt"):
                    with self.subTest(event=event, name=name, target=target):
                        self.git("reset", "-q", "--hard", self.base)
                        if target:
                            self.move(name, target)
                        else:
                            self.git("rm", "-q", name)
                        paths, routed = self.route(event)
                        self.assertEqual(sorted(filter(None, [name, target])), sorted(paths))
                        self.assertEqual("true", routed["npm"])

    def test_file_names_reach_the_classifier_unescaped(self) -> None:
        names = {
            "non-ASCII": "crates/labby/src/caf\u00e8.rs",
            "quote": 'crates/labby/src/a"b.rs',
            "tab": "crates/labby/src/a\tb.rs",
            "line separator": "crates/labby/src/a\u2028b.rs",
        }
        if sys.platform != "darwin":  # APFS refuses to create a name that is not UTF-8.
            names["not UTF-8"] = os.fsdecode(b"crates/labby/src/caf\xe8.rs")
        for label, name in names.items():
            with self.subTest(label):
                self.git("reset", "-q", "--hard", self.base)
                self.write(name)
                paths, routed = self.route()
                self.assertEqual([name], paths)
                for key in ("rust_compile", "rust_test", "rust_api"):
                    self.assertEqual("true", routed[key], key)

    def test_the_changed_file_list_returns_the_names_it_was_given(self) -> None:
        from scripts.ci.changed_paths import read_paths, write_paths
        listing = self.temp / "round-trip.txt"
        names = [" leading", "trailing ", "a\tb", "a\rb", "a\x0cb", "a\u2028b", os.fsdecode(b"caf\xe8")]
        write_paths(listing, names)
        self.assertEqual(names, read_paths(listing))
        write_paths(listing, [])
        self.assertEqual([], read_paths(listing))

    def test_the_list_ends_at_the_pull_request_head(self) -> None:
        # CI checks out the merge commit, which is not the pull request's head.
        self.write("crates/labby/src/new.rs")
        head = self.commit()
        self.write("apps/web/lib/later.ts")
        listing = self.temp / "changed-files.txt"
        env = {"PR_BASE_SHA": self.base, "PR_HEAD_SHA": head, "HEAD_SHA": self.commit()}
        self.run_classifier("--event", "pull_request", "--write-changed-files", str(listing), **env)
        self.assertEqual("crates/labby/src/new.rs\n", listing.read_text())

    def test_an_unlistable_diff_routes_everything(self) -> None:
        listing = self.temp / "changed-files.txt"
        env = {"PR_BASE_SHA": self.base, "PR_HEAD_SHA": "f" * 40}
        routed = self.run_classifier("--event", "pull_request", "--write-changed-files", str(listing), **env)
        self.assertEqual("", listing.read_text())
        self.assertEqual({"true"}, set(routed.values()))

    def test_a_moved_document_stays_out_of_the_product_lanes(self) -> None:
        self.move("docs/guide.md", "docs/dev/guide.md")
        paths, routed = self.route()
        self.assertEqual(["docs/dev/guide.md", "docs/guide.md"], sorted(paths))
        self.assertEqual("true", routed["docs_check"])
        for key in ("rust_compile", "rust_test", "web", "release"):
            self.assertEqual("false", routed[key], key)


if __name__ == "__main__":
    unittest.main()
