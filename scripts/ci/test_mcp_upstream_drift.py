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
ROOT = SCRIPT.resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("mcp_upstream_drift", SCRIPT)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MODULE
SPEC.loader.exec_module(MODULE)
API = MODULE.API


SKILLS_REGRESSION_COMMAND = re.compile(
    r"(?<!\S)cargo\s+test\s+-p\s+labby\s+--no-default-features"
    r"\s+--features\s+skills\s+--locked\s+skills::(?!\S)"
)


def tree(files: dict[str, str], truncated: bool = False) -> dict:
    return {
        "truncated": truncated,
        "tree": [{"path": path, "sha": sha, "type": "blob"} for path, sha in files.items()]
        + [{"path": "specification", "sha": "t", "type": "tree"}],
    }


class Github:
    """Canned API answers; asking for anything else is a KeyError."""

    def __init__(self, answers: dict[str, object]):
        self.answers = {f"{API}/{path}": answer for path, answer in answers.items()}

    def __enter__(self):
        self.patch = patch.object(
            MODULE, "api_json", side_effect=lambda url, _token: self.answers[url]
        )
        self.patch.start()
        return self

    def __exit__(self, *_exc):
        self.patch.stop()


class ExtensionTest(unittest.TestCase):
    PIN = {
        "id": "extension:x", "name": "X", "repository": "o/x", "ref": "main", "commit": "old",
        "watched_paths": ["specification/", "schema.json"],
    }
    BEFORE = {"specification/a.md": "1", "schema.json": "1", "README.md": "1"}

    def inspect(self, after: dict[str, str], pin: dict | None = None):
        with Github({
            "o/x/commits/main": {"sha": "new"},
            "o/x/git/trees/old?recursive=1": tree(self.BEFORE),
            "o/x/git/trees/new?recursive=1": tree(after),
        }):
            return MODULE.inspect_extension(pin or self.PIN, None)

    def test_commits_that_leave_the_specification_alone_are_not_a_change(self):
        item = self.inspect({**self.BEFORE, "README.md": "2", "src/new.ts": "1"})
        self.assertEqual((item.changes, item.files, item.fingerprint), ([], [], ""))
        self.assertEqual(item.current, "new")

    def test_changed_added_and_removed_files_are_named(self):
        before = {**self.BEFORE, "specification/old.md": "1"}
        with patch.object(self, "BEFORE", before):
            item = self.inspect({"specification/a.md": "2", "specification/b.md": "1", "schema.json": "1"})
        self.assertEqual(
            item.files,
            ["specification/a.md (changed)", "specification/b.md (added)", "specification/old.md (removed)"],
        )
        self.assertEqual(item.link, "https://github.com/o/x/compare/old...new")

    def test_a_single_changed_file_is_linked_directly(self):
        item = self.inspect({**self.BEFORE, "schema.json": "2"})
        self.assertEqual(item.link, "https://github.com/o/x/commits/new/schema.json")

    def test_an_odd_file_name_cannot_break_out_of_the_report(self):
        item = self.inspect({**self.BEFORE, "specification/a b) @x `y.md": "1"})
        self.assertEqual(item.files, ["specification/a b) @x ?y.md (added)"])
        self.assertTrue(item.link.endswith("/specification/a%20b%29%20%40x%20%60y.md"))

    def test_the_fingerprint_follows_the_text_and_not_the_head(self):
        first = self.inspect({**self.BEFORE, "specification/a.md": "2"})
        unrelated = self.inspect({**self.BEFORE, "specification/a.md": "2", "README.md": "9"})
        further = self.inspect({**self.BEFORE, "specification/a.md": "3"})
        self.assertEqual(first.fingerprint, unrelated.fingerprint)
        self.assertNotEqual(first.fingerprint, further.fingerprint)

    def test_what_cannot_be_compared_is_an_error_and_not_silence(self):
        with self.assertRaisesRegex(ValueError, "none of"):
            self.inspect(self.BEFORE, {**self.PIN, "watched_paths": ["moved/"]})
        with self.assertRaisesRegex(ValueError, "moved or was removed"):
            self.inspect({"elsewhere/a.md": "1"})
        with self.assertRaisesRegex(ValueError, "schema.json.* moved or was removed"):
            self.inspect({"specification/a.md": "1"})
        with Github({
            "o/x/commits/main": {"sha": "new"},
            "o/x/git/trees/old?recursive=1": tree(self.BEFORE, truncated=True),
        }), self.assertRaisesRegex(ValueError, "truncated"):
            MODULE.inspect_extension(self.PIN, None)


