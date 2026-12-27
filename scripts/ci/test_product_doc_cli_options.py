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
    def failures(self, example: str) -> list[str]:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            help_path = root / "docs/generated/cli-help.md"
            help_path.parent.mkdir(parents=True)
            help_path.write_text(
                "## `labby`\n\n```text\nOptions:\n"
                "  -h, --help\n          Print help\n"
                "  -v, --verbose...\n          Repeat for detail\n"
                "      --json\n          JSON output\n```\n"
                "## `labby logs`\n\n```text\nOptions:\n  -h, --help\n```\n"
                "## `labby logs journal`\n\n```text\nOptions:\n  -f, --follow\n```\n"
                "## `labby server`\n\n```text\nOptions:\n  -h, --help\n```\n"
                "## `labby server get`\n\n```text\nArguments:\n  <NAME>\n```\n",
                encoding="utf-8",
            )
            skill = root / "plugins/labby/.apm/skills/using-labby/SKILL.md"
            skill.parent.mkdir(parents=True)
            skill.write_text(example, encoding="utf-8")
            failures = []
            with patch.object(PRODUCT_DOCS, "ROOT", root):
                PRODUCT_DOCS.validate_shipped_skill_cli_examples(failures)
            return failures

    def test_aliases_and_repeated_flags_are_accepted_but_unknown_flags_are_not(self):
        failures = self.failures(
            "```bash\nlabby -h\nlabby --help\nlabby -v\n"
            "labby --verbose\nlabby --json\nlabby --unknown\n```\n"
        )
        self.assertEqual(
            failures,
            ["plugins/labby/.apm/skills/using-labby/SKILL.md:7: --unknown is not accepted by labby"],
        )

    def test_unknown_subcommand_is_reported(self):
        self.assertEqual(
            self.failures("```bash\nlabby deploy now\n```\n"),
            [
                "plugins/labby/.apm/skills/using-labby/SKILL.md:2: "
                "deploy is not a command or operand of labby",
            ],
        )

    def test_extra_argument_on_a_command_without_operands_is_reported(self):
        self.assertEqual(
            self.failures("```bash\nlabby logs journal extra\n```\n"),
            [
                "plugins/labby/.apm/skills/using-labby/SKILL.md:2: "
                "extra is not a command or operand of labby logs journal",
            ],
        )

    def test_other_shell_fences_are_checked(self):
        self.assertEqual(
            self.failures(
                "```sh\nlabby --bogus2\n```\n"
                "~~~shell\nlabby logs journal --bogus3\n~~~\n"
                "```console\n$ labby logs journal --bogus4\n```\n"
            ),
            [
                "plugins/labby/.apm/skills/using-labby/SKILL.md:2: --bogus2 is not accepted by labby",
                "plugins/labby/.apm/skills/using-labby/SKILL.md:5: --bogus3 is not accepted by labby logs journal",
                "plugins/labby/.apm/skills/using-labby/SKILL.md:8: --bogus4 is not accepted by labby logs journal",
            ],
        )

    def test_invalid_shell_quoting_is_reported(self):
        self.assertEqual(
            self.failures("```bash\nlabby logs journal 'unclosed\n```\n"),
            ["plugins/labby/.apm/skills/using-labby/SKILL.md:2: invalid shell example: No closing quotation"],
        )

    def test_inline_commands_are_skipped(self):
        self.assertEqual(self.failures("Use `labby logs ...` or `labby deploy`.\n"), [])

    def test_other_fences_are_skipped(self):
        self.assertEqual(self.failures("```text\nlabby deploy\n```\n"), [])

    def test_an_unclosed_fence_is_checked_to_the_end_of_the_file(self):
        self.assertEqual(
            self.failures("```bash\nlabby logs\n```\n```bash\nlabby --one\nlabby --two"),
            [
                "plugins/labby/.apm/skills/using-labby/SKILL.md:5: --one is not accepted by labby",
                "plugins/labby/.apm/skills/using-labby/SKILL.md:6: --two is not accepted by labby",
            ],
        )

    def test_console_output_is_not_a_command(self):
        self.assertEqual(
            self.failures(
                "```console\n$ labby logs \\\n  --one\nlabby is healthy\n```\n```console\nlabby --two\n```\n"
            ),
            [
                "plugins/labby/.apm/skills/using-labby/SKILL.md:2: --one is not accepted by labby logs",
                "plugins/labby/.apm/skills/using-labby/SKILL.md:7: --two is not accepted by labby",
            ],
        )

    def test_commands_behind_conditions_pipes_and_quoted_variables_are_checked(self):
        self.assertEqual(
            self.failures(
                "```bash\nif ! labby --one; then labby --two; fi\nNAME='a b' labby --three\n"
                "echo labby --other | labby --four && { labby --five; } # don't\n```\n"
            ),
            [
                f"plugins/labby/.apm/skills/using-labby/SKILL.md:{line}: --{word} is not accepted by labby"
                for line, word in ((2, "one"), (2, "two"), (3, "three"), (4, "four"), (4, "five"))
            ],
        )

    def test_arguments_after_a_placeholder_are_checked(self):
        self.assertEqual(
            self.failures(
                "```bash\nlabby server get <name> --one\nlabby server get https://<your host>/mcp --two\n"
                "labby server get <n> --three\nlabby server get <names...> --four\n```\n"
            ),
            [
                f"plugins/labby/.apm/skills/using-labby/SKILL.md:{line}: --{word} is not accepted by labby server get"
                for line, word in ((2, "one"), (3, "two"), (4, "three"), (5, "four"))
            ],
        )

    def test_placeholder_spacing_does_not_hide_flags_or_consume_redirects(self):
        self.assertEqual(
            PRODUCT_DOCS.documented_cli_invocations(
                "```sh\nlabby server get <your host > --json\nlabby logs <input --json >output\n```\n"
            ),
            [(2, ["server", "get", "VALUE", "--json"]), (3, ["logs", "--json"])],
        )

    def test_redirections_are_not_arguments_and_do_not_end_them(self):
        self.assertEqual(
            self.failures(
                "```bash\nlabby logs < in > out\nlabby logs <<EOF> out\nEOF\nlabby logs 2>&1 >> out | cat\n"
                "labby logs > out 2>&1 --one\n> out labby --two\nlabby logs < in; labby --three\n"
                "cat <(labby --four)\nlabby --five >\n```\n"
            ),
            [
                "plugins/labby/.apm/skills/using-labby/SKILL.md:6: --one is not accepted by labby logs",
                "plugins/labby/.apm/skills/using-labby/SKILL.md:7: --two is not accepted by labby",
                "plugins/labby/.apm/skills/using-labby/SKILL.md:8: --three is not accepted by labby",
                "plugins/labby/.apm/skills/using-labby/SKILL.md:9: --four is not accepted by labby",
                "plugins/labby/.apm/skills/using-labby/SKILL.md:10: --five is not accepted by labby",
            ],
        )

    def test_a_reported_quoting_error_does_not_hide_the_next_line(self):
        self.assertEqual(
            self.failures("```bash\nlabby --one 'open\nlabby --two\n```\n"),
            [
                "plugins/labby/.apm/skills/using-labby/SKILL.md:2: invalid shell example: No closing quotation",
                "plugins/labby/.apm/skills/using-labby/SKILL.md:3: --two is not accepted by labby",
            ],
        )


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
        for name in ("SKILL", "references/operator-cli"):
            self.assertRegex(errors.getvalue(), rf"/skills/using-labby/{name}\.md:\d+: no such command")

    def test_missing_resource_group_table_is_reported(self):
        self.assertEqual(
            self.failures(""),
            [
                "docs/surfaces/CLI.md: resource groups omit labby logs",
                "docs/surfaces/CLI.md: resource groups omit labby proxy",
                "docs/surfaces/CLI.md: resource groups omit labby server",
            ],
        )


if __name__ == "__main__":
    unittest.main()
