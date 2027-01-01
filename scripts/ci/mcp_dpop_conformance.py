#!/usr/bin/env python3
"""Grade Labby's DPoP support against the official MCP conformance scenarios.

`auth/dpop` and `auth/dpop-nonce` grade Labby as the client of a server that
takes DPoP: the runner starts this script as its client, which starts a Labby,
signs it in to the runner's server and calls a tool there through Code Mode.
`auth/dpop-server-validation` grades how Labby's own `/mcp` checks tokens and proofs.

The runner is a pinned pull request commit (see extensions/pins.json) with a
small patch, because Labby refuses an authorization server on another loopback
address and needs more claims in its tokens than the runner mints. Every check
must pass; there is no list of expected failures.

The runner's authorization-server scenario is not used: it needs someone to sign
in with a real login provider.
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from scripts.ci.mcp_extension_conformance import (  # noqa: E402
    PINS,
    checkout_runner,
    compare,
    free_port,
    wait_ready,
)

CLIENT_SCENARIOS = ("auth/dpop", "auth/dpop-nonce")
SERVER_SCENARIO = "auth/dpop-server-validation"
# Labby asks clients for no nonce.
NOT_APPLICABLE = {"sep-1932-server-nonce"}
TOKEN = "mcp-dpop-conformance-token"
SECRET = "mcp-dpop-conformance-secret"
DPOP_ON = "[mcp.extensions.dpop]\nenabled = true\n"
VERSION = "2026-07-28"


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_args):
        return None


OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect)


def fetch(method: str, url: str, body: bytes | None = None, headers: dict | None = None):
    """Status, headers and text of one local request; redirects are not followed."""
    request = urllib.request.Request(url, body, headers or {}, method=method)
    try:
        response = OPENER.open(request, timeout=60)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        return response.status, response.headers, response.read().decode()


def expect(status: int, answer: tuple, step: str) -> tuple:
    if answer[0] != status:
        raise RuntimeError(f"{step}: HTTP {answer[0]}: {answer[2][:500]}")
    return answer


@contextlib.contextmanager
def labby(binary: Path, config: str, log: Path, env: dict[str, str]):
    """A production `labby serve` with a home of its own; yields (address, home)."""
    with tempfile.TemporaryDirectory(prefix="labby-dpop-") as directory:
        home, port = Path(directory), free_port()
        address = f"http://127.0.0.1:{port}"
        (home / "config.toml").write_text(config)
        inherited = {k: v for k, v in os.environ.items() if not k.lower().endswith("_proxy")}
        with log.open("w") as handle:
            process = subprocess.Popen(
                [str(binary), "serve", "--host", "127.0.0.1", "--port", str(port)],
                env={
                    **inherited,
                    "HOME": directory,
                    "LABBY_HOME": directory,
                    "LABBY_PUBLIC_URL": address,
                    "LABBY_MCP_HTTP_TOKEN": TOKEN,
                    "LABBY_E2E_BOOTSTRAP_STATIC_OWNER": "1",
                    "LABBY_TOKEN_ENCRYPTION_KEY": "11" * 32,
                    "LABBY_OAUTH_ENCRYPTION_KEY": base64.b64encode(b"k" * 32).decode(),
                    "LABBY_LOG": "labby=warn,labby_gateway=warn,labby_auth=info",
                    **{name: value.replace("{address}", address) for name, value in env.items()},
                },
                stdout=handle, stderr=subprocess.STDOUT, start_new_session=True,
            )
        try:
            wait_ready(port, process, log)
            yield address, home
        finally:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(process.pid, signal.SIGTERM)
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait()


def act_as_client(binary: Path, log: Path, server: str) -> None:
    """Sign a Labby in to `server` and call its tool from Code Mode."""
    config = DPOP_ON + (
        f'[[upstream]]\nname = "peer"\nurl = "{server}"\n'
        '[upstream.oauth]\nmode = "authorization_code_pkce"\n'
        '[upstream.oauth.registration]\nstrategy = "dynamic"\n'
    )
    bearer = {"Authorization": f"Bearer {TOKEN}", "Content-Type": "application/json"}
    with labby(binary, config, log, {"LABBY_AUTH_MODE": "bearer"}) as (address, _home):
        start = fetch(
            "POST", f"{address}/v1/gateway/oauth/start", b'{"upstream": "peer"}', bearer
        )
        sign_in = json.loads(expect(200, start, "start")[2])["authorization_url"]
        callback = expect(302, fetch("GET", sign_in), "sign-in")[1]["Location"]
        finished = fetch("GET", callback)
        if finished[0] >= 400:
            raise RuntimeError(f"callback: HTTP {finished[0]}: {finished[2][:500]}")
        call = {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {"code": "async () => callTool('peer::test-tool', {})"},
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": VERSION,
                    "io.modelcontextprotocol/clientInfo": {"name": "conformance", "version": "1"},
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
            },
        }
        answer = fetch("POST", f"{address}/mcp", json.dumps(call).encode(), {
            **bearer,
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": VERSION,
            "Mcp-Method": "tools/call",
            "Mcp-Name": "codemode",
        })
        if '"isError":true' in expect(200, answer, "tool call")[2]:
            raise RuntimeError(f"tool call: {answer[2][:800]}")


def base64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def server_environment(address: str, home: Path) -> dict[str, str]:
    """Let the runner sign tokens as this Labby, with the claims Labby's own have."""
    form = urllib.parse.urlencode({
        "grant_type": "client_credentials", "client_id": "conformance", "client_secret": SECRET,
        "resource": f"{address}/mcp", "scope": "lab",
    }).encode()
    answer = fetch("POST", f"{address}/token", form,
                   {"Content-Type": "application/x-www-form-urlencoded"})
    payload = json.loads(expect(200, answer, "token")[2])["access_token"].split(".")[1]
    claims = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))
    # PKCS #8 v2 DER with an Ed25519 key: the seed starts at byte 16, and the
    # public key is at the end. Despite its name the file is not PEM.
    der = (home / "auth-jwt.pem").read_bytes()
    jwk = {"kty": "OKP", "crv": "Ed25519", "alg": "EdDSA",
           "d": base64url(der[16:48]), "x": base64url(der[-32:])}
    return {
        "DPOP_ISSUER": claims["iss"],
        "DPOP_ISSUER_PRIVATE_JWK": json.dumps(jwk),
        "DPOP_TOKEN_CLAIMS": json.dumps(claims),
    }


