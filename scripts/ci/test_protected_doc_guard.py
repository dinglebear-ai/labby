import contextlib
import importlib.util
import io
import json
import unittest
from pathlib import Path
from unittest import mock
from urllib.parse import parse_qs, urlsplit


MODULE_PATH = Path(__file__).with_name("protected_doc_guard.py")
SPEC = importlib.util.spec_from_file_location("protected_doc_guard", MODULE_PATH)
MODULE = importlib.util.module_from_spec(SPEC)
assert SPEC.loader
SPEC.loader.exec_module(MODULE)


class ProtectedDocGuardTests(unittest.TestCase):
    def test_protects_sessions_and_superpowers(self) -> None:
        self.assertEqual(
            MODULE.protected_paths(
                [
                    "docs/README.md",
                    "docs/sessions/2026-08-19.md",
                    "docs/superpowers/plans/example.md",
                ]
            ),
            [
                "docs/sessions/2026-08-19.md",
                "docs/superpowers/plans/example.md",
            ],
        )

    def test_does_not_protect_similar_or_archived_paths(self) -> None:
        self.assertEqual(
            MODULE.protected_paths(
                [
                    "docs/archive/sessions/example.md",
                    "docs/session/example.md",
                    "docs/superpowers-old/example.md",
                ]
            ),
            [],
        )


def modified(path: str) -> dict[str, str]:
    return {"filename": path, "status": "modified"}


def moved(old: str, new: str, status: str = "renamed") -> dict[str, str]:
    return {"filename": new, "previous_filename": old, "status": status}


class PullRequestFilesTests(unittest.TestCase):
    """Run the whole guard against a pull request file list served page by page."""

    def run_guard(self, rows: list[object], approved: str = "false") -> tuple[int, str]:
        def urlopen(request, timeout):
            query = parse_qs(urlsplit(request.full_url).query)
            size, page = int(query["per_page"][0]), int(query["page"][0])
            return io.BytesIO(json.dumps(rows[(page - 1) * size : page * size]).encode())

        argv = ["guard", "--repo", "a/b", "--pr-number", "1", "--approved", approved]
        output = io.StringIO()
        with (
            mock.patch.object(MODULE.urllib.request, "urlopen", urlopen),
            mock.patch.dict(MODULE.os.environ, {"GITHUB_TOKEN": "x"}),
            mock.patch.object(MODULE.sys, "argv", argv),
            contextlib.redirect_stdout(output),
            contextlib.redirect_stderr(output),
        ):
            return MODULE.main(), output.getvalue()

    def test_move_out_of_a_protected_tree_needs_approval(self) -> None:
        for old in ("docs/sessions/old.md", "docs/superpowers/plans/old.md"):
            with self.subTest(old=old):
                rows = [moved(old, "attic/old.md")]
                code, output = self.run_guard(rows)
                self.assertEqual(code, 1, output)
                self.assertIn(f'"{old}"', output)
                self.assertNotIn('"attic/old.md"', output)
                self.assertEqual(self.run_guard(rows, approved="true")[0], 0)

    def test_move_into_and_within_a_protected_tree_needs_approval(self) -> None:
        code, output = self.run_guard([moved("docs/new.md", "docs/sessions/new.md")])
        self.assertEqual(code, 1, output)
        self.assertNotIn('"docs/new.md"', output)

        code, output = self.run_guard([moved("docs/sessions/a.md", "docs/sessions/b.md")])
        self.assertEqual(code, 1, output)
        self.assertIn('"docs/sessions/a.md"', output)
        self.assertIn('"docs/sessions/b.md"', output)

    def test_move_on_a_later_page_needs_approval(self) -> None:
        rows = [modified(f"src/{n}.rs") for n in range(100)]
        code, output = self.run_guard([*rows, moved("docs/sessions/old.md", "attic/old.md")])
        self.assertEqual(code, 1, output)

    def test_unrelated_moves_and_copies_of_protected_files_pass(self) -> None:
        code, output = self.run_guard(
            [
                modified("docs/README.md"),
                moved("docs/a.md", "docs/b.md"),
                moved("docs/sessions/kept.md", "docs/example.md", status="copied"),
            ]
        )
        self.assertEqual(code, 0, output)

    def test_file_cap_counts_files_rather_than_paths(self) -> None:
        rows = [moved(f"src/{n}.rs", f"lib/{n}.rs") for n in range(MODULE.MAX_PR_FILES - 1)]
        code, output = self.run_guard(rows)
        self.assertEqual(code, 0, output)

        code, output = self.run_guard([*rows, modified("src/last.rs")])
        self.assertEqual(code, 2, output)

    def test_unreadable_file_entries_are_an_error(self) -> None:
        for row in ("text", {"status": "modified"}, {"filename": "a.md", "status": "renamed"}):
            with self.subTest(row=row):
                code, output = self.run_guard([row])
                self.assertEqual(code, 2, output)


if __name__ == "__main__":
    unittest.main()
