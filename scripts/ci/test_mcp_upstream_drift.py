import importlib.util
import json
import re
import sys
import unittest
from pathlib import Path
from unittest.mock import patch


SCRIPT = Path(__file__).with_name("mcp_upstream_drift.py")
SPEC = importlib.util.spec_from_file_location("mcp_upstream_drift", SCRIPT)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MODULE
SPEC.loader.exec_module(MODULE)


SKILLS_REGRESSION_COMMAND = re.compile(
    r"(?<!\S)cargo\s+test\s+-p\s+labby\s+--no-default-features"
    r"\s+--features\s+skills\s+--locked\s+skills::(?!\S)"
)


class DriftReportTest(unittest.TestCase):
    def test_renames_match_either_watched_path_and_report_both(self):
        baseline_file = (
            SCRIPT.resolve().parents[2]
            / "tools/verification/conformance/upstream-baseline.json"
        )
        baseline = json.loads(baseline_file.read_text())
        watched = baseline["skills_extension"]["watched_paths"][0]
        unwatched = "docs/renamed-sep.mdx"
        rmcp = baseline["rmcp_production_base"]
        release = {"tag_name": rmcp["release_tag"], "draft": False, "prerelease": False}

        for previous, current, expected_drift in [
            (watched, unwatched, True),
            (unwatched, watched, True),
            (unwatched, "docs/other-sep.mdx", False),
        ]:
            with self.subTest(previous=previous, current=current):
                rename = {
                    "status": "renamed",
                    "previous_filename": previous,
                    "filename": current,
                }
                responses = [
                    {"sha": baseline["mcp_spec"]["commit"]},
                    [release],
                    {"sha": rmcp["commit"]},
                    {"files": []},
                    {"files": []},
                    {"sha": "updated-sep"},
                    {"files": [rename]},
                ]
                with patch.object(MODULE, "api_json", side_effect=responses):
                    report, drift = MODULE.generate_report(baseline, None)

                self.assertEqual(drift, expected_drift)
                for name in (previous, current):
                    self.assertEqual(
                        f"- `{name}`" in report,
                        expected_drift,
                        f"wrong report visibility for {name}",
                    )


class OwnershipMappingTest(unittest.TestCase):
    def test_auth_and_transport_changes_map_to_concrete_code_and_checks(self):
        paths, checks = MODULE.map_ownership(
            [
                "docs/specification/draft/basic/authorization/index.mdx",
                "crates/rmcp/src/transport/streamable_http.rs",
            ]
        )
        self.assertIn("crates/labby-auth/src/", paths)
        self.assertIn("crates/labby/src/cli/serve.rs", paths)
        self.assertIn("cargo test -p labby-auth --all-features --locked", checks)

    def test_unknown_changes_still_map_to_baseline_and_conformance_owners(self):
        paths, checks = MODULE.map_ownership(["README.md"])
        self.assertIn("Cargo.toml", paths)
        self.assertIn("scripts/ci/mcp-conformance.sh", checks)

    def test_sep_2640_change_maps_to_skills_owners_and_checks(self):
        paths, checks = MODULE.map_ownership(["docs/seps/2640-skills-extension.mdx"])
        self.assertIn("docs/contracts/skills-extension.md", paths)
        self.assertIn("crates/labby-gateway/src/upstream/pool/skills.rs", paths)
        self.assertIn(
            "cargo test -p labby-runtime --all-features --locked --test skills_contract_conformance",
            checks,
        )

    def test_workflow_uses_python3_on_ops_runners(self):
        workflow = (
            Path(__file__).parents[2] / ".github/workflows/mcp-upstream-drift.yml"
        ).read_text(encoding="utf-8")
        self.assertIn(
            "python3 -m unittest scripts/ci/test_mcp_upstream_drift.py", workflow
        )
        self.assertIn("python3 scripts/ci/mcp_upstream_drift.py", workflow)
        self.assertNotIn("run: python -m unittest", workflow)
        self.assertNotIn("\n          python scripts/ci/mcp_upstream_drift.py", workflow)

    def test_main_ci_runs_accepted_skills_contract_and_feature_slice(self):
        workflow = (
            Path(__file__).parents[2] / ".github/workflows/ci.yml"
        ).read_text(encoding="utf-8")
        self.assertIn(
            "slice: [gateway, gateway-host, integrated-gateway, skills, openapi-mcp]",
            workflow,
        )
        self.assertIn("Accepted SEP-2640 server, client, and intermediary behavior", workflow)
        self.assertIn("--no-default-features --features skills", workflow)
        self.assertIsNotNone(SKILLS_REGRESSION_COMMAND.search(workflow))
        self.assertIn(
            "cargo test -p labby --all-features --locked mcp::skills",
            workflow,
        )

    def test_skills_regression_command_requires_exact_feature_lock_and_filter(self) -> None:
        command = "cargo test -p labby --no-default-features --features skills --locked skills::"
        self.assertIsNotNone(SKILLS_REGRESSION_COMMAND.search(command))
        self.assertIsNotNone(SKILLS_REGRESSION_COMMAND.search(command.replace(" skills::", "\n          skills::")))
        for broken in [
            command.replace(" --locked", ""),
            command.replace("--features skills", "--features gateway"),
            command.replace(" skills::", " skill_library"),
            command + "unrelated",
        ]:
            with self.subTest(command=broken):
                self.assertIsNone(SKILLS_REGRESSION_COMMAND.search(broken))


if __name__ == "__main__":
    unittest.main()
