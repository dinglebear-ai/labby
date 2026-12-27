import importlib.util
import json
import re
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from io import StringIO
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


WATCHED = "docs/seps/2640-skills-extension.mdx"
RELEASE_TAG = "rmcp-v3.9.0"
BASELINE = {
    "mcp_spec": {
        "repository": "example/spec",
        "ref": "2026-07-28",
        "commit": "spec-old",
        "protocol_version": "2026-07-28",
    },
    "rmcp": {"release_tag": RELEASE_TAG, "commit": "fixture"},
    "rmcp_production_base": {
        "repository": "example/rmcp",
        "release_tag": RELEASE_TAG,
        "commit": "rmcp-old",
        "crate_version": "3.9.0",
    },
    "skills_extension": {
        "repository": "example/seps",
        "ref": "main",
        "commit": "skills-old",
        "contract": "docs/contracts/skills-extension.md",
        "watched_paths": [WATCHED],
    },
}


def changed(filename: str, status: str = "modified") -> dict[str, str]:
    return {"status": status, "filename": filename}


def moved(previous: str, current: str, status: str = "renamed") -> dict[str, str]:
    return {"status": status, "previous_filename": previous, "filename": current}


def report_for(
    *,
    baseline: dict = BASELINE,
    spec: list | None = None,
    rmcp: list | None = None,
    skills: list | None = None,
) -> tuple[str, bool]:
    """Run the report on stubbed GitHub answers; an upstream given files has moved on."""
    api = "https://api.github.com/repos"
    release = baseline["rmcp_production_base"]
    responses = {
        f"{api}/{release['repository']}/releases?per_page=20": [
            {"tag_name": release["release_tag"], "draft": False, "prerelease": False}
        ],
    }
    for key, ref, files in (
        ("mcp_spec", "ref", spec),
        ("rmcp_production_base", "release_tag", rmcp),
        ("skills_extension", "ref", skills),
    ):
        pin = baseline[key]
        repo, old = f"{api}/{pin['repository']}", pin["commit"]
        head = old if files is None else "moved-on"
        responses[f"{repo}/commits/{pin[ref]}"] = {"sha": head}
        responses[f"{repo}/compare/{old}...{head}"] = {"files": files or []}
    with patch.object(MODULE, "api_json", side_effect=lambda url, _token: responses[url]):
        return MODULE.generate_report(baseline, None)


def section(report: str, heading: str) -> list[str]:
    """The bullets directly below a `###` heading of the report."""
    lines = report.split(f"### {heading}\n", 1)[1].splitlines()
    return lines[: lines.index("")]


class DriftReportTest(unittest.TestCase):
    SKILLS = "Skills extension (accepted SEP-2640)"

    def assert_skills(self, files: list, expected: list[str]) -> None:
        report, drift = report_for(skills=files)
        self.assertEqual(drift, bool(expected))
        self.assertIn(f"**Drift detected:** {'yes' if expected else 'no'}", report)
        self.assertEqual(
            section(report, self.SKILLS),
            [f"- `{path}`" for path in expected]
            or ["- None (normative documents unchanged)"],
        )

    def test_unchanged_upstreams_report_no_drift(self):
        shipped = SCRIPT.resolve().parents[2] / "tools/verification/conformance/upstream-baseline.json"
        self.assertFalse(report_for(baseline=json.loads(shipped.read_text()))[1])
        report, drift = report_for()
        self.assertFalse(drift)
        self.assertEqual(section(report, "MCP specification"), ["- None"])
        self.assertEqual(section(report, "rmcp"), ["- None"])
        self.assertEqual(
            section(report, self.SKILLS), ["- None (normative documents unchanged)"]
        )

    def test_a_rename_from_or_to_a_watched_path_is_drift_and_names_both(self):
        other = "docs/renamed-sep.mdx"
        for previous, current in [(WATCHED, other), (other, WATCHED)]:
            with self.subTest(previous=previous, current=current):
                self.assert_skills([moved(previous, current)], [previous, current])

    def test_changes_that_leave_the_watched_document_alone_are_not_drift(self):
        for entry in [
            moved("docs/one.mdx", "docs/two.mdx"),
            moved(WATCHED, "docs/copy.mdx", "copied"),
            changed("docs/other.mdx"),
        ]:
            with self.subTest(entry=entry):
                self.assert_skills([entry], [])

    def test_in_place_changes_to_the_watched_document_are_drift(self):
        for entry in [
            changed(WATCHED),
            changed(WATCHED, "removed"),
            moved("docs/source.mdx", WATCHED, "copied"),
        ]:
            with self.subTest(entry=entry):
                self.assert_skills([entry], [WATCHED])

    def test_a_path_named_by_several_changes_is_listed_once(self):
        other = "docs/other.mdx"
        self.assert_skills(
            [moved(WATCHED, other), moved(other, WATCHED), changed("docs/third.mdx")],
            [WATCHED, other],
        )

    def test_a_rename_without_its_old_path_stops_the_report(self):
        with self.assertRaises(KeyError):
            report_for(skills=[changed("docs/new.mdx", "renamed")])

    def test_specification_and_rmcp_renames_keep_the_owner_of_the_old_path(self):
        old, new = "src/authorization.txt", "src/moved.txt"
        for upstream, heading in [("spec", "MCP specification"), ("rmcp", "rmcp")]:
            with self.subTest(upstream=upstream):
                report, drift = report_for(**{upstream: [moved(old, new)]})
                self.assertTrue(drift)
                self.assertEqual(section(report, heading), [f"- `{old}`", f"- `{new}`"])
                self.assertIn("- `crates/labby-auth/src/`", report)

    def test_a_watched_document_that_moved_away_still_names_its_owners(self):
        report, _ = report_for(skills=[moved(WATCHED, "docs/two.mdx")])
        self.assertIn("- `crates/labby-gateway/src/upstream/pool/skills.rs`", report)

    def test_the_workflow_output_says_whether_there_is_drift(self):
        for drift in (True, False):
            with self.subTest(drift=drift), tempfile.TemporaryDirectory() as folder:
                root = Path(folder)
                (root / "baseline.json").write_text("{}")
                argv = [
                    "mcp_upstream_drift.py",
                    f"--baseline={root / 'baseline.json'}",
                    f"--output={root / 'out/report.md'}",
                    f"--github-output={root / 'github-output'}",
                ]
                with (
                    patch.object(sys, "argv", argv),
                    patch.object(MODULE, "generate_report", return_value=("report\n", drift)),
                    redirect_stdout(StringIO()),
                ):
                    self.assertEqual(MODULE.main(), 0)
                self.assertEqual((root / "out/report.md").read_text(), "report\n")
                self.assertIn(
                    f"drift={str(drift).lower()}\n", (root / "github-output").read_text()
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
            "cargo test -p labby --all-features --locked --lib mcp::skills",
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
