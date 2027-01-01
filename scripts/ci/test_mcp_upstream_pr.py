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
            "GITHUB_REPOSITORY": "acme/labby", "GITHUB_RUN_ID": "1", "BOT_TOKEN": "bot",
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
        self.pull = None
        self.calls = []

    def git(self, *args: str) -> str:
        return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout

    def api(self, method, path, token=None, **fields):
        if method == "GET":
            other = {"number": 1, "body": None, "head": {"ref": "x", "repo": None}}
            return [other] + ([self.pull] if self.pull else [])
        self.calls.append((method, path, token))
        if path == "pulls":
            self.pull = {
                "number": 7, "body": fields["body"],
                "head": {"ref": fields["head"], "repo": {"full_name": "acme/labby"}},
            }
        elif path == "pulls/7":
            self.pull = None if fields.get("state") == "closed" else {**self.pull, "body": fields["body"]}
        else:
            self.comment = fields["body"]
        return {"number": 7}

    def run_script(self, *arguments, errors=(), **changes):
        """Start from main as a new job does; return the API writes."""
        self.git("checkout", "-q", "--detach", "origin/main")
        Path("target").mkdir(exist_ok=True)
        Path("target/mcp-upstream-drift.md").write_text("report")
        Path("target/mcp-upstream-drift.json").write_text(json.dumps({"changes": changes, "errors": errors}))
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

    OPENED = [("POST", "pulls"), ("POST", "issues/7/comments")]
    ADDED = [("POST", "issues/7/comments"), ("PATCH", "pulls/7")]

    def test_a_change_opens_a_pull_request_that_moves_the_pin(self):
        self.assertEqual(self.run_script(core=change("1", commit="new")), self.OPENED)
        self.assertEqual(self.pins()["mcp_spec"]["commit"], "new")
        # The bot announces it, since the token's owner gets no notice of their own posts.
        self.assertEqual([token for *_call, token in self.calls], [None, "bot"])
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

        calls = self.run_script(core=change("1", commit="new"), skills=change("1", commit="s"))
        self.assertEqual(calls, self.ADDED)
        self.assertEqual(self.comment, "New since the last check:\n\n- changed to 1")
        pins = self.pins()
        self.assertEqual((pins["mcp_spec"]["commit"], pins["skills_extension"]["commit"]), ("new", "s"))
        self.assertEqual(self.git("show", f"origin/{branch}:fix.rs"), "adopted")

    def test_a_failed_comparison_is_neither_an_all_clear_nor_news_later(self):
        self.run_script(core=change("1", commit="new"), skills=change("1", commit="s"))
        self.assertEqual(self.run_script(errors=["core", "skills"]), [])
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

    def test_a_dry_run_only_shows_the_new_pins(self):
        self.assertEqual(self.run_script("--dry-run", core=change("1", commit="new")), [])
        self.assertIn('+    "commit": "new"', self.output)
        self.git("checkout", "-q", ".")


if __name__ == "__main__":
    unittest.main()
