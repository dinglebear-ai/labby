import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent))
import mcp_upstream_pr as pr

ROOT = Path(__file__).resolve().parents[2]
FILES = (pr.BASELINE, pr.drift.REGISTRY)


def change(fingerprint: str, **update: str) -> dict:
    return {"fingerprint": fingerprint, "summary": f"changed to {fingerprint}", "update": update}


class PullRequestTest(unittest.TestCase):
    """Runs the script in a clone with a local origin and a recorded GitHub API."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        self.origin, self.clone = Path(temp.name) / "origin.git", Path(temp.name) / "clone"
        environment = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        environment |= {
            "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull,
            "GIT_AUTHOR_NAME": "T", "GIT_AUTHOR_EMAIL": "t@example.com",
            "GIT_COMMITTER_NAME": "T", "GIT_COMMITTER_EMAIL": "t@example.com",
            "GITHUB_REPOSITORY": "acme/labby", "GITHUB_RUN_ID": "1", "GITHUB_RUN_ATTEMPT": "1", "BOT_TOKEN": "bot",
        }
        patcher = patch.dict(os.environ, environment, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)
        subprocess.run(["git", "init", "-q", "--bare", "-b", "main", self.origin], check=True)
        subprocess.run(["git", "clone", "-q", self.origin, self.clone], check=True, stderr=subprocess.DEVNULL)
        os.chdir(self.clone)
        for name in FILES:
            Path(name).parent.mkdir(parents=True)
            Path(name).write_text((ROOT / name).read_text(encoding="utf-8"), encoding="utf-8")
        self.git("add", ".")
        self.git("commit", "-qm", "base")
        self.git("push", "-q", "origin", "HEAD:main")
        self.pull = self.failing = None
        self.calls = []
        self.authors = [(pr.BOT, 1), ("Jacob", 2)]  # "Update branch" makes a merge commit

    def git(self, *args: str) -> str:
        return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout

    def api(self, method, path, token=None, **fields):
        if path.endswith("/commits?per_page=100"):
            return [{"commit": {"author": {"name": name}}, "parents": [{}] * parents}
                for name, parents in self.authors
            ]
        if method == "GET":
            other = {"number": 1, "body": None, "head": {"ref": "x", "repo": None}}
            return [other] + ([self.pull] if self.pull else [])
        self.calls.append((method, path, token))
        if path == self.failing:
            raise OSError("GitHub is down")
        if path == "pulls":
            self.pull = {
                "number": 7, "body": fields["body"], "auto_merge": None,
                "head": {"ref": fields["head"], "repo": {"full_name": "acme/labby"}},
            }
        elif path == "pulls/7":
            self.pull = None if fields.get("state") == "closed" else {**self.pull, "body": fields["body"]}
        else:
            self.comment = fields["body"]
        return self.pull

    def run_script(self, *arguments, errors=(), **changes):
        """Start from main as a new job does; return the API writes."""
        self.git("checkout", "-q", "--detach", "origin/main")
        Path("target").mkdir(exist_ok=True)
        Path("target/mcp-upstream-drift.md").write_text("report")
        # Main's pin of everything that could be compared.
        pins = {"core": {"commit": "main-core"}, "skills": {"commit": "main-skills"}}
        pins |= {name: {"commit": "main"} for name in changes if name not in pins}
        pins |= {name: {} for name in errors}
        Path("target/mcp-upstream-drift.json").write_text(
            json.dumps({"changes": changes, "errors": errors, "pins": pins})
        )
        self.calls = []
        with (
            patch.object(pr, "api", self.api),
            patch.object(sys, "argv", ["pr", *arguments]),
            redirect_stdout(StringIO()) as output,
        ):
            self.assertEqual(pr.main(), 0)
        self.output = output.getvalue()
        return [(method, path) for method, path, _token in self.calls]

    def pins(self) -> dict:
        self.git("fetch", "-q", "origin")
        return json.loads(self.git("show", f"origin/{self.pull['head']['ref']}:{pr.BASELINE}"))

    OPENED = [("POST", "pulls"), ("POST", "issues/7/comments"), ("PATCH", "pulls/7")]
    ADDED = [("POST", "issues/7/comments"), ("PATCH", "pulls/7")]

    def test_a_change_opens_a_pull_request_that_moves_the_pin(self):
        self.assertEqual(self.run_script(core=change("1", commit="new")), self.OPENED)
        self.assertEqual(self.pins()["mcp_spec"]["commit"], "new")
        # The bot announces it, since the token's owner gets no notice of their own posts.
        self.assertEqual([token for *_call, token in self.calls], [None, "bot", None])
        self.assertIn("@jmagar", self.comment)
        self.assertIn("changed to 1", self.comment)

    def test_the_same_change_is_not_told_again(self):
        self.run_script(core=change("1", commit="new"))
        head = self.git("ls-remote", "origin")
        self.assertEqual(self.run_script(core=change("1", commit="newer")), [("PATCH", "pulls/7")])
        self.assertEqual(self.git("ls-remote", "origin"), head)

    def test_a_further_change_joins_what_people_pushed(self):
        self.run_script(core=change("1", commit="new"))
        branch = self.pull["head"]["ref"]
        self.git("fetch", "-q", "origin")
        self.git("checkout", "-q", "--detach", f"origin/{branch}")
        Path("fix.rs").write_text("adopted")
        self.git("add", "fix.rs")
        self.git("commit", "-qm", "adopt")
        self.git("push", "-q", "origin", f"HEAD:{branch}")
        self.pull["body"] = f"Skills: reviewed\n\n{self.pull['body']}\n\nA note"

        calls = self.run_script(core=change("1", commit="new"), skills=change("1", commit="s"))
        self.assertEqual(calls, self.ADDED)
        self.assertEqual(self.comment, "New since the last check:\n\n- changed to 1")
        pins = self.pins()
        self.assertEqual((pins["mcp_spec"]["commit"], pins["skills_extension"]["commit"]), ("new", "s"))
        self.assertEqual(self.git("show", f"origin/{branch}:fix.rs"), "adopted")
        self.assertTrue(self.pull["body"].startswith("Skills: reviewed\n\n<!-- mcp-specs "))
        self.assertTrue(self.pull["body"].endswith("<!-- /mcp-specs -->\n\nA note"))
        # GitHub's editor saves a description with CRLF line ends.
        self.pull["body"] = self.pull["body"].replace("\n", "\r\n")
        again = self.run_script(core=change("1", commit="new"), skills=change("1", commit="s"))
        self.assertEqual(again, [("PATCH", "pulls/7")])

    def test_a_failed_comparison_is_neither_an_all_clear_nor_news_later(self):
        self.assertEqual(self.run_script(errors=["core"]), [])
        self.run_script(core=change("1", commit="new"), skills=change("1", commit="s"))
        self.assertEqual(self.run_script(errors=["core", "skills"]), [("PATCH", "pulls/7")])
        self.assertEqual(self.run_script(errors=["skills"], core=change("1", commit="new")), [("PATCH", "pulls/7")])
        self.assertEqual(
            self.run_script(core=change("1", commit="new"), skills=change("1", commit="s")),
            [("PATCH", "pulls/7")],
        )

    def test_it_closes_when_main_has_caught_up_and_opens_anew_after_that(self):
        self.assertEqual(self.run_script(), [])
        self.run_script(core=change("1", commit="new"))
        self.assertEqual(self.run_script(), self.ADDED)
        self.assertIsNone(self.pull)
        with patch.dict(os.environ, {"GITHUB_RUN_ID": "2"}):
            self.assertEqual(self.run_script(core=change("2", commit="later")), self.OPENED)

    def test_a_change_whose_comment_failed_is_told_by_the_next_run(self):
        self.failing = "issues/7/comments"
        with self.assertRaises(OSError):
            self.run_script(core=change("1", commit="new"))
        self.failing = None
        self.assertEqual(self.run_script(core=change("1", commit="new")), self.ADDED)
        self.assertIn("changed to 1", self.comment)

    def test_auto_merge_is_turned_off_before_anything_is_added(self):
        self.run_script(core=change("1", commit="new"))
        self.pull["auto_merge"] = {"merge_method": "squash"}
        real, seen = pr.run, []

        def run(*command, **options):
            seen.append(command[1])
            return "" if command[0] == "gh" else real(*command, **options)

        with patch.object(pr, "run", run):
            self.run_script(core=change("1", commit="new"), skills=change("1", commit="s"))
        self.assertLess(seen.index("pr"), seen.index("push"))
        self.assertIn("auto-merge off", self.comment)

    def test_a_pin_the_branch_does_not_have_holds_up_nothing_else(self):
        self.run_script(core=change("1", commit="new"))
        now = {"core": change("2", commit="newer"), "extension:later": change("1", commit="x")}
        for _week in range(2):
            self.run_script(**now)
            self.assertEqual(self.pins()["mcp_spec"]["commit"], "newer")
            self.assertIn("no pin for `extension:later`", self.comment)

    def test_a_change_that_was_taken_back_is_taken_off_the_branch(self):
        self.run_script(core=change("1", commit="new"), skills=change("1", commit="s"))
        self.assertEqual(self.run_script(skills=change("1", commit="s")), self.ADDED)
        self.assertEqual(self.pins()["mcp_spec"]["commit"], "main-core")
        self.assertEqual(self.comment, "No longer changed: `core`.")

    def test_a_pin_is_put_back_even_when_nobody_was_told_about_it(self):
        self.run_script(core=change("1", commit="new"), skills=change("1", commit="s"))
        self.pull["body"] = "rewritten"
        self.run_script(skills=change("1", commit="s"))
        pins = self.pins()
        self.assertEqual((pins["mcp_spec"]["commit"], pins["skills_extension"]["commit"]), ("main-core", "s"))

    def test_an_extension_that_main_dropped_does_not_stop_the_rest(self):
        self.run_script(**{"extension:labels": change("1", commit="l")})
        self.assertEqual(self.run_script(core=change("1", commit="new")), self.ADDED)
        self.assertEqual(self.pins()["mcp_spec"]["commit"], "new")

    def test_part_of_a_change_that_was_taken_back_is_taken_off_the_branch(self):
        self.run_script(core=change("1", commit="new", reviewed_release="2027-03-01"))
        self.assertEqual(self.run_script(core=change("2", reviewed_release="2027-03-01")), self.ADDED)
        pin = self.pins()["mcp_spec"]
        self.assertEqual((pin["commit"], pin["reviewed_release"]), ("main-core", "2027-03-01"))

    def test_a_pull_request_with_other_work_stays_open(self):
        self.run_script(core=change("1", commit="new"))
        self.authors.append(("Jacob", 1))
        self.assertEqual(self.run_script(), self.ADDED)
        self.assertIsNotNone(self.pull)
        self.assertEqual(self.run_script(), [("PATCH", "pulls/7")])

    def test_a_dry_run_only_shows_the_new_pins(self):
        self.assertEqual(self.run_script("--dry-run", core=change("1", commit="new")), [])
        self.assertIn('+    "commit": "new"', self.output)
        self.git("checkout", "-q", ".")


if __name__ == "__main__":
    unittest.main()
