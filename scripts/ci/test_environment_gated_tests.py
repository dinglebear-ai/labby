#!/usr/bin/env python3
"""A Rust test that waits for an environment variable nobody sets must be ignored.

A test that returns early without its variable is reported as passed. That is
fine when CI or another test sets the variable. Otherwise the test has to carry
`#[ignore = "reason"]`, so that reports show it as not run.
"""

from __future__ import annotations

from pathlib import Path
import re
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[2]
READ = re.compile(r'env::var(?:_os)?\(\s*"(LABBY_\w+)"')
FUNCTION = re.compile(r"((?:^[ \t]*#\[[^\n]*\n)*)^[ \t]*(?:pub(?:\([^)]*\))? )?(?:async )?fn (\w+)", re.M)
TEST = re.compile(r"#\[(?:tokio::)?test\b")


def unset_gates(sources: dict[str, str], automation: str) -> list[str]:
    """`file: test: variable` for each test nobody can switch on.

    The read itself is one mention. Any second one in the Rust sources is taken
    for the test that starts this one with the variable set.
    """
    rust = "\n".join(sources.values())
    found = []
    for path, text in sources.items():
        functions = list(FUNCTION.finditer(text))
        for read in READ.finditer(text):
            owner = next((f for f in reversed(functions) if f.start() < read.start()), None)
            if owner is None or not TEST.search(owner[1]) or "#[ignore" in owner[1]:
                continue
            name = read[1]
            if rust.count(f'"{name}"') < 2 and not re.search(rf"\b{name}\b", automation):
                found.append(f"{path}: {owner[2]}: {name}")
    return found


def tracked(*patterns: str) -> dict[str, str]:
    names = subprocess.check_output(["git", "-C", str(ROOT), "ls-files", *patterns], text=True)
    paths = {name: ROOT / name for name in names.splitlines()}
    return {name: path.read_text() for name, path in paths.items() if path.is_file()}


class EnvironmentGatedTests(unittest.TestCase):
    def test_every_gated_test_is_switched_on_somewhere_or_ignored(self) -> None:
        automation = tracked(".github/workflows/*.yml", "scripts/ci/*.sh", "Justfile")
        found = unset_gates(tracked("*.rs"), "\n".join(automation.values()))
        self.assertEqual(found, [], "ignore these with a reason, or set the variable in CI")

    def test_rule(self) -> None:
        body = 'fn gated() {\n    if std::env::var_os("LABBY_X").is_none() { return; }\n}\n'
        gate = "a.rs: gated: LABBY_X"
        cases = [
            ("#[test]\n" + body, "", [gate]),
            ("#[tokio::test]\nasync " + body, "", [gate]),
            ('#[tokio::test(flavor = "multi_thread")]\nasync ' + body, "", [gate]),
            ("#[test]\n" + body, "LABBY_X=1 cargo test", []),
            ("#[test]\n" + body, "LABBY_XY=1 cargo test", [gate]),
            ('#[test]\n#[ignore = "by hand"]\n' + body, "", []),
            ("#[test]\n" + body + 'fn parent() { child().env("LABBY_X", "1"); }\n', "", []),
            (body, "", []),
        ]
        for source, automation, expected in cases:
            with self.subTest(source=source, automation=automation):
                self.assertEqual(unset_gates({"a.rs": source}, automation), expected)


if __name__ == "__main__":
    unittest.main()
