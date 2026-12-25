"""Regression coverage for CLI examples checked against generated Clap help."""

import contextlib
import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    "product_docs", Path(__file__).resolve().parents[1] / "check-product-docs.py"
)
PRODUCT_DOCS = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PRODUCT_DOCS)


class ShippedCliOptionsTests(unittest.TestCase):
    def test_aliases_and_repeated_flags_are_accepted_but_unknown_flags_are_not(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            help_path = root / "docs/generated/cli-help.md"
            help_path.parent.mkdir(parents=True)
            help_path.write_text(
                "## `labby`\n\n```text\nOptions:\n"
                "  -h, --help\n          Print help\n"
                "  -v, --verbose...\n          Repeat for detail\n"
                "      --json\n          JSON output\n```\n",
                encoding="utf-8",
            )
            skill = root / "plugins/labby/.apm/skills/using-labby/SKILL.md"
            skill.parent.mkdir(parents=True)
            skill.write_text(
                "```bash\nlabby -h\nlabby --help\nlabby -v\n"
                "labby --verbose\nlabby --json\nlabby --unknown\n```\n",
                encoding="utf-8",
            )
            failures = []
            with patch.object(PRODUCT_DOCS, "ROOT", root):
                PRODUCT_DOCS.validate_shipped_skill_cli_examples(failures)
            self.assertEqual(len(failures), 1, failures)
            self.assertIn("--unknown is not accepted by labby", failures[0])


class DocumentedCliCommandsTests(unittest.TestCase):
    HELP = (
        "## `labby`\n\n```text\nOptions:\n      --context <CONTEXT>\n  -h, --help\n```\n"
        "## `labby logs`\n\n```text\nOptions:\n  -n, --lines <LINES>\n  -v, --verbose...\n      --json\n```\n"
        "## `labby logs journal`\n\n```text\nOptions:\n  -f, --follow\n```\n"
        "## `labby server`\n\n```text\nOptions:\n  -h, --help\n```\n"
        "## `labby server get`\n\n```text\nArguments:\n  <NAME>\n```\n"
        "## `labby server list`\n\n```text\nOptions:\n      --json\n```\n"
        "## `labby server set`\n\n```text\nArguments:\n  <NAME>\n\n"
        "Options:\n      --arg <ARGS>\n      --env <NAME>\n```\n"
        "## `labby proxy`\n\n```text\nArguments:\n  [COMMAND]...\n\nOptions:\n      --port <PORT>\n```\n"
    )
    GROUPS = (
        "## Resource groups\n\n| Group | Use |\n| --- | --- |\n| `logs`, `proxy`, `server` | All. |\n"
    )

    def failures(self, cli: str, upstream: str = "") -> list[str]:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name, text in (
                ("docs/generated/cli-help.md", self.HELP),
                ("docs/surfaces/CLI.md", cli),
                ("docs/services/UPSTREAM.md", upstream),
            ):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text, encoding="utf-8")
            found: list[str] = []
            with patch.object(PRODUCT_DOCS, "ROOT", root):
                PRODUCT_DOCS.validate_documented_cli_commands(found)
            return found

    def test_current_commands_are_accepted(self):
        fence = (
            "```bash\nlabby --help\nlabby logs -n 5 --json # recent\nlabby logs journal --follow\n"
            "labby --context home server get docs\n"
            "printf '%s\\n' \"$TOKEN\" | labby server set docs --arg=-y --arg --stdio \\\n"
            "  --env TOKEN < ./input\nlabby server list && labby server get -- --odd\n"
            "labby logs -vv -n5 2>/dev/null\nlabby logs -n a:b\nlabby server get -\nlabby proxy --port 1 child --child-flag\n```\n"
        )
        prose = (
            "`labby RESOURCE ACTION [NAME]`, `labby server get|list`, `labby server get <NAME>`\n"
            "```text\nlabby plugin was once `labby plugin`\n```\n"
        )
        self.assertEqual(self.failures(self.GROUPS + fence, prose), [])

    def test_commands_absent_from_the_generated_help_are_reported(self):
        cli = (
            self.GROUPS.replace("`logs`, `proxy`, `server`", "`logs`, `plugin`")
            + "```bash\nlabby logs journal --container labby --follow\nlabby logs --lines 5 extra\n"
            "printf x | labby plugin list\n```\n"
        )
        upstream = "First line.\n`labby server list|show` and\n`labby server\nget docs --json`\n"
        self.assertEqual(
            self.failures(cli, upstream),
            [
                "docs/services/UPSTREAM.md:2: show is not a command or operand of labby server",
                "docs/services/UPSTREAM.md:3: --json is not accepted by labby server get",
                "docs/surfaces/CLI.md:7: --container is not accepted by labby logs journal",
                "docs/surfaces/CLI.md:8: extra is not a command or operand of labby logs",
                "docs/surfaces/CLI.md:9: plugin is not a command or operand of labby",
                "docs/surfaces/CLI.md: resource groups list unknown command plugin",
                "docs/surfaces/CLI.md: resource groups omit labby proxy",
                "docs/surfaces/CLI.md: resource groups omit labby server",
            ],
        )

    def test_commands_behind_a_prefix_or_a_fragment_are_checked(self):
        cli = (
            self.GROUPS
            + "```sh\nLEVEL=debug sudo labby plugin\nID=$(labby plugin)\nlabby server get a#b --bogus\n"
            "labby logs -xn 5 # don't\nlabby proxy --bogus child\n```\n"
        )
        upstream = "`LEVEL=debug sudo labby plugin`, `labby\nplugin` and `labby\nRESOURCE ACTION`\n"
        self.assertEqual(
            self.failures(cli, upstream),
            [
                "docs/services/UPSTREAM.md:1: plugin is not a command or operand of labby",
                "docs/services/UPSTREAM.md:1: plugin is not a command or operand of labby",
                "docs/surfaces/CLI.md:7: plugin is not a command or operand of labby",
                "docs/surfaces/CLI.md:8: plugin is not a command or operand of labby",
                "docs/surfaces/CLI.md:9: --bogus is not accepted by labby server get",
                "docs/surfaces/CLI.md:10: -x is not accepted by labby logs",
                "docs/surfaces/CLI.md:11: --bogus is not accepted by labby proxy",
            ],
        )

    def test_every_shell_fence_and_command_spelling_is_checked(self):
        cli = (
            self.GROUPS
            + "```shell\n$ labby logs -n5 \\\n  --one\nlabby logs --json --two 'open\n```\n"
            "```console\n$ labby server get -- --odd; labby logs --three\n```\n"
            "`labby server get <NAME> --four`\n"
        )
        self.assertEqual(
            self.failures(cli),
            [
                "docs/surfaces/CLI.md:7: --one is not accepted by labby logs",
                "docs/surfaces/CLI.md:9: --two is not accepted by labby logs",
                "docs/surfaces/CLI.md:12: --three is not accepted by labby logs",
                "docs/surfaces/CLI.md:14: --four is not accepted by labby server get",
            ],
        )

    def test_the_command_line_check_reports_documented_commands(self):
        errors = io.StringIO()
        with (
            patch.object(PRODUCT_DOCS, "cli_argument_error", return_value="no such command"),
            contextlib.redirect_stderr(errors),
        ):
            self.assertEqual(PRODUCT_DOCS.main(), 1)
        self.assertRegex(errors.getvalue(), r"docs/surfaces/CLI\.md:\d+: no such command")

    def test_missing_resource_group_table_is_reported(self):
        self.assertEqual(
            self.failures(""),
            [
                "docs/surfaces/CLI.md: resource groups omit labby logs",
                "docs/surfaces/CLI.md: resource groups omit labby proxy",
                "docs/surfaces/CLI.md: resource groups omit labby server",
            ],
        )