class ProposalTest(unittest.TestCase):
    PIN = {
        "id": "proposal:7", "name": "P", "repository": "o/p", "pull_request": 7, "commit": "old",
        "status": "open, draft", "watched_paths": ["seps/0000-p.md", "seps/7-*"],
    }

    def inspect(self, *, text="1", state="open", merged=False, labels=("SEP", "draft"), file="seps/0000-p.md"):
        with Github({
            "o/p/pulls/7": {
                "state": state, "merged": merged, "head": {"sha": "stale" if merged else "new"},
                "base": {"ref": "main"},
                "labels": [{"name": label} for label in labels],
            },
            "o/p/commits/main": {"sha": "new"},
            "o/p/git/trees/old?recursive=1": tree({"seps/0000-p.md": "1"}),
            "o/p/git/trees/new?recursive=1": tree({file: text, "seps/8-q.md": "1"}),
        }):
            return MODULE.inspect_proposal(self.PIN, None)

    def test_a_proposal_with_the_same_text_and_status_is_unchanged(self):
        item = self.inspect()
        self.assertEqual((item.changes, item.fingerprint), ([], ""))

    def test_new_text_and_a_new_status_each_count(self):
        text, status = self.inspect(text="2"), self.inspect(state="closed", merged=True, labels=("final",))
        self.assertEqual(text.changes, ["the specification text changed"])
        self.assertEqual(status.changes, ["status went from `open, draft` to `merged, final`"])
        both = self.inspect(text="2", labels=("accepted",))
        self.assertEqual(len({text.fingerprint, status.fingerprint, both.fingerprint}), 3)

    def test_a_proposal_that_got_its_number_is_still_followed(self):
        renamed, edited = (self.inspect(file="seps/7-p.md", text=text) for text in "12")
        self.assertEqual(len(renamed.files), 2)
        self.assertNotEqual(renamed.fingerprint, edited.fingerprint)

    def test_the_link_leaves_no_mention_on_the_upstream_pull_request(self):
        self.assertEqual(self.inspect().link, "https://redirect.github.com/o/p/pull/7")


