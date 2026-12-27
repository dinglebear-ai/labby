#!/usr/bin/env python3
from __future__ import annotations

import contextlib
import importlib.util
import io
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "check-product-docs.py"
SPEC = importlib.util.spec_from_file_location("check_product_docs", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class ProductDocsServiceIndexTests(unittest.TestCase):
    def test_only_first_table_column_counts_as_service_index_coverage(self) -> None:
        text = (
            "`proxy` mentioned in prose must not count.\n\n"
            "| Service | Documentation |\n"
            "| --- | --- |\n"
            "| `access`, `projects` | [Access](./ACCESS.md) |\n"
            "| gateway runtime | Mentions `gateway` only in the second column |\n"
        )
        self.assertEqual(MODULE.service_names_from_table(text), {"access", "projects"})

    def test_named_section_selects_its_own_service_table(self) -> None:
        text = (
            "| `wrong` | Earlier table |\n"
            "| --- | --- |\n\n"
            "## Current Product Services\n\n"
            "| Service | Product doc |\n"
            "| --- | --- |\n"
            "| `gateway`, `proxy` | Docs |\n"
        )
        self.assertEqual(
            MODULE.service_names_from_table(text, "Current Product Services"),
            {"gateway", "proxy"},
        )
        self.assertEqual(MODULE.service_names_from_table(text, "Missing"), set())


class ProductDocsProvisioningGuideTests(unittest.TestCase):
    PLAN = (
        "packages:\n  # A comment.\n  sets:\n"
        "    - action: remove\n      packages:\n        - retired\n"
        "    - action: install\n      packages:\n        - git\n        - libcap-ng0\n"
        "\nactions:\n  - action: |-\n        - not-a-package\n"
        "      # LABBY_SUPPLY: uv\n      # LABBY_SUPPLY: mise_installer\n"
    )
    TRUST = "\n### What Provisioning Trusts\n\n| `uv` | The archive |\n| mise | The script |\n"
    PAGE = "docs/runtime/HOST_GATEWAY.md"
    PLAN_PATH = ".config/provision/labby-host.yaml"

    def failures(self, host: str, plan: str = PLAN, trust: str = TRUST) -> list[str]:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for path, text in ((self.PLAN_PATH, plan), (self.PAGE, host + trust)):
                (root / path).parent.mkdir(parents=True)
                (root / path).write_text(text, encoding="utf-8")
            failures: list[str] = []
            with patch.object(MODULE, "ROOT", root):
                MODULE.validate_provisioning_guide(failures)
        return failures

    def test_matching_page_is_accepted_across_line_breaks(self) -> None:
        self.assertEqual(
            self.failures("the apt package\nfloor (`git` and\n`libcap-ng0`); not `adb`\n"), []
        )

    def test_missing_and_extra_packages_are_named(self) -> None:
        # A mention elsewhere on the page does not count as listing the package.
        self.assertEqual(
            self.failures("the package floor (`git`, `retired`); `libcap-ng0`, `adb`\n"),
            [
                f"{self.PAGE}: package floor omits libcap-ng0",
                f"{self.PAGE}: package floor lists retired, which is not in the plan",
            ],
        )

    def test_yaml_spelling_does_not_hide_a_package(self) -> None:
        for spelling in ("        - jq  # JSON", '        - "jq"', "        - 'jq'", "      - jq"):
            with self.subTest(spelling=spelling):
                plan = self.PLAN.replace("        - git\n", f"        - git\n{spelling}\n")
                self.assertEqual(
                    self.failures("package floor (`git`, `libcap-ng0`); `adb`\n", plan),
                    [f"{self.PAGE}: package floor omits jq"],
                )
        plan = self.PLAN.replace("    - action: remove", '    - action: "install"')
        self.assertEqual(
            self.failures("package floor (`git`, `libcap-ng0`); `adb`\n", plan),
            [f"{self.PAGE}: package floor omits retired"],
        )

    def test_unreadable_lists_fail_instead_of_passing(self) -> None:
        self.assertEqual(
            self.failures("`adb`\n", "packages: {}\n"),
            [
                f"{self.PLAN_PATH}: no install packages found",
                f"{self.PLAN_PATH}: no LABBY_SUPPLY pins found",
            ],
        )
        self.assertEqual(len(self.failures("`git`, `libcap-ng0`, `adb`\n")), 2)
        plan = self.PLAN.replace(
            "    - action: remove\n",
            "    - action: install\n      packages: [jq]\n    - action: remove\n",
        )
        self.assertEqual(
            self.failures("package floor (`git`, `libcap-ng0`); `adb`\n", plan),
            [f"{self.PLAN_PATH}: an install set has no readable packages"],
        )

    def test_missing_android_note_is_reported(self) -> None:
        self.assertEqual(
            self.failures("package floor (`git`, `libcap-ng0`)\n"),
            [f"{self.PAGE}: the opt-in Android packages (`adb`) are not described"],
        )

    def test_pinned_tool_missing_from_the_trust_table_is_named(self) -> None:
        host = "package floor (`git`, `libcap-ng0`); `adb`\n"
        # Neither prose, a longer word, nor another section's table counts.
        trust = (
            "\n### What Provisioning Trusts\n\nmise\n\n| `uv` | premise, mises |\n"
            "\n## Next\n\n| mise |\n"
        )
        self.assertEqual(
            self.failures(host, trust=trust),
            [f"{self.PAGE}: trust table omits mise_installer"],
        )
        self.assertEqual(len(self.failures(host, trust="")), 2)

    def test_docs_check_includes_the_guide(self) -> None:
        def report(failures: list[str]) -> None:
            failures.append("stubbed guide failure")

        output = io.StringIO()
        with patch.object(MODULE, "validate_provisioning_guide", report):
            with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
                self.assertEqual(MODULE.main(), 1)
        self.assertIn("stubbed guide failure", output.getvalue())


class ProductDocsReadmeSkillListTests(unittest.TestCase):
    def failures(self, listed: str, packaged: tuple[str, ...] = ("one", "two")) -> list[str]:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            skills = root / "plugins/labby/.apm/skills"
            (skills / "not-a-skill").mkdir(parents=True)
            for name in packaged:
                (skills / name).mkdir()
                (skills / name / "SKILL.md").write_text("skill\n", encoding="utf-8")
            (root / "README.md").write_text(
                "That deploys `elsewhere` into a host.\n\n"
                f"#### Install through APM\n\n{listed}\n\n#### Next\n\n`other`\n",
                encoding="utf-8",
            )
            found: list[str] = []
            with patch.object(MODULE, "ROOT", root):
                MODULE.validate_readme_skill_list(found)
            return found

    def test_matching_list_is_accepted_across_line_breaks(self) -> None:
        self.assertEqual(self.failures("That deploys `two`, and\n`one` into\n`~/skills`."), [])
        self.assertEqual(self.failures("That deploys\n`one` and `two`\ninto `~/skills`."), [])

    def test_missing_and_extra_skills_are_named(self) -> None:
        self.assertEqual(
            self.failures("That deploys `one` and `three` into `~/skills`."),
            [
                "README.md: skills deployed by APM omit two",
                "README.md: skills deployed by APM list three, which is not packaged",
            ],
        )

    def test_unreadable_lists_fail_instead_of_passing(self) -> None:
        self.assertEqual(
            self.failures("APM adds `one` and `two`.", packaged=()),
            [
                "plugins/labby/.apm/skills: no packaged skills found",
                "README.md: no list of the skills that APM deploys",
            ],
        )

    def test_docs_check_includes_the_skill_list(self) -> None:
        def report(failures: list[str]) -> None:
            failures.append("skill list was checked")

        errors = io.StringIO()
        with (
            patch.object(MODULE, "validate_readme_skill_list", report),
            contextlib.redirect_stderr(errors),
        ):
            self.assertEqual(MODULE.main(), 1)
        self.assertIn("skill list was checked", errors.getvalue())


class ProductDocsCrateReadmeTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        root_patch = patch.object(MODULE, "ROOT", self.root)
        root_patch.start()
        self.addCleanup(root_patch.stop)

    def make_crate(self, relative_path: str, text: str) -> Path:
        directory = self.root / relative_path
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "Cargo.toml").write_text(
            '[package]\nname = "fixture"\nversion = "0.1.0"\n', encoding="utf-8"
        )
        readme = directory / "README.md"
        readme.write_text(text, encoding="utf-8")
        return readme

    def test_inventory_includes_tracked_and_untracked_crate_readmes(self) -> None:
        tracked = self.make_crate("crates/labby-new", "# New runtime\n")
        untracked = self.make_crate("crates/future-helper", "# Future helper\n")
        subprocess.run(
            ["git", "-C", str(self.root), "add", "--", str(tracked)], check=True
        )
        self.assertEqual(set(MODULE.canonical_docs()), {tracked, untracked})

    def test_new_crate_readme_is_checked_for_stale_product_naming(self) -> None:
        self.make_crate("crates/future-helper", "# Helper\nUses lab-runtime.\n")
        failures: list[str] = []
        for path in MODULE.canonical_docs():
            MODULE.validate_stale_tokens(path, failures)
        self.assertTrue(
            any(
                "crates/future-helper/README.md" in failure
                and "stale product naming" in failure
                for failure in failures
            ),
            failures,
        )

    def test_identical_crate_readmes_are_rejected(self) -> None:
        self.make_crate("crates/first-runtime", "# Copied documentation\n")
        self.make_crate("crates/second-runtime", "# Copied documentation\n")
        failures: list[str] = []
        MODULE.validate_duplicates(MODULE.canonical_docs(), failures)
        self.assertTrue(
            any(
                "duplicate canonical product docs" in failure
                and "crates/first-runtime/README.md" in failure
                and "crates/second-runtime/README.md" in failure
                for failure in failures
            ),
            failures,
        )

    def test_nested_readmes_and_separate_workspaces_stay_outside_scope(self) -> None:
        self.make_crate("crates/example", "# Crate overview\n")
        nested = self.root / "crates/example/src/pages/README.md"
        nested.parent.mkdir(parents=True)
        nested.write_text("# Nested asset notes\n", encoding="utf-8")
        verification = self.make_crate(
            "tools/verification/crates/example", "# Verification package\n"
        )
        no_manifest = self.root / "crates/not-a-package/README.md"
        no_manifest.parent.mkdir()
        no_manifest.write_text("# Other notes\n", encoding="utf-8")
        inventory = MODULE.canonical_docs()
        for path in (nested, verification, no_manifest):
            with self.subTest(path=path.relative_to(self.root)):
                self.assertNotIn(path, inventory)

    def test_git_ignored_crate_readme_is_not_audited(self) -> None:
        (self.root / ".gitignore").write_text("crates/ignored/\n", encoding="utf-8")
        self.make_crate("crates/ignored", "# Ignored fixture\nUses lab-runtime.\n")
        self.assertEqual(MODULE.canonical_docs(), [])

    def test_symlinked_crate_readme_is_not_a_second_authored_document(self) -> None:
        readme = self.make_crate("crates/example", "# Original\n")
        target = self.root / "reference.md"
        target.write_text(readme.read_text(encoding="utf-8"), encoding="utf-8")
        readme.unlink()
        readme.symlink_to("../../reference.md")
        self.assertEqual(MODULE.canonical_docs(), [])


