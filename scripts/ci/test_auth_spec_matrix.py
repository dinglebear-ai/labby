import io
import json
import subprocess
import unittest
import urllib.error
from collections import Counter
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import Mock, patch

from scripts.ci import auth_backup_restore_drill, refresh_mcp_auth_denominator, refresh_openai_auth_denominator

ROOT = Path(__file__).resolve().parents[2]
MATRIX = ROOT / "tools/verification/conformance/auth-requirements.json"
NORMATIVE = ROOT / "tools/verification/conformance/mcp-auth-normative.json"
COVERAGE = ROOT / "tools/verification/conformance/mcp-auth-coverage-manifest.json"
OPENAI_NORMATIVE = ROOT / "tools/verification/conformance/openai-auth-normative.json"


class AuthSpecificationMatrixTests(unittest.TestCase):
    def test_openai_source_check_rejects_drift_and_missing_clauses_offline(self) -> None:
        import hashlib
        source = b"reviewed clause"
        matrix = {
            "source_sha256": hashlib.sha256(source).hexdigest(),
            "requirements": [{"id": "fixture", "source_excerpt": "reviewed clause"}],
        }
        self.assertTrue(refresh_openai_auth_denominator.check_source(source, matrix))
        # Digest-only drift (an added example, same clauses) warns, not fails.
        with redirect_stdout(io.StringIO()) as out:
            self.assertFalse(
                refresh_openai_auth_denominator.check_source(b"new example\nreviewed clause", matrix)
            )
        self.assertIn("guide drifted", out.getvalue())
        with self.assertRaisesRegex(SystemExit, "clause excerpt missing: fixture"):
            refresh_openai_auth_denominator.check_source(b"unreviewed", matrix)
        matrix["requirements"][0]["source_excerpt"] = "missing clause"
        with self.assertRaisesRegex(SystemExit, "clause excerpt missing: fixture"):
            refresh_openai_auth_denominator.check_source(source, matrix)

    def test_openai_profile_clauses_have_explicit_conditional_dispositions(self) -> None:
        data = json.loads(OPENAI_NORMATIVE.read_text())
        rows = data["requirements"]
        self.assertEqual([row["id"] for row in rows[:21]], [
            f"OAI-CLAUSE-{number:03}" for number in range(1, 22)
        ])
        profile_rows = [row for row in rows if row.get("family") == "multi_account_profile"]
        self.assertGreaterEqual(len(profile_rows), 10)
        for row in profile_rows:
            with self.subTest(row=row["id"]):
                self.assertEqual(row["status"], "not_applicable")
                self.assertEqual(row["applicability"], "not_applicable")
                self.assertIsNone(row["verification_id"])
                self.assertIn("openai/profile", row["applicability_condition"])
                self.assertIn("does not designate", row["disposition"])
                self.assertTrue(row["source_excerpt"])
        self.assertEqual(data["profile_tool_declared"], False)
        # Built-in declarations are the authority, not a profile-like tool name.
        declarations = (ROOT / "crates/labby/src/mcp/permanent_tools.rs").read_text()
        self.assertNotIn('"openai/profile"', declarations)

    def test_openai_review_preserves_ids_and_binds_lifetime_and_challenge_evidence(self) -> None:
        data = json.loads(OPENAI_NORMATIVE.read_text())
        self.assertEqual([row["id"] for row in data["requirements"]], [
            f"OAI-CLAUSE-{number:03}" for number in range(1, 37)
        ])
        rows = {row["id"]: row for row in data["requirements"]}
        self.assertEqual(data["captured_at"], "2026-11-26")
        self.assertEqual(data["source_sha256"],
                         "c8afd639acf8af5cdaf0b3252aeb3d3f67b78e43c815141a68077cb100e5542a")
        self.assertEqual(rows["OAI-CLAUSE-020"]["verification_ids"],
                         ["OAI-AUTH-002", "OAI-AUTH-003"])
        self.assertEqual(rows["OAI-CLAUSE-035"]["verification_ids"], ["OAI-AUTH-009"])
        self.assertIn("no client secret", rows["OAI-CLAUSE-035"]["disposition"])
        harness = (ROOT / "scripts/ci/openai-auth-conformance.sh").read_text()
        self.assertEqual(rows["OAI-CLAUSE-036"]["verification_ids"],
                         ["OAI-AUTH-001", "OAI-AUTH-007"])
        for group, selector in [
            ("OAI-AUTH-001", "metadata::tests::protected_resource_metadata_names_the_exact_metadata_issuer"),
            ("OAI-AUTH-007", "api::router::tests::protected_resource_metadata_names_the_exact_authorization_server_issuer"),
        ]:
            with self.subTest(group=group):
                section = harness.split(f"    {group})", 1)[1].split("      ;;", 1)[0]
                self.assertIn(selector, section)
                self.assertIn(f"| test(={selector})", harness)
        selector = "sqlite::extracted_tests::registered_client_survives_reopen_and_token_cleanup"
        requirement = harness.split("    OAI-AUTH-009)", 1)[1].split("      ;;", 1)[0]
        self.assertIn(f"run_test labby-auth {selector}", requirement)
        self.assertIn(f"| test(={selector})", harness)
        self.assertEqual(data["profile_tool_declared"], False)

    def test_mcp_source_fetch_recovers_from_transient_network_failure(self) -> None:
        response = Mock()
        response.read.return_value = b"source"
        with (
            patch.object(
                refresh_mcp_auth_denominator.urllib.request,
                "urlopen",
                side_effect=[urllib.error.URLError("reset"), response],
            ) as urlopen,
            patch.object(refresh_mcp_auth_denominator.time, "sleep") as sleep,
        ):
            self.assertEqual(
                refresh_mcp_auth_denominator.fetch_source("https://example.test/source"),
                "source",
            )
        self.assertEqual(urlopen.call_count, 2)
        sleep.assert_called_once_with(1)

    def test_mcp_source_fetch_waits_out_a_busy_backend(self) -> None:
        url = "https://example.test/source"
        busy = urllib.error.HTTPError(url, 503, "Backend.max_conn reached", {}, None)
        response = Mock()
        response.read.return_value = b"source"
        with (
            patch.object(
                refresh_mcp_auth_denominator.urllib.request,
                "urlopen",
                side_effect=[busy, busy, busy, response],
            ),
            patch.object(refresh_mcp_auth_denominator.time, "sleep") as sleep,
        ):
            self.assertEqual(refresh_mcp_auth_denominator.fetch_source(url), "source")
        self.assertEqual([call.args for call in sleep.call_args_list], [(1,), (2,), (4,)])

    def test_mcp_source_fetch_fails_after_bounded_retries(self) -> None:
        failure = urllib.error.URLError("reset")
        with (
            patch.object(
                refresh_mcp_auth_denominator.urllib.request,
                "urlopen",
                side_effect=failure,
            ) as urlopen,
            patch.object(refresh_mcp_auth_denominator.time, "sleep") as sleep,
            self.assertRaises(urllib.error.URLError),
        ):
            refresh_mcp_auth_denominator.fetch_source(
                "https://example.test/source"
            )
        self.assertEqual(urlopen.call_count, 6)
        self.assertEqual([call.args for call in sleep.call_args_list], [(1,), (2,), (4,), (8,), (16,)])

    def test_authoritative_denominator_is_complete_and_evidenced(self) -> None:
        data = json.loads(MATRIX.read_text())
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertEqual(data["mcp_protocol_version"], "2026-07-28")
        requirements = data["requirements"]
        self.assertGreaterEqual(len(requirements), 20)
        ids = [item["id"] for item in requirements]
        self.assertEqual(len(ids), len(set(ids)))
        for item in requirements:
            with self.subTest(item=item["id"]):
                self.assertRegex(item["source_url"], r"^https://(modelcontextprotocol\.io|developers\.openai\.com)/")
                self.assertTrue(item["requirement"])
                self.assertIn(item["strength"], {"must", "should", "openai_required", "openai_recommended"})
                self.assertIn(item["applicability"], {"applicable", "not_applicable"})
                self.assertIn(item["status"], {"pass", "partial", "gap", "not_applicable"})
                self.assertTrue(item["implementation"])
                self.assertTrue(item["test_id"] or item.get("subordinate_row_ids"))
                if item["status"] == "pass":
                    self.assertTrue(item.get("verification_commands"), item["id"])
                    for command in item["verification_commands"]:
                        if command.startswith("scripts/ci/openai-auth-conformance.sh "):
                            self.assertIn("scripts/ci/openai-auth-conformance.sh", workflow)
                        elif command.startswith("python3 scripts/ci/mcp_auth_normative_conformance.py "):
                            self.assertIn("python3 scripts/ci/mcp_auth_normative_conformance.py", workflow)
                        else:
                            self.assertIn(command, workflow, f"{item['id']} command is not run by CI")
                for path in item["evidence_paths"]:
                    self.assertTrue((ROOT / path.split(":", 1)[0]).exists(), path)

    def test_openai_tool_auth_denominator_is_explicit(self) -> None:
        data = json.loads(MATRIX.read_text())
        by_id = {item["id"]: item for item in data["requirements"]}
        for requirement_id in ["OAI-AUTH-001", "OAI-AUTH-002", "OAI-AUTH-003", "OAI-AUTH-004"]:
            self.assertIn(requirement_id, by_id)

    def test_openai_pass_rows_use_requirement_specific_ci_harness(self) -> None:
        data = json.loads(MATRIX.read_text())
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        harness = ROOT / "scripts/ci/openai-auth-conformance.sh"
        self.assertTrue(harness.exists())
        self.assertIn("scripts/ci/openai-auth-conformance.sh", workflow)
        listed = subprocess.run(
            [str(harness), "--list"], cwd=ROOT, capture_output=True, text=True, check=False,
        )
        self.assertEqual(listed.returncode, 0, listed.stderr)
        supported = set(listed.stdout.splitlines())
        for item in data["requirements"]:
            if not item["id"].startswith("OAI-AUTH-") or item["status"] != "pass":
                continue
            with self.subTest(item=item["id"]):
                expected = f"scripts/ci/openai-auth-conformance.sh {item['id']}"
                self.assertEqual(item.get("verification_commands"), [expected])
                self.assertIn(item["id"], supported)

    def test_current_openai_denominator_is_clause_bound_and_dispositioned(self) -> None:
        data = json.loads(OPENAI_NORMATIVE.read_text())
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertEqual(
            data["source_url"], "https://developers.openai.com/plugins/build/auth.md"
        )
        self.assertRegex(data["source_sha256"], r"^[0-9a-f]{64}$")
        self.assertIn("refresh_openai_auth_denominator.py --check", workflow)
        rows = data["requirements"]
        self.assertGreaterEqual(len(rows), 20)
        self.assertEqual(len({row["id"] for row in rows}), len(rows))
        supported = set(
            subprocess.run(
                [str(ROOT / "scripts/ci/openai-auth-conformance.sh"), "--list"],
                cwd=ROOT, capture_output=True, text=True, check=True,
            ).stdout.splitlines()
        )
        mcp_rows = {
            row["id"]: row
            for row in json.loads(NORMATIVE.read_text())["requirements"]
        }
        for row in rows:
            with self.subTest(row=row["id"]):
                self.assertTrue(row["source_excerpt"])
                self.assertTrue(row["disposition"])
                self.assertIn(row["status"], {"pass", "not_applicable"})
                if row["status"] == "pass":
                    self.assertEqual(row["applicability"], "applicable")
                    verification_ids = row.get("verification_ids") or [row.get("verification_id")]
                    self.assertTrue(all(verification_ids))
                    for verification_id in verification_ids:
                        if verification_id.startswith("MCP-2026-"):
                            self.assertEqual(mcp_rows[verification_id]["status"], "pass")
                        else:
                            self.assertIn(verification_id, supported)
                else:
                    self.assertEqual(row["applicability"], "not_applicable")
                    self.assertIsNone(row["verification_id"])

    def test_openai_recommended_operations_are_content_evidenced(self) -> None:
        oauth = (ROOT / "docs/runtime/OAUTH.md").read_text()
        operations = (ROOT / "docs/OPERATIONS.md").read_text()
        self.assertIn("https://chatgpt.com/connector_platform_oauth_redirect", oauth)
        self.assertIn("https://chatgpt.com/oauth/client.json", oauth)
        self.assertIn("MCP Inspector", operations)
        self.assertIn("trusted testers", operations)
        for topic in ["revocation", "refresh", "scope"]:
            self.assertIn(topic, operations.lower())

    def test_backup_restore_drill_is_executable(self) -> None:
        completed = subprocess.run(
            ["python3", str(ROOT / "scripts/ci/auth_backup_restore_drill.py")],
            cwd=ROOT, capture_output=True, text=True, check=False,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn(
            "test sqlite::extracted_tests::offline_auth_recovery_set_restores_real_schema_ciphertext_and_signing_key ... ok",
            completed.stdout,
        )
        self.assertIn("auth backup restore drill passed", completed.stdout)

    def test_backup_restore_drill_rejects_non_singleton_results(self) -> None:
        for count in (0, 2):
            with (
                self.subTest(matched_tests=count),
                patch.object(
                    auth_backup_restore_drill.subprocess,
                    "run",
                    return_value=subprocess.CompletedProcess(
                        args=[], returncode=0,
                        stdout=f"test result: ok. {count} passed; 0 failed; 0 ignored;\n",
                        stderr="",
                    ),
                ),
                redirect_stdout(io.StringIO()),
                self.assertRaisesRegex(SystemExit, "exactly one passing test"),
            ):
                auth_backup_restore_drill.main()

    def test_backup_restore_drill_propagates_cargo_failure(self) -> None:
        with (
            patch.object(
                auth_backup_restore_drill.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(
                    args=["cargo", "test"], returncode=1,
                    stdout="test result: ok. 1 passed; 0 failed; 0 ignored;\n",
                    stderr="",
                ),
            ),
            redirect_stdout(io.StringIO()),
            self.assertRaises(subprocess.CalledProcessError),
        ):
            auth_backup_restore_drill.main()

    def test_full_mcp_normative_denominator_is_preserved(self) -> None:
        data = json.loads(NORMATIVE.read_text())
        self.assertEqual(data["protocol_version"], "2026-07-28")
        self.assertRegex(data["source_revision"], r"^[0-9a-f]{40}$")
        self.assertEqual(len(data["sources"]), 4)
        # Two keyword-parser artifacts ("SHOULD to" and "MUST.") were not
        # actor obligations and are deliberately excluded from the denominator.
        self.assertEqual(len(data["requirements"]), 132)
        strengths = {}
        for row in data["requirements"]:
            strengths[row["strength"]] = strengths.get(row["strength"], 0) + 1
        self.assertEqual(strengths, {"must": 82, "must_not": 11, "should": 37, "should_not": 2})
        self.assertEqual(set(data["source_sha256"]), set(data["sources"]))
        self.assertEqual(len({row["id"] for row in data["requirements"]}), len(data["requirements"]))
        for row in data["requirements"]:
            self.assertIn(row["strength"], {"must", "must_not", "should", "should_not"})
            self.assertTrue(row["requirement"])
            self.assertIn(row["applicability"], {"applicable", "not_applicable"})
            self.assertIn(row["status"], {"pass", "partial", "gap", "not_applicable"})
            self.assertTrue(row["implementation"])
            self.assertTrue(row["actor"])
            self.assertTrue(row["evidence_paths"])
            expected_status = "not_applicable" if row["id"] in {
                "MCP-2026-AUTH-CLIENT-REGISTRATION-004",
                "MCP-2026-AUTH-CLIENT-REGISTRATION-005",
                "MCP-2026-AUTH-CLIENT-REGISTRATION-006",
                "MCP-2026-AUTH-CLIENT-REGISTRATION-007",
            } else "pass"
            self.assertEqual(row["status"], expected_status)
            if expected_status == "pass":
                self.assertTrue(row["assertion_test_ids"] or row.get("subordinate_row_ids"))
                self.assertFalse(row["assertion_test_ids"] and row.get("subordinate_row_ids"))
            else:
                self.assertIsNone(row["test_id"])
                self.assertEqual(row["assertion_test_ids"], [])
                self.assertEqual(row.get("subordinate_row_ids", []), [])
            self.assertEqual(
                row["applicability"],
                "not_applicable" if expected_status == "not_applicable" else "applicable",
            )
            self.assertEqual(
                row.get("verification_commands"),
                [f"python3 scripts/ci/mcp_auth_normative_conformance.py {row['id']}"],
            )
            for path in row["evidence_paths"]:
                self.assertTrue((ROOT / path).exists(), path)

    def test_every_mcp_normative_row_resolves_to_an_invoked_test(self) -> None:
        data = json.loads(NORMATIVE.read_text())
        harness = ROOT / "scripts/ci/mcp_auth_normative_conformance.py"
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertIn("python3 scripts/ci/mcp_auth_normative_conformance.py", workflow)
        listed = subprocess.run(
            ["python3", str(harness), "--list"], cwd=ROOT,
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(listed.returncode, 0, listed.stderr)
        self.assertEqual(set(listed.stdout.splitlines()), {row["id"] for row in data["requirements"]})
        for row in data["requirements"]:
            resolved = subprocess.run(
                ["python3", str(harness), "--resolve", row["id"]], cwd=ROOT,
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(resolved.returncode, 0, resolved.stderr)
            resolved_ids = json.loads(resolved.stdout)
            if row.get("subordinate_row_ids"):
                self.assertTrue(resolved_ids)
            else:
                self.assertEqual(resolved_ids, row["assertion_test_ids"])

    def test_mcp_assertion_manifest_is_explicit_and_source_bound(self) -> None:
        import hashlib
        normative = json.loads(NORMATIVE.read_text())
        coverage = json.loads(COVERAGE.read_text())
        by_id = {entry["row_id"]: entry for entry in coverage["coverage"]}
        self.assertEqual(len(by_id), 132)
        self.assertEqual(set(by_id), {row["id"] for row in normative["requirements"]})
        publisher = (ROOT / "scripts/ci/publish_mcp_auth_disposition.py").read_text()
        self.assertNotIn("if number <=", publisher)
        for row in normative["requirements"]:
            entry = by_id[row["id"]]
            self.assertEqual(
                entry["source_requirement_sha256"],
                hashlib.sha256(row["requirement"].encode()).hexdigest(),
            )
            self.assertEqual(entry["assertion_test_ids"], row["assertion_test_ids"])
            self.assertEqual(entry["assertion_evidence"], row["assertion_evidence"])
            self.assertEqual(
                entry.get("subordinate_row_ids", []),
                row.get("subordinate_row_ids", []),
            )
            self.assertEqual(
                [item["test_id"] for item in row["assertion_evidence"]],
                row["assertion_test_ids"],
            )
            self.assertTrue(all(item["behavior"].strip() for item in row["assertion_evidence"]))
            self.assertTrue(entry["asserted_obligation"])
            self.assertTrue(entry["implementation"])

        graph = {
            row["id"]: row.get("subordinate_row_ids", [])
            for row in normative["requirements"]
        }
        def visit(row_id: str, path: tuple[str, ...] = ()) -> None:
            self.assertNotIn(row_id, path, f"aggregate cycle: {path + (row_id,)}")
            for subordinate_id in graph[row_id]:
                self.assertIn(subordinate_id, graph)
                visit(subordinate_id, path + (row_id,))
        for row_id in graph:
            visit(row_id)

        reuse = Counter(
            test_id
            for row in normative["requirements"]
            for test_id in row["assertion_test_ids"]
        )
        self.assertFalse(
            {test_id: count for test_id, count in reuse.items() if count > 10},
            "one behavioral test cannot credibly prove an unbounded set of heterogeneous clauses",
        )

    def test_curated_mcp_summary_cannot_contradict_normative_disposition(self) -> None:
        summary = json.loads(MATRIX.read_text())
        mcp = [row for row in summary["requirements"] if row["id"].startswith("MCP-AUTH-")]
        self.assertFalse([row for row in mcp if row["status"] in {"partial", "gap"}])
        for row in mcp:
            if row["status"] == "pass":
                self.assertTrue(row.get("verification_commands"))
                self.assertFalse(any("cargo test -p" in command for command in row["verification_commands"]))

    def test_source_refresh_is_a_required_ci_gate(self) -> None:
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertIn("python3 scripts/ci/refresh_mcp_auth_denominator.py --check", workflow)

    def test_coverage_workflow_keeps_meaningful_auth_floor(self) -> None:
        # Coverage is a nightly signal that never delays the CI workflow
        # release-please consumes.
        coverage = (ROOT / ".github/workflows/rust-coverage.yml").read_text()
        self.assertIn("schedule:", coverage)
        self.assertNotIn("pull_request:", coverage)
        self.assertIn("--critical-minimum 30", coverage)
        self.assertIn("--critical crates/labby-auth/src/", coverage)


if __name__ == "__main__":
    unittest.main()
