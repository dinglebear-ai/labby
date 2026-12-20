"""Behavioral checks for the MCP extension conformance driver."""
import contextlib
import http.client
import http.server
import io
import json
import tempfile
import threading
import time
from pathlib import Path
import unittest

from scripts.ci.mcp_extension_conformance import (
    BASELINE,
    PINS,
    argument_parser,
    compare,
    latest_checks,
    load_baseline,
    relay_handler,
)


@contextlib.contextmanager
def running(handler):
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            thread.join(timeout=3)


def check(check_id, status):
    return {"id": check_id, "status": status}


# How the conformance runner stamps a result directory (src/runner/utils.ts).
STAMP = "2026-12-20T10-11-12-345Z"


class CompareTests(unittest.TestCase):
    def test_unlisted_failure_fails(self):
        problems = compare({"events-poll": [check("a", "FAILURE")]}, {})
        self.assertEqual(len(problems), 1)
        self.assertIn("unexpected failure a", problems[0])

    def test_listed_failure_that_passes_is_stale(self):
        problems = compare({"events-poll": [check("a", "SUCCESS")]}, {"events-poll": {"a": "why"}})
        self.assertEqual(len(problems), 1)
        self.assertIn("stale baseline entry a", problems[0])

    def test_warnings_and_skips_are_not_failures(self):
        results = {"s": [check("a", "WARNING"), check("b", "SKIPPED"), check("c", "SUCCESS")]}
        self.assertEqual(compare(results, {}), [])

    def test_baseline_for_a_scenario_that_did_not_run_fails(self):
        problems = compare({}, {"events-poll": {"a": "why"}})
        self.assertIn("did not run", problems[0])

    def test_matching_baseline_passes(self):
        results = {"s": [check("a", "FAILURE"), check("b", "SUCCESS")]}
        self.assertEqual(compare(results, {"s": {"a": "why"}}), [])

    def test_a_scenario_that_reported_no_checks_fails(self):
        problems = compare({"events-poll": []}, {})
        self.assertEqual(len(problems), 1)
        self.assertIn("reported no checks", problems[0])


class ScenarioSelectionTests(unittest.TestCase):
    def test_an_unknown_scenario_name_is_refused(self):
        parser = argument_parser(json.loads(PINS.read_text()))
        required = ["--labby", "labby", "--output", "out"]
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            parser.parse_args([*required, "--scenario", "events-pol"])
        args = parser.parse_args([*required, "--scenario", "events-poll"])
        self.assertEqual(args.scenario, ["events-poll"])


class EvidenceTests(unittest.TestCase):
    def test_a_report_from_an_earlier_run_does_not_count(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = Path(tmp) / f"server-events-poll-{STAMP}" / "checks.json"
            report.parent.mkdir()
            report.write_text("[]")
            with self.assertRaisesRegex(RuntimeError, "from this run"):
                latest_checks(Path(tmp), "events-poll", time.time_ns() + 10**9)
            self.assertEqual(latest_checks(Path(tmp), "events-poll", 0), [])


    def test_a_scenario_never_reads_a_longer_named_scenarios_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = Path(tmp) / f"server-events-webhook-delivery-{STAMP}" / "checks.json"
            report.parent.mkdir()
            report.write_text(json.dumps([check("delivery", "SUCCESS")]))
            with self.assertRaisesRegex(RuntimeError, "no evidence for events-webhook"):
                latest_checks(Path(tmp), "events-webhook", 0)
            self.assertEqual(
                latest_checks(Path(tmp), "events-webhook-delivery", 0),
                [check("delivery", "SUCCESS")],
            )


class BaselineTests(unittest.TestCase):
    def test_every_entry_needs_a_reason(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "baseline.json"
            path.write_text(json.dumps({"scenarios": {"s": [{"check": "a"}]}}))
            with self.assertRaisesRegex(RuntimeError, "no reason"):
                load_baseline(path)

    def test_committed_baseline_names_only_pinned_scenarios(self):
        pinned = {scenario["name"] for scenario in json.loads(PINS.read_text())["scenarios"]}
        self.assertTrue(set(load_baseline(BASELINE)) <= pinned)

    def test_pins_are_full_commits_of_known_runners(self):
        pins = json.loads(PINS.read_text())
        for name, runner in pins["runners"].items():
            self.assertRegex(runner["commit"], r"^[0-9a-f]{40}$", name)
        for scenario in pins["scenarios"]:
            self.assertIn(scenario["runner"], pins["runners"])


class RelayTests(unittest.TestCase):
    def test_relay_adds_the_bearer_only_on_mcp_and_streams_the_body(self):
        seen = {}
        first_chunk_sent = threading.Event()
        release = threading.Event()

        class Upstream(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args):
                pass

            def do_POST(self):
                seen[self.path] = self.headers.get("Authorization")
                self.rfile.read(int(self.headers.get("Content-Length", "0")))
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(b"data: first\n\n")
                self.wfile.flush()
                first_chunk_sent.set()
                release.wait(5)
                self.wfile.write(b"data: second\n\n")

            do_GET = do_POST

        with running(Upstream) as upstream_port:
            with running(relay_handler(upstream_port, "secret")) as relay_port:
                conn = http.client.HTTPConnection("127.0.0.1", relay_port, timeout=5)
                conn.request("POST", "/mcp", b"{}", {"Authorization": "Bearer client"})
                response = conn.getresponse()
                self.assertEqual(response.status, 200)
                # The first event arrives before the upstream finishes.
                self.assertEqual(response.read1(64), b"data: first\n\n")
                release.set()
                self.assertEqual(response.read(), b"data: second\n\n")
                conn.close()

                conn = http.client.HTTPConnection("127.0.0.1", relay_port, timeout=5)
                conn.request("GET", "/mcp/server-card", headers={"Authorization": "Bearer client"})
                conn.getresponse().read()
                conn.close()

                conn = http.client.HTTPConnection("127.0.0.1", relay_port, timeout=5)
                conn.request("GET", "/mcp/labby-files/ticket", headers={"Authorization": "Bearer client"})
                conn.getresponse().read()
                conn.close()
        self.assertEqual(seen["/mcp"], "Bearer secret")
        self.assertIsNone(seen["/mcp/server-card"])
        self.assertEqual(seen["/mcp/labby-files/ticket"], "Bearer secret")


if __name__ == "__main__":
    unittest.main()