class ProductDocsReadinessCodeTests(unittest.TestCase):
    """Edit copies of the real sources and docs, so the parsing is exercised as well."""

    DOCTOR = "docs/services/DOCTOR.md"
    RUNTIME = "crates/labby/src/runtime_health.rs"
    HEALTH = "crates/labby/src/api/health.rs"
    CONFIG = "crates/labby/src/composition/config_check.rs"
    SYSTEM = "crates/labby/src/dispatch/doctor/system.rs"
    SERVE = "crates/labby/src/cli/serve.rs"

    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        for name in (
            self.DOCTOR, self.RUNTIME, self.HEALTH, self.CONFIG, self.SYSTEM, self.SERVE,
            "docs/services/SETUP.md", "docs/runtime/HOST_GATEWAY.md",
        ):
            target = self.root / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes((MODULE.ROOT / name).read_bytes())
        root_patch = patch.object(MODULE, "ROOT", self.root)
        root_patch.start()
        self.addCleanup(root_patch.stop)

    def failures_after(self, name: str, old: str, new: str) -> list[str]:
        path = self.root / name
        original = path.read_text(encoding="utf-8")
        self.assertIn(old, original)
        path.write_text(original.replace(old, new, 1), encoding="utf-8")
        failures: list[str] = []
        MODULE.validate_readiness_codes(failures)
        path.write_text(original, encoding="utf-8")
        return failures

    def test_repository_documents_every_code(self) -> None:
        failures: list[str] = []
        MODULE.validate_readiness_codes(failures)
        self.assertEqual(failures, [])

    def test_new_codes_need_a_documentation_row(self) -> None:
        constant = 'pub(crate) const ARTIFACTS_UNAVAILABLE: &str ='
        guard = 'problems.push(ConfigProblem {\n            code: "host_validation_disabled",'
        problem = 'problems.push(ConfigProblem {{ code: "new_code", fatal: {}, message: String::new() }});\n        '
        for name, old, new, heading in (
            (self.RUNTIME, constant, f'pub(crate) const NEW: &str =\n    "new_code";\n{constant}', "Readiness"),
            (self.HEALTH, "    degraded\n}", '    degraded.push("new_code".to_owned());\n    degraded\n}', "Readiness"),
            (self.CONFIG, guard, problem.format("false") + guard, "Readiness"),
            (self.CONFIG, guard, problem.format("true") + guard, "Configuration"),
        ):
            with self.subTest(name=name, heading=heading):
                self.assertEqual(
                    self.failures_after(name, old, new),
                    [f"{self.DOCTOR}: {heading} codes table omits `new_code`"],
                )

    def test_reformatted_sources_give_the_same_codes(self) -> None:
        constant = 'pub(crate) const ARTIFACTS_UNAVAILABLE: &str = "artifacts_unavailable";'
        guard = 'code: "host_validation_disabled",\n            fatal: false,'
        for name, old, new in (
            (self.RUNTIME, constant, constant.replace("= ", "=\n    ")),
            (self.RUNTIME, constant, constant.replace("&str", "&'static str")),
            (self.CONFIG, guard, 'fatal: false,\n            code: "host_validation_disabled",'),
            (self.CONFIG, guard, 'code:\n                "host_validation_disabled", fatal:  false,'),
            (self.CONFIG, "fn validate_runtime_guards(", "pub(crate) fn validate_runtime_guards("),
        ):
            with self.subTest(new=new):
                self.assertEqual(self.failures_after(name, old, new), [])

    def test_product_code_after_a_unit_test_module_is_read(self) -> None:
        old = "/// Render an error and every"
        module = '#[cfg(test)]\nmod early {\n    const A: &str = "test_code";\n}\n'
        self.assertEqual(
            self.failures_after(self.RUNTIME, old, f'{module}const LATE: &str = "late_code";\n{old}'),
            [f"{self.DOCTOR}: Readiness codes table omits `late_code`"],
        )

    def test_codes_are_declared_where_the_check_reads_them(self) -> None:
        call = "health.record_degraded(crate::runtime_health::ARTIFACTS_UNAVAILABLE, detail.clone());"
        for new, expected in (
            ('health.record_degraded(\n                "new_code",\n                detail.clone(),\n            );',
             'record_degraded("new_code") must use a constant from runtime_health.rs'),
            ("health.record_degraded(crate::other::NEW_CODE, detail.clone());",
             "record_degraded(crate::other::NEW_CODE) must use a constant from runtime_health.rs"),
            ("health.record_degraded(ARTIFACTS_UNAVAILABLE, detail.clone());", None),
            ('let extra = ConfigProblem {\n    code: "new_code",\n    fatal: false,\n};',
             "build ConfigProblem only in composition/config_check.rs"),
        ):
            with self.subTest(new=new):
                self.assertEqual(
                    self.failures_after(self.SERVE, call, new),
                    [] if expected is None else [f"{self.SERVE}: {expected}"],
                )

    def test_codes_in_comments_and_unit_tests_are_not_emitted(self) -> None:
        for old, new in (
            ("pub(crate) const ARTIFACTS", '// const OLD: &str = "old_code";\npub(crate) const ARTIFACTS'),
            ("    use super::*;", '    use super::*;\n    const FIXTURE: &str = "fixture_code";'),
        ):
            with self.subTest(new=new):
                self.assertEqual(self.failures_after(self.RUNTIME, old, new), [])

    def test_documented_code_must_be_emitted(self) -> None:
        self.assertEqual(
            self.failures_after(self.DOCTOR, "| `access_blocked` |", "| `gone_code` |"),
            [
                f"{self.DOCTOR}: Readiness codes table omits `access_blocked`",
                f"{self.DOCTOR}: Readiness codes table lists `gone_code`, which Labby never emits",
            ],
        )

    def test_documented_check_ids_must_be_emitted(self) -> None:
        for check in ("subsystem:<code>", "config:startup-validation", "capability:gone_code"):
            with self.subTest(check=check):
                failures = self.failures_after(
                    "docs/runtime/HOST_GATEWAY.md", "`capability:<code>`", f"`{check}`"
                )
                self.assertEqual(len(failures), 1, failures)
                self.assertIn(f"doctor never emits the check id {check}", failures[0])


class ProductDocsInstructionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        self.root_patch = patch.object(MODULE, "ROOT", self.root)
        self.root_patch.start()
        self.addCleanup(self.root_patch.stop)
        self.make_scope(self.root)

    def make_scope(self, directory: Path) -> None:
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "AGENTS.md").write_text(f"# Instructions for {directory.name}\n", encoding="utf-8")
        for name in ("CLAUDE.md", "GEMINI.md"):
            (directory / name).symlink_to("AGENTS.md")

    def failures(self) -> list[str]:
        failures: list[str] = []
        MODULE.validate_instruction_symlinks(failures)
        return failures

    def test_valid_root_and_nested_scopes(self) -> None:
        self.make_scope(self.root / "crates" / "example")
        self.assertEqual(self.failures(), [])

    def test_reversed_topology_is_rejected(self) -> None:
        (self.root / "CLAUDE.md").unlink()
        (self.root / "AGENTS.md").rename(self.root / "CLAUDE.md")
        (self.root / "AGENTS.md").symlink_to("CLAUDE.md")
        self.assertTrue(any("regular file" in failure for failure in self.failures()))

    def test_missing_canonical_with_orphan_alias_is_rejected(self) -> None:
        self.make_scope(self.root / "nested")
        (self.root / "nested" / "AGENTS.md").unlink()
        self.assertTrue(any("nested/AGENTS.md" in failure for failure in self.failures()))

    def test_root_is_required_even_without_any_instruction_files(self) -> None:
        for name in ("AGENTS.md", "CLAUDE.md", "GEMINI.md"):
            (self.root / name).unlink()
        self.assertEqual(len(self.failures()), 3)

    def test_empty_canonical_is_rejected(self) -> None:
        (self.root / "AGENTS.md").write_text(" \n", encoding="utf-8")
        self.assertTrue(any("must not be empty" in failure for failure in self.failures()))

    def test_copied_alias_is_rejected(self) -> None:
        alias = self.root / "CLAUDE.md"
        alias.unlink()
        alias.write_text("# Divergent copy\n", encoding="utf-8")
        self.assertTrue(any("CLAUDE.md: missing symlink" in failure for failure in self.failures()))

    def test_wrong_and_absolute_alias_targets_are_rejected(self) -> None:
        alias = self.root / "GEMINI.md"
        for target in ("CLAUDE.md", str(self.root / "AGENTS.md"), "./AGENTS.md", "missing.md"):
            with self.subTest(target=target):
                alias.unlink()
                alias.symlink_to(target)
                self.assertTrue(any("expected symlink target AGENTS.md" in failure for failure in self.failures()))

    def test_ignored_worktrees_and_private_overrides_are_not_audited(self) -> None:
        (self.root / ".gitignore").write_text(".worktrees/\ntarget/\nAGENTS.override.md\n", encoding="utf-8")
        for prefix in (".worktrees/other", "target/build"):
            directory = self.root / prefix
            directory.mkdir(parents=True)
            (directory / "CLAUDE.md").write_text("# Other checkout\n", encoding="utf-8")
        (self.root / "AGENTS.override.md").write_text("private", encoding="utf-8")
        self.assertEqual(self.failures(), [])
        self.assertEqual(set(MODULE.canonical_docs()), {self.root / "AGENTS.md"})
        self.assertFalse(any(p.name == "AGENTS.override.md" for p in MODULE.repository_paths()))

    def test_tracked_private_instructions_are_rejected_even_when_ignored(self) -> None:
        names = ("AGENTS.override.md", "CLAUDE.local.md", "AGENTS.local.md", "AGENTS.md.local", "CLAUDE.md.local")
        (self.root / ".gitignore").write_text("\n".join(names) + "\n", encoding="utf-8")
        for name in names:
            (self.root / name).write_text("private fixture", encoding="utf-8")
        subprocess.run(["git", "-C", str(self.root), "add", "-f", "--", *names], check=True)
        self.assertEqual(len(self.failures()), len(names))
        self.assertTrue(all("private instructions must remain" in failure for failure in self.failures()))

    def test_unignored_private_instructions_are_rejected_before_staging(self) -> None:
        (self.root / "AGENTS.override.md").write_text("private fixture", encoding="utf-8")
        self.assertTrue(any("private instructions must remain" in failure for failure in self.failures()))

    def test_protected_history_is_excluded_even_when_tracked(self) -> None:
        for prefix in ("docs/sessions", "docs/superpowers", "docs/archive"):
            directory = self.root / prefix
            directory.mkdir(parents=True)
            (directory / "CLAUDE.md").write_text("# Historical\n[old](missing.md)\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(self.root), "add", "docs"], check=True)
        self.assertEqual(self.failures(), [])
        self.assertFalse(any("docs" in p.relative_to(self.root).parts for p in MODULE.repository_paths()))

    def test_canonical_inventory_contains_agents_once_not_aliases(self) -> None:
        subprocess.run(["git", "-C", str(self.root), "add", "AGENTS.md", "CLAUDE.md", "GEMINI.md"], check=True)
        self.assertEqual(MODULE.canonical_docs(), [self.root / "AGENTS.md"])

    def test_untracked_new_canonical_scope_is_checked(self) -> None:
        directory = self.root / "new-scope"
        directory.mkdir()
        (directory / "AGENTS.md").write_text("# New\n", encoding="utf-8")
        self.assertEqual(len(self.failures()), 2)
        self.assertIn(directory / "AGENTS.md", MODULE.canonical_docs())

    def test_broken_canonical_instruction_link_is_checked(self) -> None:
        agents = self.root / "AGENTS.md"
        agents.write_text("# Guide\n[broken](missing.md)\n", encoding="utf-8")
        failures: list[str] = []
        for path in MODULE.canonical_docs():
            MODULE.validate_links(path, failures)
        self.assertTrue(any("missing local link target" in failure for failure in failures))

    def budget_failures(self) -> list[str]:
        failures: list[str] = []
        MODULE.validate_instruction_budgets(failures)
        return failures

    def test_root_character_budget_boundary(self) -> None:
        root = self.root / "AGENTS.md"
        root.write_text("x" * 7900)
        self.assertEqual(self.budget_failures(), [])
        root.write_text("x" * 7901)
        self.assertTrue(any("7900-character" in item for item in self.budget_failures()))

    def test_root_character_count_is_not_utf8_byte_count(self) -> None:
        (self.root / "AGENTS.md").write_text("é" * 7900, encoding="utf-8")
        self.assertEqual(self.budget_failures(), [])

    def test_nested_budget_counts_all_ancestors_and_separators(self) -> None:
        self.make_scope(self.root / "one")
        self.make_scope(self.root / "one/two")
        (self.root / "AGENTS.md").write_text("x" * 7900)
        (self.root / "one/AGENTS.md").write_text("x" * 10000)
        leaf = self.root / "one/two/AGENTS.md"
        leaf.write_text("x" * (32768 - 7900 - 10000 - 4))
        self.assertEqual(self.budget_failures(), [])
        leaf.write_text(leaf.read_text() + "x")
        self.assertTrue(any("one/two/AGENTS.md" in item for item in self.budget_failures()))

    def test_nested_budget_uses_utf8_bytes(self) -> None:
        self.make_scope(self.root / "unicode")
        (self.root / "unicode/AGENTS.md").write_text("é" * 17000, encoding="utf-8")
        self.assertTrue(any("UTF-8 bytes" in item for item in self.budget_failures()))

    def test_sibling_instructions_are_not_combined(self) -> None:
        for name in ("one", "two"):
            self.make_scope(self.root / name)
            (self.root / name / "AGENTS.md").write_text("x" * 25000)
        self.assertEqual(self.budget_failures(), [])

    def test_budget_excludes_ignored_private_and_protected_files(self) -> None:
        (self.root / ".gitignore").write_text(".worktrees/\nAGENTS.override.md\n")
        for name in (".worktrees/other", "docs/sessions"):
            self.make_scope(self.root / name)
            (self.root / name / "AGENTS.md").write_bytes(bytes([255]))
        (self.root / "AGENTS.override.md").write_bytes(bytes([255]))
        self.assertEqual(self.budget_failures(), [])

    def test_invalid_utf8_has_an_actionable_failure(self) -> None:
        (self.root / "AGENTS.md").write_bytes(bytes([255]))
        self.assertTrue(any("must be UTF-8" in item for item in self.budget_failures()))

    def test_git_inventory_failure_is_not_silently_ignored(self) -> None:
        with patch.object(MODULE.subprocess, "check_output", side_effect=subprocess.CalledProcessError(128, "git")):
            with self.assertRaises(subprocess.CalledProcessError):
                MODULE.repository_paths()


class ProductDocsSnippetExampleTests(unittest.TestCase):
    GUIDE = "docs/snippets/README.md"
    TABLE = (
        "\n## Built-in Snippet Upstreams\n\n| Snippet | Upstream namespaces |\n| --- | --- |\n"
        "| [pulse](pulse.md) | `time`, `log-store` |\n| [hosts](hosts.md) | `shell`, twice |\n\n"
        "## Next\n\n| [other](other.md) | `not-an-upstream` |\n"
    )
    ADD = "```bash\nlabby snippet add hello --code 'async () => 1'\n```\n"

    def failures(self, readme: str = "", table: str = TABLE) -> list[str]:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            pages = {
                "README.md": readme,
                "docs/dev/CODE_MODE.md": "",
                self.GUIDE: table,
                "docs/snippets/pulse.md": (
                    "---\nname: pulse\ntools: [\"time::now\", 'log-store::search']\ntags: [a]\n---\n"
                    'await callTool("undeclared::tool")\n'
                ),
                "docs/snippets/pulse.test.json": "{}",
                "docs/snippets/hosts.md": "---\nname: hosts\ntools:\n  - shell::Bash\n  - shell::Read\n---\n",
            }
            for name, text in pages.items():
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text(text, encoding="utf-8")
            found: list[str] = []
            with patch.object(MODULE, "ROOT", root):
                MODULE.validate_snippet_examples(found)
            return found

    def test_introductory_examples_use_shipped_or_documented_snippets(self) -> None:
        failures: list[str] = []
        MODULE.validate_snippet_examples(failures)
        self.assertEqual(failures, [], "\n".join(failures))

    def test_built_in_created_and_unsaved_snippets_are_accepted(self) -> None:
        for example in (
            "`labby snippet get pulse` and `labby --json snippet test pulse --live`",
            "`labby snippet run <name>`, `labby snippet list` and `labby snippet test --all`",
            "`labby snippet validate draft --file draft.md` and `labby snippet validate draft --code=x`",
            "`codemode.run(name, input)` and `codemode.run('pulse')`",
            self.ADD + "`labby snippet run hello --param name=Ada` and `codemode.run(\"hello\", {})`",
        ):
            with self.subTest(example=example):
                self.assertEqual(self.failures(example), [])

    def test_unknown_snippet_names_are_reported_with_their_line(self) -> None:
        for example in (
            "`labby snippet get hello`",
            "`labby snippet run --json hello`",
            "`labby --json snippet test hello`",
            "`labby snippet validate hello`",
            "`codemode.run('hello', {})`",
            '{ "code": "async () => codemode.run(\\"hello\\", {})" }',
        ):
            with self.subTest(example=example):
                self.assertEqual(
                    self.failures(f"Intro.\n\n{example}\n"),
                    ["README.md:3: snippet 'hello' is neither built in nor created earlier on the page"],
                )

    def test_a_snippet_must_be_created_before_its_first_use(self) -> None:
        found = self.failures("`labby snippet run hello`\n" + self.ADD + "`labby snippet run hello`\n")
        self.assertEqual([failure.split(": ")[0] for failure in found], ["README.md:1"])

    def test_upstream_table_matches_the_built_in_declarations(self) -> None:
        for before, after, snippet in (
            ("`time`, ", "", "pulse"),
            ("`shell`", "`shell`, `extra`", "hosts"),
            ("| [hosts](hosts.md) | `shell`, twice |\n", "", "hosts"),
            ("| [hosts]", "| [retired](retired.md) | `shell` |\n| [hosts]", "retired"),
        ):
            with self.subTest(snippet=snippet, after=after):
                found = self.failures(table=self.TABLE.replace(before, after))
                self.assertEqual(len(found), 1, found)
                self.assertIn(f"for {snippet!r}", found[0])


class ProductDocsJustRecipeTests(unittest.TestCase):
    JUSTFILE = (
        'profile := "fast"\nset shell := ["bash"]\nexport TOKEN := "a:b"\n\n'
        "# Run note: this comment names no recipe\n"
        'build: _prepare\n    just link\n    echo indented:\n\n'
        '@link-bin mode="a:b" *ARGS:\n    true\n\n_prepare:\n    true\n\nalias b := build\n'
    )

    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        root_patch = patch.object(MODULE, "ROOT", self.root)
        root_patch.start()
        self.addCleanup(root_patch.stop)
        self.write("Justfile", self.JUSTFILE)

    def write(self, relative_path: str, text: str) -> None:
        path = self.root / relative_path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def failures(self) -> list[str]:
        found: list[str] = []
        MODULE.validate_documented_just_recipes(found)
        return found

    def test_existing_recipes_and_ordinary_prose_are_accepted(self) -> None:
        self.write(
            "AGENTS.md",
            "Use `just build`, `just b`, `just`, `just --list`, `just <recipe>` or `just profile=x build`.\n"
            "```bash\njust build # compile\njust _prepare\njust link-bin -- --flag \\\n  value\n```\n"
            "It takes just one step,\njust to be sure.\n```text\njust an aside\n```\n",
        )
        self.assertEqual(self.failures(), [])

    def test_names_that_are_not_recipes_are_reported(self) -> None:
        self.write(
            "AGENTS.md",
            "Run `just gone -- --url\nvalue`.\n```sh\njust build && just missing\n```\n"
            "~~~sh\nLEVEL=x just absent\n~~~\n`just mode=y lost`\n",
        )
        self.write("docs/guide.md", "".join(
            f"`just {name}`\n" for name in ("profile", "shell", "link", "echo")
        ))
        self.assertEqual(
            self.failures(),
            [
                "AGENTS.md:4: just missing is not a Justfile recipe",
                "AGENTS.md:7: just absent is not a Justfile recipe",
                "AGENTS.md:1: just gone is not a Justfile recipe",
                "AGENTS.md:9: just lost is not a Justfile recipe",
                "docs/guide.md:1: just profile is not a Justfile recipe",
                "docs/guide.md:2: just shell is not a Justfile recipe",
                "docs/guide.md:3: just link is not a Justfile recipe",
                "docs/guide.md:4: just echo is not a Justfile recipe",
            ],
        )

    def test_a_longer_fence_hides_only_its_own_body(self) -> None:
        self.write(
            "AGENTS.md",
            "````md\n```bash\njust sample\n```\n````\nRun `just gone`.\n"
            "```sh\njust missing\n`````\n`just after`\n```code``` starts a line.\n`just last`\n"
            "```sh\njust build\n```\n"
            "~~~~md\n~~~sh\njust sample\n~~~\n~~~~\n`just final`\n~~~sh\njust build\n~~~\n",
        )
        self.assertEqual(
            self.failures(),
            [
                "AGENTS.md:8: just missing is not a Justfile recipe",
                "AGENTS.md:6: just gone is not a Justfile recipe",
                "AGENTS.md:10: just after is not a Justfile recipe",
                "AGENTS.md:12: just last is not a Justfile recipe",
                "AGENTS.md:21: just final is not a Justfile recipe",
            ],
        )

    def test_linked_copies_and_other_file_types_are_not_read(self) -> None:
        self.write("AGENTS.md", "`just gone`\n")
        (self.root / "CLAUDE.md").symlink_to("AGENTS.md")
        (self.root / "docs").mkdir()
        (self.root / "docs/linked.md").symlink_to("../AGENTS.md")
        self.write("docs/notes.txt", "`just gone`\n")
        self.write("docs/page.mdx", "`just gone`\n")
        self.assertEqual(
            self.failures(),
            [f"{name}:1: just gone is not a Justfile recipe" for name in ("AGENTS.md", "docs/page.mdx")],
        )

    def test_current_documentation_is_checked_and_dated_records_are_not(self) -> None:
        checked = (
            "README.md", "crates/x/src/AGENTS.md", "docs/dev/NOTES.md", "docs/services/A.md",
            "plugins/labby/.apm/skills/s/SKILL.md", "tools/verification/README.md",
        )
        dated = (
            "CHANGELOG.md", "docs/archive/A.md", "docs/plans/A.md", "docs/sessions/A.md",
            "docs/superpowers/A.md", "plugins/labby/codex/skills/s/SKILL.md",
        )
        for name in (*checked, *dated):
            self.write(name, "`just gone`\n")
        self.assertEqual(
            self.failures(), [f"{name}:1: just gone is not a Justfile recipe" for name in checked]
        )

    def test_the_command_line_check_reports_missing_recipes(self) -> None:
        errors = io.StringIO()
        with (
            patch.object(MODULE, "ROOT", SCRIPT.parents[1]),
            patch.object(MODULE, "documented_cli_invocations", return_value=[(1, ["gone"])]),
            contextlib.redirect_stderr(errors),
        ):
            self.assertEqual(MODULE.main(), 1)
        self.assertIn("README.md:1: just gone is not a Justfile recipe", errors.getvalue())


if __name__ == "__main__":
    unittest.main()