class DocumentedJustRecipesTests(unittest.TestCase):
    JUSTFILE = (
        'set shell := ["bash", "-c"]\nprofile := "release"\nalias t := test\n\n'
        "@check:\n    cargo check\ntest: check\n    echo inner: done\n"
        'view item="base:one":\n    true\n_private *ARGS: test\n    true\n'
    )

    def failures(self, text: str) -> list[str]:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Justfile").write_text(self.JUSTFILE, encoding="utf-8")
            page = root / "guide.md"
            page.write_text(text, encoding="utf-8")
            found: list[str] = []
            with patch.object(PRODUCT_DOCS, "ROOT", root):
                PRODUCT_DOCS.validate_documented_just_recipes([page], found)
            return found

    def test_recipes_aliases_and_plain_prose_are_accepted(self):
        text = (
            "```bash\njust\njust --list\njust check && just t # both\nCI=1 just profile=dev view button\n"
            "just _private --flag\n```\n`just <recipe>`, `just check|test`, `just ...`; just to be clear.\n"
            "```text\njust gone\n```\n"
        )
        self.assertEqual(self.failures(text), [])

    def test_names_that_are_not_recipes_are_reported(self):
        text = (
            "- `just smoke -- --app-url https://lab.example.com --mcp-url\n  https://mcp.example.com`\n"
            "```sh\n$ just check; just gone\njust profile\njust echo\njust set\njust chec\n```\n"
        )
        self.assertEqual(
            self.failures(text),
            [
                "guide.md:4: gone is not a recipe in the Justfile",
                "guide.md:5: profile is not a recipe in the Justfile",
                "guide.md:6: echo is not a recipe in the Justfile",
                "guide.md:7: set is not a recipe in the Justfile",
                "guide.md:8: chec is not a recipe in the Justfile",
                "guide.md:1: smoke is not a recipe in the Justfile",
            ],
        )

    def test_the_command_line_check_reports_documented_recipes(self):
        errors = io.StringIO()
        original = Path.read_text

        def without_docs_check(path, *args, **kwargs):
            text = original(path, *args, **kwargs)
            return text.replace("\ndocs-check:", "\nother:") if path.name == "Justfile" else text

        with (
            patch.object(Path, "read_text", without_docs_check),
            contextlib.redirect_stderr(errors),
        ):
            self.assertEqual(PRODUCT_DOCS.main(), 1)
        self.assertRegex(errors.getvalue(), r"AGENTS\.md:\d+: docs-check is not a recipe in the Justfile")


if __name__ == "__main__":
    unittest.main()
