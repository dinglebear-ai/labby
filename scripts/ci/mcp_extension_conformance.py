#!/usr/bin/env python3
"""Grade Labby against the official MCP extension conformance scenarios.

The released @modelcontextprotocol/conformance package does not ship Events
(SEP-3415), Server Cards (SEP-2127) or File Uploads (SEP-3635) scenarios yet.
They live in open pull requests on modelcontextprotocol/conformance, pinned by
commit in tools/verification/conformance/extensions/pins.json. This driver:

1. builds each pinned runner from its commit;
2. starts the official reference upstreams: the TypeScript SDK's events
   fixture (vendored under extensions/events-fixture) and the File Uploads
   fixture that ships with the files runner;
3. starts a production `labby serve` that proxies both upstreams, with its
   public URL on a loopback relay that adds the bearer credential, so requests
   still cross Labby's real authentication and access middleware;
4. runs every pinned scenario against Labby's root `/mcp` route and compares
   each failing check ID with a strict check-level baseline: an unlisted
   failure fails, and a listed check that no longer fails is a stale entry and
   fails too.

Only the relay is test code. It forwards bytes as they arrive, so push and
webhook streams reach the runner exactly as Labby writes them.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import http.client
import http.server
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

REPO_ROOT = Path(__file__).resolve().parents[2]
EXTENSIONS_DIR = REPO_ROOT / "tools/verification/conformance/extensions"
PINS = EXTENSIONS_DIR / "pins.json"
BASELINE = EXTENSIONS_DIR / "expected-failures.json"
EVENTS_FIXTURE = EXTENSIONS_DIR / "events-fixture"
FILES_FIXTURE = "examples/servers/typescript/file-uploads-server.ts"
FILES_FIXTURE_DEPS = "examples/servers/typescript"
TOKEN = "mcp-extension-conformance-token"
MAX_REQUEST_BYTES = 8 * 1024 * 1024
# Response headers the scenarios read, by lower-case name. Everything else,
# hop-by-hop framing included, stays behind the relay.
RELAYED_HEADERS = {
    name.lower(): name
    for name in (
        "Content-Type", "Content-Encoding", "Cache-Control", "ETag", "Location", "Vary",
        "WWW-Authenticate", "Mcp-Session-Id", "MCP-Protocol-Version",
        "Access-Control-Allow-Origin", "Access-Control-Allow-Methods",
        "Access-Control-Allow-Headers", "Access-Control-Expose-Headers",
        "Access-Control-Max-Age", "Retry-After", "Content-Range", "Accept-Ranges",
    )
}
URL_PATTERN = re.compile(r"(http://127\.0\.0\.1:\d+/mcp)")


def free_port() -> int:
    with contextlib.closing(socket.socket(socket.AF_INET, socket.SOCK_STREAM)) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def run(cmd: list[str], cwd: Path) -> None:
    subprocess.run(cmd, cwd=cwd, check=True, stdout=subprocess.DEVNULL)


def npm_ci(directory: Path) -> None:
    run(["npm", "ci", "--prefer-offline", "--ignore-scripts", "--no-audit", "--no-fund"], directory)


def checkout_runner(repository: str, commit: str, work: Path, patch: Path | None = None) -> Path:
    """Fetch, patch, install and build one runner commit, once per commit and patch."""
    suffix = "-" + hashlib.sha256(patch.read_bytes()).hexdigest()[:12] if patch else ""
    target = work / "runners" / (commit + suffix)
    if (target / "dist/index.js").is_file():
        return target
    target.mkdir(parents=True, exist_ok=True)
    run(["git", "init", "--quiet"], target)
    run(["git", "fetch", "--quiet", "--depth", "1", repository, commit], target)
    run(["git", "checkout", "--quiet", "FETCH_HEAD"], target)
    actual = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=target, check=True, capture_output=True, text=True
    ).stdout.strip()
    if actual != commit:
        raise RuntimeError(f"runner resolved to {actual}, expected {commit}")
    if patch:
        run(["git", "apply", str(patch.resolve())], target)
    npm_ci(target)
    run(["npm", "run", "build"], target)
    return target


class Fixture:
    """A child process that prints its MCP URL once it is listening."""

    def __init__(self, name: str, cmd: list[str], cwd: Path, log: Path, env=None):
        self.name = name
        self.log = log
        self.handle = log.open("w")
        self.process = subprocess.Popen(
            cmd, cwd=cwd, env=env, stdout=self.handle, stderr=subprocess.STDOUT,
            start_new_session=True,
        )

    def url(self, timeout: float = 60) -> str:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            match = URL_PATTERN.search(self.log.read_text(errors="replace"))
            if match:
                return match.group(1)
            if self.process.poll() is not None:
                break
            time.sleep(0.2)
        raise RuntimeError(f"{self.name} fixture did not start; see {self.log}")

    def stop(self) -> None:
        if self.process.poll() is None:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(self.process.pid, signal.SIGTERM)
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(self.process.pid, signal.SIGKILL)
                self.process.wait()
        self.handle.close()


def relay_handler(upstream_port: int, token: str):
    """Loopback relay: adds the bearer to `/mcp` and streams every response."""

    class Relay(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_args):
            pass  # Never log request headers or credentials.

        def forward(self):
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                self.send_error(400)
                return
            if not 0 <= length <= MAX_REQUEST_BYTES or self.headers.get("Transfer-Encoding"):
                self.send_error(413)
                return
            body = self.rfile.read(length) if length else None
            headers = {
                key: value for key, value in self.headers.items()
                if key.lower() not in {"host", "connection", "authorization", "content-length"}
            }
            # The MCP address, and Labby's files relay transfers under it,
            # whose targets say credentials: include (the runner's fetch sends
            # none). Public paths such as the server card stay unauthenticated.
            path = self.path.split("?", 1)[0]
            if path == "/mcp" or path.startswith("/mcp/labby-files/"):
                headers["Authorization"] = "Bearer " + token
            conn = http.client.HTTPConnection("127.0.0.1", upstream_port, timeout=120)
            try:
                conn.request(self.command, self.path, body, headers)
                response = conn.getresponse()
                self.send_response(response.status)
                for key, value in response.getheaders():
                    name = RELAYED_HEADERS.get(key.lower())
                    if name is None:
                        continue
                    # Never let a header value split the response.
                    self.send_header(name, value.replace("\r", "").replace("\n", ""))
                self.send_header("Transfer-Encoding", "chunked")
                self.send_header("Connection", "close")
                self.end_headers()
                while chunk := response.read1(65536):
                    self.wfile.write(b"%x\r\n%s\r\n" % (len(chunk), chunk))
                    self.wfile.flush()
                self.wfile.write(b"0\r\n\r\n")
            except (OSError, http.client.HTTPException):
                pass  # The runner closed the stream or Labby went away.
            finally:
                conn.close()

        do_GET = do_POST = do_PUT = do_DELETE = do_OPTIONS = forward

    return Relay


def wait_ready(port: int, process: subprocess.Popen, log: Path) -> None:
    for _ in range(120):
        if process.poll() is not None:
            break
        with contextlib.suppress(OSError):
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/ready", timeout=2) as response:
                if response.status == 200:
                    return
        time.sleep(0.5)
    raise RuntimeError(f"Labby did not become ready; see {log}")


def latest_checks(output: Path, scenario: str, since_ns: int) -> list[dict]:
    """The report this run wrote; an older one in a reused --output never counts."""
    # The runner names it `server-<scenario>-<ISO time, ":" and "." as "-">`;
    # matching the stamp keeps `events-webhook` off `events-webhook-delivery`.
    stamp = re.compile(rf"server-{re.escape(scenario)}-\d{{4}}-\d{{2}}-\d{{2}}T[\d-]+Z")
    files = [
        path for path in output.glob(f"server-{scenario}-*/checks.json")
        if stamp.fullmatch(path.parent.name) and path.stat().st_mtime_ns >= since_ns
    ]
    if not files:
        raise RuntimeError(f"no evidence for {scenario} from this run")
    return json.loads(max(files, key=lambda path: path.stat().st_mtime_ns).read_text())


def compare(results: dict[str, list[dict]], baseline: dict[str, dict[str, str]]) -> list[str]:
    """Strict check-level comparison; returns human-readable problems."""
    problems = []
    for scenario, checks in results.items():
        if not checks:
            problems.append(f"{scenario}: reported no checks; the runner did not grade it")
            continue
        expected = baseline.get(scenario, {})
        failing = {check["id"] for check in checks if check.get("status") == "FAILURE"}
        for check_id in sorted(failing - expected.keys()):
            check = next(c for c in checks if c["id"] == check_id)
            message = (check.get("errorMessage") or "")[:300]
            details = check.get("details")
            if details is not None:
                message += f" details: {json.dumps(details, sort_keys=True)[:800]}"
            problems.append(f"{scenario}: unexpected failure {check_id}: {message}")
        for check_id in sorted(expected.keys() - failing):
            problems.append(f"{scenario}: stale baseline entry {check_id} now passes; remove it")
    for scenario in sorted(baseline.keys() - results.keys()):
        problems.append(f"baseline names {scenario}, which did not run")
    return problems


def load_baseline(path: Path) -> dict[str, dict[str, str]]:
    raw = json.loads(path.read_text())
    baseline = {}
    for scenario, entries in raw.get("scenarios", {}).items():
        baseline[scenario] = {}
        for entry in entries:
            if not entry.get("reason"):
                raise RuntimeError(f"{scenario}: baseline entry {entry.get('check')} has no reason")
            baseline[scenario][entry["check"]] = entry["reason"]
    return baseline


def argument_parser(pins: dict) -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--labby", required=True, type=Path, help="labby binary under test")
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--work-dir", type=Path)
    parser.add_argument("--baseline", type=Path, default=BASELINE)
    parser.add_argument(
        "--scenario",
        action="append",
        choices=[s["name"] for s in pins["scenarios"]],
        help="run only these scenarios",
    )
    return parser


def main() -> int:
    pins = json.loads(PINS.read_text())
    args = argument_parser(pins).parse_args()
    baseline = load_baseline(args.baseline)
    scenarios = [s for s in pins["scenarios"] if not args.scenario or s["name"] in args.scenario]
    if args.scenario:
        baseline = {name: entries for name, entries in baseline.items() if name in args.scenario}
    # Absolute, because fixtures run with a checkout as their working directory.
    args.output = args.output.resolve()
    args.labby = args.labby.resolve()
    args.output.mkdir(parents=True, exist_ok=True)
    work = (args.work_dir or Path(tempfile.mkdtemp(prefix="labby-mcp-ext-"))).resolve()
    work.mkdir(parents=True, exist_ok=True)

    runners = {
        name: checkout_runner(pins["repository"], runner["commit"], work)
        for name, runner in pins["runners"].items()
        if any(s["runner"] == name for s in scenarios)
    }

    fixtures: list[Fixture] = []
    labby = None
    relay = None
    try:
        events_dir = work / "events-fixture"
        shutil.rmtree(events_dir, ignore_errors=True)
        shutil.copytree(EVENTS_FIXTURE, events_dir)
        npm_ci(events_dir)
        events = Fixture(
            "events", ["node", "--import", "tsx", "server.ts"], events_dir,
            args.output / "events-fixture.log", {**os.environ, "PORT": "0"},
        )
        fixtures.append(events)

        files_checkout = runners.get("files") or checkout_runner(
            pins["repository"], pins["runners"]["files"]["commit"], work
        )
        npm_ci(files_checkout / FILES_FIXTURE_DEPS)
        files = Fixture(
            "files",
            [str(files_checkout / FILES_FIXTURE_DEPS / "node_modules/.bin/tsx"), FILES_FIXTURE],
            files_checkout, args.output / "files-fixture.log",
        )
        fixtures.append(files)
        events_url, files_url = events.url(), files.url()

        labby_port, relay_port = free_port(), free_port()
        relay = http.server.ThreadingHTTPServer(
            ("127.0.0.1", relay_port), relay_handler(labby_port, TOKEN)
        )
        threading.Thread(target=relay.serve_forever, daemon=True).start()

        home = work / "labby-home"
        shutil.rmtree(home, ignore_errors=True)
        home.mkdir(mode=0o700)
        (home / "config.toml").write_text(
            "[code_mode]\nenabled = false\n\n"
            f'[[upstream]]\nname = "events"\nurl = "{events_url}"\n\n'
            f'[[upstream]]\nname = "files"\nurl = "{files_url}"\n'
        )
        labby_log = args.output / "labby-server.log"
        env = {
            **os.environ,
            "HOME": str(home),
            "LABBY_HOME": str(home),
            "LABBY_MCP_HTTP_TOKEN": TOKEN,
            "LABBY_AUTH_MODE": "bearer",
            "LABBY_E2E_BOOTSTRAP_STATIC_OWNER": "1",
            # Discover every upstream before serving, so the first tools/list
            # already carries the fixtures' control tools.
            "LABBY_MCP_PROXY_AGGREGATE": "1",
            # The card's remote must name the address the runner connects to.
            "LABBY_PUBLIC_URL": f"http://127.0.0.1:{relay_port}",
            "LABBY_LOG": "labby=warn,labby_gateway=warn",
        }
        with labby_log.open("w") as handle:
            labby = subprocess.Popen(
                [str(args.labby), "serve", "--mcp-events", "--host", "127.0.0.1",
                 "--port", str(labby_port)],
                env=env, stdout=handle, stderr=subprocess.STDOUT, start_new_session=True,
            )
        wait_ready(labby_port, labby, labby_log)

        results = {}
        for scenario in scenarios:
            runner = runners[scenario["runner"]]
            cmd = [
                "node", str(runner / "dist/index.js"), "server",
                "--url", f"http://127.0.0.1:{relay_port}/mcp",
                "--scenario", scenario["name"],
                "--output-dir", str(args.output),
            ]
            if "timeout_ms" in scenario:
                cmd += ["--timeout", str(scenario["timeout_ms"])]
            started_ns = time.time_ns()
            with (args.output / f"{scenario['name']}.log").open("w") as handle:
                subprocess.run(cmd, stdout=handle, stderr=subprocess.STDOUT, check=False)
            results[scenario["name"]] = latest_checks(args.output, scenario["name"], started_ns)

        summary = {
            name: {
                "passed": sum(c.get("status") == "SUCCESS" for c in checks),
                "failed": sorted(c["id"] for c in checks if c.get("status") == "FAILURE"),
                "warnings": sorted(c["id"] for c in checks if c.get("status") == "WARNING"),
                "skipped": sorted(c["id"] for c in checks if c.get("status") == "SKIPPED"),
            }
            for name, checks in results.items()
        }
        (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
        problems = compare(results, baseline)
        for name, entry in summary.items():
            print(f"{name}: {entry['passed']} passed, {len(entry['failed'])} failed "
                  f"({len(baseline.get(name, {}))} expected)")
        if problems:
            print("\n".join(problems), file=sys.stderr)
            # The artifact holds the whole log; the job log gets its warnings,
            # so a failure that only happens in CI can be read where it ran.
            with contextlib.suppress(OSError):
                noted = [line for line in labby_log.read_text(errors="replace").splitlines()
                         if "WARN" in line or "ERROR" in line]
                if noted:
                    print("Labby warnings and errors (last 40):", file=sys.stderr)
                    print("\n".join(line[:400] for line in noted[-40:]), file=sys.stderr)
            return 1
        print("Labby MCP extension conformance matched its baseline")
        return 0
    finally:
        if relay:
            relay.shutdown()
        if labby and labby.poll() is None:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(labby.pid, signal.SIGTERM)
            with contextlib.suppress(subprocess.TimeoutExpired):
                labby.wait(timeout=15)
            if labby.poll() is None:
                os.killpg(labby.pid, signal.SIGKILL)
        for fixture in fixtures:
            fixture.stop()


if __name__ == "__main__":
    sys.exit(main())