class ReleaseTest(unittest.TestCase):
    CORE = {
        "id": "core", "name": "MCP", "repository": "o/s", "ref": "main", "commit": "old",
        "protocol_version": "2026-07-28", "watched_paths": ["docs/2026-07-28/"],
    }

    def core(self, *tags: str, text: str = "1"):
        with Github({
            "o/s/commits/main": {"sha": "new"},
            "o/s/git/trees/old?recursive=1": tree({"docs/2026-07-28/a.mdx": "1"}),
            "o/s/git/trees/new?recursive=1": tree({"docs/2026-07-28/a.mdx": text, "docs/draft/a.mdx": "9"}),
            "o/s/releases?per_page=30": [{"tag_name": tag, "draft": False} for tag in tags],
        }):
            return MODULE.inspect_core(self.CORE, None)

    def test_only_the_newest_later_specification_release_counts(self):
        self.assertEqual(self.core("2026-07-28", "2026-07-28-RC", "2025-11-25", "2024-11-05-final").changes, [])
        for tags, expected in [
            (("2027-03-01", "2027-03-01-RC"), "new release `2027-03-01`"),
            (("2027-03-01-RC.2", "2027-03-01-RC.1"), "new pre-release `2027-03-01-RC.2`"),
            (("2027-03-01-RC.9", "2027-03-01-RC.10"), "new pre-release `2027-03-01-RC.10`"),
            (("2027-03-01-rc1",), "new pre-release `2027-03-01-rc1`"),
            (("2027-03-01-beta.1", "2027-03-01"), "new release `2027-03-01`"),
            (("2027-03-01-final", "2027-03-01-RC"), "new release `2027-03-01-final`"),
        ]:
            with self.subTest(tags=tags):
                self.assertEqual(self.core(*tags).changes, [expected])

    def test_corrections_to_the_dated_text_count(self):
        corrected = self.core(text="2")
        self.assertEqual(corrected.files, ["docs/2026-07-28/a.mdx (changed)"])
        both = self.core("2027-03-01", text="2")
        self.assertEqual(len(both.changes), 2)
        self.assertNotEqual(both.fingerprint, corrected.fingerprint)

    def test_the_sdk_follows_stable_releases_only(self):
        def release(tag, prerelease=False):
            return {"tag_name": tag, "draft": False, "prerelease": prerelease}

        for newest, expected in [("3.9.0", []), ("3.8.9", []), ("3.10.0", ["new release `3.10.0`"])]:
            with self.subTest(newest=newest), Github({
                f"{MODULE.RMCP_REPOSITORY}/releases?per_page=100": [
                    release("rmcp-v4.0.0", prerelease=True), release("rmcp-macros-v9.0.0"),
                    release("rmcp-v3.2.0"), release(f"rmcp-v{newest}"),
                ],
            }):
                self.assertEqual(MODULE.inspect_rmcp({"version": "3.9.0"}, None).changes, expected)


    def test_a_new_conformance_release_counts_and_npm_gets_no_token(self):
        pin = {"id": "conformance", "name": "Suite", "npm_package": "@o/c", "npm_dist_tag": "latest", "version": "0.2.0"}
        for version, expected in [("0.2.0", []), ("0.3.0", ["new release `0.3.0`"])]:
            with self.subTest(version=version), patch.object(
                MODULE, "api_json", return_value={"version": version}
            ) as request:
                self.assertEqual(MODULE.inspect_suite(pin, "secret").changes, expected)
                request.assert_called_once_with("https://registry.npmjs.org/@o/c/latest", None)


    def test_a_reviewed_release_is_not_reported_again(self):
        core = {**self.CORE, "reviewed_release": "2027-03-01-RC.9"}
        with patch.object(self, "CORE", core):
            self.assertEqual(self.core("2027-03-01-RC.9", "2027-03-01-RC.1").changes, [])
            self.assertEqual(self.core("2027-03-01-RC.10").update, {"reviewed_release": "2027-03-01-RC.10"})
        with Github({
            f"{MODULE.RMCP_REPOSITORY}/releases?per_page=100": [
                {"tag_name": "rmcp-v3.10.0", "draft": False, "prerelease": False}
            ],
        }):
            for reviewed, expected in [("3.10.0", []), ("3.9.9", ["new release `3.10.0`"])]:
                pin = {"version": "3.9.0", "reviewed_release": reviewed}
                self.assertEqual(MODULE.inspect_rmcp(pin, None).changes, expected)


class RegistryTest(unittest.TestCase):
    SHIPPED = (ROOT / MODULE.REGISTRY).read_text(encoding="utf-8")

    def test_every_shipped_extension_is_read(self):
        entries = {entry["id"]: entry for entry in MODULE.registry_extensions(self.SHIPPED)}
        self.assertEqual(
            len(entries), int(re.search(r"ALL: \[Self; (\d+)\]", self.SHIPPED)[1])
        )
        openai = entries["extension:openai"]
        self.assertEqual(openai["repository"], "openai/mcp-extensions")
        self.assertEqual(openai["watched_paths"], ["docs/spec.md"])
        interceptors = entries["extension:interceptors"]
        self.assertEqual(interceptors["ref"], "HEAD")
        self.assertEqual(interceptors["watched_paths"], list(MODULE.SPEC_DIRECTORIES))
        for entry in entries.values():
            self.assertRegex(entry["commit"], r"^[0-9a-f]{40}$|^v")

    def test_an_extension_that_cannot_be_read_is_an_error(self):
        for broken in [
            self.SHIPPED.replace("revision: \"", "revision: PIN, // \"", 1),
            self.SHIPPED.replace("&ExtensionSpec {", "&OTHER_SPEC {", 1),
            self.SHIPPED.replace('spec: "https://github.com', 'spec: "https://example.com', 1),
            "",
        ]:
            with self.subTest(broken=broken[:20]), self.assertRaises(ValueError):
                MODULE.registry_extensions(broken)


