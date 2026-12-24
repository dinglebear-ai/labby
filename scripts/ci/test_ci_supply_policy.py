import datetime as dt
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("js_advisory_gate", ROOT / "scripts/ci/js_advisory_gate.py")
GATE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GATE)
DELTA_SPEC = importlib.util.spec_from_file_location("cargo_deny_advisory_delta", ROOT / "scripts/ci/cargo_deny_advisory_delta.py")
DELTA = importlib.util.module_from_spec(DELTA_SPEC)
DELTA_SPEC.loader.exec_module(DELTA)


def deny_line(code, advisory_id=None, krate=("demo", "1.0.0"), severity="error"):
    fields = {"severity": severity, "code": code, "graphs": [{"Krate": {"name": krate[0], "version": krate[1]}}]}
    if advisory_id:
        fields["advisory"] = {"id": advisory_id}
    return json.dumps({"type": "diagnostic", "fields": fields})


class SupplyPolicyTests(unittest.TestCase):
    def test_inventory_covers_every_committed_manifest_and_lockfile_once(self):
        policy = GATE.load_policy(ROOT / "scripts/ci/js-advisory-policy.json")
        tracked = GATE.tracked_dependency_files(ROOT)
        with mock.patch.object(GATE, "tracked_dependency_files", return_value=tracked) as inventory:
            self.assertEqual(GATE.validate_inventory(ROOT, policy), [])
        inventory.assert_called_once_with(ROOT)

    def test_high_advisory_blocks_and_active_exception_is_auditable(self):
        payload = {"vulnerabilities": {"bad-package": {"severity": "high", "via": [{"source": 123, "severity": "high", "url": "https://example.invalid/123", "range": "<2"}]}}}
        policy = {"minimum_severity": "high", "ignored_advisories": []}
        self.assertEqual(GATE.blocking_advisories(payload, policy)[0]["id"], "123")
        policy["ignored_advisories"] = [{"id": "123", "rationale": "mitigated", "expires": "2999-01-01"}]
        self.assertEqual(GATE.blocking_advisories(payload, policy), [])

    def test_pull_request_baseline_blocks_only_introduced_advisories(self):
        existing = {"workspace": "apps/web", "id": "1", "package": "dompurify", "url": "https://example.invalid/1"}
        introduced = {"workspace": "apps/web", "id": "2", "package": "left-pad", "url": "https://example.invalid/2"}
        broken = {"workspace": "apps/chrome", "error": "audit did not return JSON"}
        with mock.patch("builtins.print") as printed:
            remaining = GATE.drop_baseline_findings([existing, introduced, broken], [existing, broken])
        # A pre-existing advisory warns; a new advisory and any audit error still block.
        self.assertEqual(remaining, [introduced, broken])
        self.assertIn("Pre-existing JavaScript advisory", printed.call_args.args[0])
        # The same advisory in another workspace is new to that workspace.
        moved = {**existing, "workspace": "packages/labby-mcp"}
        with mock.patch("builtins.print"):
            self.assertEqual(GATE.drop_baseline_findings([moved], [existing]), [moved])

    def test_cargo_deny_delta_waives_only_base_branch_failures(self):
        with tempfile.TemporaryDirectory() as directory:
            head, base = Path(directory) / "head.jsonl", Path(directory) / "base.jsonl"
            base.write_text(deny_line("vulnerability", "RUSTSEC-0000-0001") + "\n")
            head.write_text("\n".join([
                "not json",
                deny_line("vulnerability", "RUSTSEC-0000-0001"),
                deny_line("advisory-not-detected", severity="warning"),
            ]))
            with mock.patch("sys.argv", ["delta", "--head", str(head), "--base", str(base)]), mock.patch("builtins.print"):
                self.assertEqual(DELTA.main(), 0)
            head.write_text(head.read_text() + "\n" + deny_line("yanked", krate=("pin-project-lite", "0.2.17")))
            with mock.patch("sys.argv", ["delta", "--head", str(head), "--base", str(base)]), mock.patch("builtins.print"):
                self.assertEqual(DELTA.main(), 1)
            # A failed head run with no error diagnostic is never waived.
            head.write_text("error: failed to fetch advisory database\n")
            with mock.patch("sys.argv", ["delta", "--head", str(head), "--base", str(base)]), mock.patch("builtins.print"):
                self.assertEqual(DELTA.main(), 1)

    def test_expired_or_unexplained_exception_is_rejected(self):
        base = {"schema_version": 1, "minimum_severity": "high", "workspaces": []}
        for ignored in [
            {"id": "123", "rationale": "", "expires": "2999-01-01"},
            {"id": "123", "rationale": "temporary", "expires": (dt.date.today() - dt.timedelta(days=1)).isoformat()},
        ]:
            with self.subTest(ignored=ignored), tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / "policy.json"
                path.write_text(json.dumps({**base, "ignored_advisories": [ignored]}))
                with self.assertRaises(ValueError):
                    GATE.load_policy(path)


if __name__ == "__main__":
    unittest.main()
