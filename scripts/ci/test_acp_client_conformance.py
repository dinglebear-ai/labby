"""Keep the ACP client requirement dispositions in step with the host's tests.

tools/verification/conformance/acp/client-requirements.json lists every client
and both-role requirement of the pinned ACP Java SDK roster. A requirement is
`tested` exactly when a test in conformance_tests.rs or session_tests.rs names it
in its doc comment, and every other status carries a reason.
"""
import json
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[2]
DISPOSITIONS = ROOT / "tools/verification/conformance/acp/client-requirements.json"
PROVIDER = ROOT / "crates/labby-agent-host/src/provider"
TESTS = [PROVIDER / "conformance_tests.rs", PROVIDER / "session_tests.rs"]
STATUSES = {"tested", "not_applicable", "client_application", "permission", "untested"}
TEST_BLOCK = re.compile(r"((?:\n///[^\n]*)+)\n#\[tokio::test\]\nasync fn (\w+)")
REQUIREMENT = re.compile(r"ACP-V1-[A-Z0-9-]+")


def cited_requirements() -> dict[str, set[str]]:
    cited: dict[str, set[str]] = {}
    for tests in TESTS:
        for docs, test in TEST_BLOCK.findall(tests.read_text()):
            for requirement in REQUIREMENT.findall(docs):
                cited.setdefault(requirement, set()).add(test)
    return cited


class AcpClientRequirementTests(unittest.TestCase):
    def setUp(self):
        self.doc = json.loads(DISPOSITIONS.read_text())
        self.requirements = self.doc["requirements"]

    def test_source_is_pinned(self):
        source = self.doc["source"]
        self.assertRegex(source["commit"], r"^[0-9a-f]{40}$")
        self.assertRegex(source["sha256"], r"^[0-9a-f]{64}$")

    def test_every_requirement_is_a_client_requirement_listed_once(self):
        ids = [requirement["id"] for requirement in self.requirements]
        self.assertEqual(len(ids), len(set(ids)))
        for requirement in self.requirements:
            self.assertIn(requirement["role"], {"client", "both"}, requirement["id"])
            self.assertIn(requirement["status"], STATUSES, requirement["id"])

    def test_tested_exactly_when_a_test_names_it(self):
        cited = cited_requirements()
        known = {requirement["id"] for requirement in self.requirements}
        self.assertFalse(set(cited) - known, "tests cite requirements outside the roster")
        for requirement in self.requirements:
            name = requirement["id"]
            if requirement["status"] == "tested":
                self.assertEqual(set(requirement["tests"]), cited.get(name, set()), name)
            else:
                self.assertNotIn(name, cited, f"{name} is tested; mark it so")
                self.assertTrue(requirement.get("reason"), f"{name} needs a reason")


if __name__ == "__main__":
    unittest.main()