class AdvanceTest(unittest.TestCase):
    BASELINE = (ROOT / "tools/verification/conformance/upstream-baseline.json").read_text(encoding="utf-8")

    def advance(self, updates):
        return MODULE.advance(updates, self.BASELINE, RegistryTest.SHIPPED)

    def test_every_pin_can_be_moved(self):
        names = [
            "core", "rmcp", "conformance", "skills", "extension:MCP Apps", "proposal:2624",
            *(entry["id"] for entry in MODULE.registry_extensions(RegistryTest.SHIPPED)),
        ]
        for name in names:
            with self.subTest(name=name):
                baseline, registry, _ = self.advance({name: {"commit": "f" * 40}})
                self.assertEqual((baseline + registry).count("f" * 40), 1)

    def test_only_the_named_extension_moves_in_the_registry(self):
        _, registry, _ = self.advance({"extension:labels": {"commit": "f" * 40}})
        before, after = (
            {entry["id"]: entry["commit"] for entry in MODULE.registry_extensions(text)}
            for text in (RegistryTest.SHIPPED, registry)
        )
        self.assertEqual(after, {**before, "extension:labels": "f" * 40})

    def test_nothing_to_move_leaves_both_files_as_they_are(self):
        same = {entry["id"]: {"commit": entry["commit"]} for entry in MODULE.registry_extensions(RegistryTest.SHIPPED)}
        self.assertEqual(self.advance(same), (self.BASELINE, RegistryTest.SHIPPED, []))
        self.assertEqual(self.advance({}), (self.BASELINE, RegistryTest.SHIPPED, []))
        self.assertEqual(self.advance({"extension:unknown": {"commit": "f"}})[2], ["extension:unknown"])


class ReportTest(unittest.TestCase):
    CHANGED = MODULE.Item(
        id="a", name="A", pinned="v1", current="v2", changes=["new release `v2-RC`"],
        files=[f"docs/{n}.md (changed)" for n in range(25)], link="https://l", code=("crates/x/",),
        fingerprint="f",
    )
    SAME = MODULE.Item(id="b", name="B", pinned="v1", current="v1")

    def test_the_report_details_changes_and_lists_everything(self):
        report = MODULE.generate_report([self.CHANGED, self.SAME])
        self.assertIn("**1 of 2 changed", report)
        self.assertIn("New release `v2-RC`. Labby was checked against `v1`.", report)
        self.assertIn("- and 5 more", report)
        self.assertIn("`crates/x/`", report)
        self.assertNotIn("### B", report)
        self.assertIn("| B | `v1` | `v1` | no |", report)

    def test_a_failed_comparison_is_shown_as_unknown(self):
        report = MODULE.generate_report([MODULE.Item(id="c", name="C", pinned="v1", current="?", error="E: gone")])
        self.assertIn("## Could not be compared\n\n- C: `E: gone`", report)
        self.assertIn("| C | `v1` | `?` | unknown |", report)

    def test_the_workflow_gets_only_what_changed(self):
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / "out/report.md"
            with (
                patch.object(sys, "argv", ["drift", f"--output={output}"]),
                patch.object(MODULE, "inspect_all", return_value=[self.CHANGED, self.SAME]),
                redirect_stdout(StringIO()),
            ):
                self.assertEqual(MODULE.main(), 0)
            result = json.loads(output.with_suffix(".json").read_text())
            self.assertEqual(result["errors"], [])
            changes = result["changes"]
            self.assertEqual(list(changes), ["a"])
            self.assertEqual(changes["a"]["fingerprint"], "f")
            self.assertIn("new release `v2-RC`", changes["a"]["summary"])

    def test_shipped_pins_cover_every_source_once(self):
        baseline = json.loads(
            (ROOT / "tools/verification/conformance/upstream-baseline.json").read_text()
        )
        manifest = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
        with patch.object(MODULE, "api_json", side_effect=OSError("offline")):
            items = MODULE.inspect_all(baseline, RegistryTest.SHIPPED, manifest, None)
        self.assertEqual(
            len(items),
            4 + len(baseline["extensions"]) + len(baseline["proposals"])
            + len(MODULE.registry_extensions(RegistryTest.SHIPPED)),
        )
        self.assertEqual(len(items), len({item.id for item in items}))
        self.assertEqual({item.error for item in items}, {"OSError: offline"})
        for pin in [baseline["skills_extension"], *baseline["extensions"]]:
            for path in pin["code"]:
                self.assertTrue((ROOT / path).exists(), path)


class WorkflowTest(unittest.TestCase):
    def test_workflow_uses_python3_on_ops_runners(self):
        workflow = (ROOT / ".github/workflows/mcp-upstream-drift.yml").read_text(encoding="utf-8")
        self.assertIn(
            "python3 -m unittest scripts/ci/test_mcp_upstream_drift.py", workflow
        )
        self.assertIn("python3 scripts/ci/mcp_upstream_drift.py", workflow)
        self.assertNotIn("run: python -m unittest", workflow)
        self.assertNotIn("run: python scripts/ci/mcp_upstream_drift.py", workflow)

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
