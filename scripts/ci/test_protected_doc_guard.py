import http.server
import importlib.util
import json
import os
import subprocess
import sys
import threading
import unittest
import urllib.parse
from pathlib import Path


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


class PullRequestApi(http.server.ThreadingHTTPServer):
    """Serves one body per page of the pull-request files list."""

    daemon_threads = True

    def __init__(self, bodies: list[bytes], *, links: bool, short_body: bool) -> None:
        super().__init__(("127.0.0.1", 0), PullRequestApiHandler)
        self.bodies = bodies
        self.links = links
        self.short_body = short_body
        self.requested_pages: list[int] = []


class PullRequestApiHandler(http.server.BaseHTTPRequestHandler):
    server: PullRequestApi

    def do_GET(self) -> None:
        url = urllib.parse.urlsplit(self.path)
        page = int(urllib.parse.parse_qs(url.query)["page"][0])
        self.server.requested_pages.append(page)
        bodies = self.server.bodies
        found = url.path == "/repos/owner/repo/pulls/7/files"
        body = bodies[page - 1] if page <= len(bodies) else b"[]"
        self.send_response(200 if found else 404)
        if self.server.links and page < len(bodies):
            self.send_header("Link", f'<http://api.invalid/?page={page + 1}>; rel="next"')
        self.send_header("Content-Length", str(len(body) + self.server.short_body))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args: object) -> None:
        pass


def changed(path: str, status: str = "modified", **extra: object) -> dict[str, object]:
    return {"filename": path, "status": status, **extra}


class ProtectedDocGuardCommandTests(unittest.TestCase):
    CLEAN = "protected-docs: no protected historical/work-product paths changed"

    def run_guard(
        self, *pages: object, links: bool = False, short_body: bool = False
    ) -> subprocess.CompletedProcess[str]:
        bodies = [page if isinstance(page, bytes) else json.dumps(page).encode() for page in pages]
        with PullRequestApi(bodies, links=links, short_body=short_body) as server:
            thread = threading.Thread(target=server.serve_forever, args=(0.01,))
            thread.start()
            try:
                result = subprocess.run(
                    [
                        sys.executable,
                        str(MODULE_PATH),
                        "--repo=owner/repo",
                        "--pr-number=7",
                        "--approved=false",
                    ],
                    env={
                        **os.environ,
                        "GITHUB_API_URL": f"http://127.0.0.1:{server.server_port}",
                        "GITHUB_TOKEN": "test-token",
                        "NO_PROXY": "127.0.0.1",
                        "no_proxy": "127.0.0.1",
                    },
                    capture_output=True,
                    text=True,
                    timeout=60,
                )
            finally:
                server.shutdown()
                thread.join()
            self.requested_pages = server.requested_pages
        return result

    def assert_blocked(self, result: subprocess.CompletedProcess[str], *paths: str) -> None:
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("::error title=Protected documentation requires approval::", result.stdout)
        self.assertEqual(
            result.stderr.splitlines(),
            ["protected-docs: blocked paths:", *(f"  {json.dumps(path)}" for path in paths)],
        )

    def assert_not_inspected(self, result: subprocess.CompletedProcess[str], reason: str) -> None:
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertRegex(
            result.stderr,
            rf"\Aprotected-docs: failed to inspect pull request files: .*{reason}.*\n\Z",
        )
        self.assertNotIn(self.CLEAN, result.stdout)

    def test_moving_a_protected_file_out_lists_its_old_path(self) -> None:
        for old in ("docs/sessions/old.md", "docs/superpowers/plans/old.md"):
            with self.subTest(old=old):
                moved = changed("attic/old.md", "renamed", previous_filename=old)
                self.assert_blocked(self.run_guard([moved]), old)

    def test_moving_a_file_in_or_within_the_protected_trees_is_blocked(self) -> None:
        moved_in = changed("docs/sessions/new.md", "renamed", previous_filename="notes/new.md")
        within = changed(
            "docs/superpowers/b.md", "renamed", previous_filename="docs/sessions/a.md"
        )
        self.assert_blocked(
            self.run_guard([moved_in, within]),
            "docs/sessions/a.md",
            "docs/sessions/new.md",
            "docs/superpowers/b.md",
        )

    def test_replacing_a_moved_file_lists_its_path_once(self) -> None:
        old = "docs/sessions/old.md"
        moved = changed("attic/old.md", "renamed", previous_filename=old)
        self.assert_blocked(self.run_guard([moved, changed(old, "added")]), old)

    def test_changes_outside_the_protected_trees_pass(self) -> None:
        result = self.run_guard(
            [
                changed("README.md"),
                changed("docs/b.md", "renamed", previous_filename="docs/a.md"),
                changed("docs/c.md", previous_filename=None),
            ]
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((result.stdout, result.stderr), (f"{self.CLEAN}\n", ""))

    def test_protected_file_on_a_later_page_is_blocked(self) -> None:
        full_page = [changed(f"src/{number}.rs") for number in range(100)]
        last_page = [changed("docs/sessions/old.md", "removed")]
        self.assert_blocked(self.run_guard(full_page, last_page), "docs/sessions/old.md")
        self.assertEqual(self.requested_pages, [1, 2])

    def test_short_page_with_a_next_link_is_not_the_last_page(self) -> None:
        pages = [changed("README.md")], [changed("docs/sessions/old.md", "removed")]
        self.assert_blocked(self.run_guard(*pages, links=True), "docs/sessions/old.md")

    def test_file_cap_counts_listed_files_not_paths(self) -> None:
        moves = [
            [
                changed(f"b/{page}/{number}", "renamed", previous_filename=f"a/{page}/{number}")
                for number in range(100)
            ]
            for page in range(30)
        ]
        self.assertEqual(self.run_guard(*moves[:29], moves[29][:99]).returncode, 0)
        self.assert_not_inspected(self.run_guard(*moves), "3000-file API cap")
        self.assertEqual(self.requested_pages, list(range(1, 31)))

    def test_unreadable_file_entries_are_not_treated_as_unprotected(self) -> None:
        for entry in (
            None,
            "docs/sessions/old.md",
            {},
            changed(None),
            changed(""),
            changed("a.md", "renamed"),
            changed("a.md", "renamed", previous_filename=None),
            changed("a.md", "renamed", previous_filename=7),
            changed("a.md", previous_filename=["docs/sessions/old.md"]),
        ):
            with self.subTest(entry=entry):
                self.assert_not_inspected(self.run_guard([entry]), "file entry")

    def test_unusable_answers_are_reported_as_a_failed_inspection(self) -> None:
        for body, reason in (
            (b"<html>unavailable</html>", "Expecting value"),
            (b"", "Expecting value"),
            (b"\xff\xfe\x00", "codec can't decode"),
            ({"message": "Not Found"}, "was not a list"),
        ):
            with self.subTest(body=body):
                self.assert_not_inspected(self.run_guard(body), reason)
        self.assert_not_inspected(self.run_guard([], short_body=True), "IncompleteRead")


if __name__ == "__main__":
    unittest.main()