def grade(runner: Path, output: Path, scenario: str, arguments: list[str], env=None) -> list[dict]:
    """Run one scenario in an output directory of its own and return its checks."""
    evidence = output / scenario.replace("/", "-")
    shutil.rmtree(evidence, ignore_errors=True)
    evidence.mkdir(parents=True)
    with (evidence / "runner.log").open("w") as log:
        finished = subprocess.run(
            ["node", str(runner / "dist/index.js"), *arguments,
             "--scenario", scenario, "--output-dir", str(evidence)],
            stdout=log, stderr=subprocess.STDOUT, check=False, env={**os.environ, **(env or {})},
        )
    reports = list(evidence.rglob("checks.json"))
    if len(reports) != 1:
        raise RuntimeError(f"{scenario}: expected one report, found {len(reports)}")
    checks = json.loads(reports[0].read_text())
    # The runner also fails when its client does, which no check records.
    if finished.returncode != 0 and not any(c.get("status") == "FAILURE" for c in checks):
        raise RuntimeError(f"{scenario}: the runner failed; see {evidence / 'runner.log'}")
    return checks


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--labby", required=True, type=Path, help="labby binary under test")
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--work-dir", type=Path)
    parser.add_argument("--as-client", metavar="LOG", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("server", nargs="?", help=argparse.SUPPRESS)
    args = parser.parse_args()
    binary, output = args.labby.resolve(), args.output.resolve()
    if args.as_client:
        act_as_client(binary, args.as_client, args.server)
        return 0

    output.mkdir(parents=True, exist_ok=True)
    work = (args.work_dir or Path(tempfile.mkdtemp(prefix="labby-mcp-dpop-"))).resolve()
    work.mkdir(parents=True, exist_ok=True)
    pins = json.loads(PINS.read_text())
    pin = pins["runners"]["dpop"]
    runner = checkout_runner(pins["repository"], pin["commit"], work, PINS.parent / pin["patch"])

    results = {}
    for scenario in CLIENT_SCENARIOS:
        log = output / f"labby-{scenario.replace('/', '-')}.log"
        command = shlex.join([
            sys.executable, str(Path(__file__).resolve()), "--labby", str(binary),
            "--output", str(output), "--as-client", str(log),
        ])
        results[scenario] = grade(
            runner, output, scenario, ["client", "--command", command, "--timeout", "120000"]
        )
    machine = [{
        "client_id": "conformance", "client_secret": SECRET,
        "resources": ["{address}/mcp"], "scopes": ["lab:read", "lab"],
    }]
    environment = {
        "LABBY_AUTH_MODE": "oauth",
        "LABBY_AUTH_PROVIDER": "google",
        "LABBY_GOOGLE_CLIENT_ID": "unused",
        "LABBY_GOOGLE_CLIENT_SECRET": "unused",
        "LABBY_AUTH_ADMIN_EMAIL": "admin@example.com",
        "LABBY_AUTH_MACHINE_CLIENTS_JSON": json.dumps(machine),
    }
    with labby(binary, DPOP_ON, output / "labby-server.log", environment) as (address, home):
        results[SERVER_SCENARIO] = grade(
            runner, output, SERVER_SCENARIO, ["server", "--url", f"{address}/mcp"],
            server_environment(address, home),
        )

    for name, checks in results.items():
        counts = {
            status: sorted(c["id"] for c in checks if c.get("status") == status)
            for status in ("SUCCESS", "FAILURE", "WARNING", "SKIPPED")
        }
        print(f"{name}: {len(counts['SUCCESS'])} passed, {len(counts['FAILURE'])} failed, "
              f"warnings {counts['WARNING']}, skipped {counts['SKIPPED']}")
    problems = compare(results, {})
    problems += [
        f"{name}: {check['id']} ended as {check['status']}"
        for name, checks in results.items() for check in checks
        if check.get("status") in ("WARNING", "SKIPPED") and check["id"] not in NOT_APPLICABLE
    ]
    if problems:
        print("\n".join(problems), file=sys.stderr)
        return 1
    print("Labby passed the official DPoP conformance scenarios")
    return 0


if __name__ == "__main__":
    sys.exit(main())
