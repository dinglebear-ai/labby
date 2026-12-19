#!/usr/bin/env bash
set -euo pipefail

# Verify Labby's production rmcp pin, then run the independent upstream
# stock rmcp 3.7.0 fixture against the 2026-07-28 dated protocol, Labby-native
# multi-hop proxying, the direct stdio proxy probe, and the separately scored
# extension suite.
#
# JavaScript dependencies are installed exactly once before any scenario runs.
# This avoids concurrent npx cache mutation when scenarios are executed in CI.

if [[ "${1:-}" == "--help" || "${1:-}" == "-h" ]]; then
  cat <<'EOF'
Usage: scripts/ci/mcp-conformance.sh [--direct-proxy-only|--check-sdk-pin]

Runs the pinned MCP conformance suite and a direct stdio proxy probe.
--direct-proxy-only runs only the real Labby + fixture stdio server scenario.
--check-sdk-pin validates the production SDK pin without building or running scenarios.
Set MCP_CONFORMANCE_OUTPUT_DIR to choose the artifact directory.
LABBY_RMCP_FIXTURE_REPOSITORY may select a local mirror of the exact production SDK pin.
EOF
  exit 0
fi

direct_proxy_only=false
check_sdk_pin_only=false
if [[ "${1:-}" == "--check-sdk-pin" ]]; then
  check_sdk_pin_only=true
  shift
fi
if [[ "${1:-}" == "--direct-proxy-only" ]]; then
  direct_proxy_only=true
  shift
fi
if [[ $# -ne 0 ]]; then
  echo "unknown argument: $1" >&2
  exit 2
fi

LABBY_RMCP_REPOSITORY="${LABBY_RMCP_REPOSITORY:-https://github.com/dinglebear-ai/rust-sdk.git}"
LABBY_RMCP_REVISION="${LABBY_RMCP_REVISION:-46cf2df8302864d42edede56a37cdd76779bc53a}"
# Override only to use a local mirror containing an unpublished candidate during development.
LABBY_RMCP_FIXTURE_REPOSITORY="${LABBY_RMCP_FIXTURE_REPOSITORY:-$LABBY_RMCP_REPOSITORY}"
RMCP_FIXTURE_VERSION="${RMCP_FIXTURE_VERSION:-3.7.0}"
RMCP_TAG="${RMCP_TAG:-rmcp-v${RMCP_FIXTURE_VERSION}}"
RMCP_COMMIT="${RMCP_COMMIT:-5d6a11f2ae022f513aec0f6e0f10f89a57891a7f}"
MCP_CONFORMANCE_VERSION="${MCP_CONFORMANCE_VERSION:-0.2.0-alpha.12}"
MCP_SPEC_VERSION="${MCP_SPEC_VERSION:-2026-07-28}"
MCP_CONFORMANCE_PORT="${MCP_CONFORMANCE_PORT:-18002}"
MCP_CONFORMANCE_LABBY_PORT="${MCP_CONFORMANCE_LABBY_PORT:-18003}"
MCP_CONFORMANCE_DIRECT_PROXY_PORT="${MCP_CONFORMANCE_DIRECT_PROXY_PORT:-18004}"
MCP_CONFORMANCE_OUTPUT_DIR="${MCP_CONFORMANCE_OUTPUT_DIR:-target/mcp-conformance}"

repo_root="$(git rev-parse --show-toplevel)"
if [[ "$MCP_CONFORMANCE_OUTPUT_DIR" = /* ]]; then
  output_dir="$MCP_CONFORMANCE_OUTPUT_DIR"
else
  output_dir="${repo_root}/${MCP_CONFORMANCE_OUTPUT_DIR}"
fi
cargo_target_dir="${CARGO_TARGET_DIR:-${repo_root}/target}"
dated_baseline="${repo_root}/tools/verification/conformance/expected-failures-dated.yaml"
extension_baseline="${repo_root}/tools/verification/conformance/expected-failures-extensions.yaml"
production_baseline="${repo_root}/tools/verification/conformance/expected-failures-production.yaml"
work_dir="$(mktemp -d "${TMPDIR:-/tmp}/labby-mcp-conformance.XXXXXX")"
rmcp_target_dir="${CARGO_TARGET_DIR:-${work_dir}/rust-sdk/target}"
server_pid=""
labby_pid=""
direct_proxy_pid=""
cleanup_initial_attempts=30
cleanup_term_attempts=20
cleanup_poll_interval=0.1

owned_job_exists() {
  local pid="$1"
  jobs -p | grep -Fxq -- "$pid"
}

owned_process_is_alive() {
  local pid="$1"
  owned_job_exists "$pid" && kill -0 "$pid" 2>/dev/null
}

reap_owned_process_if_exited() {
  local pid="$1"
  if owned_job_exists "$pid" && ! kill -0 "$pid" 2>/dev/null; then
    wait "$pid" 2>/dev/null || true
  fi
}

stop_owned_process() {
  local pid="$1"
  local initial_signal="$2"
  local role="$3"
  if ! owned_process_is_alive "$pid"; then
    reap_owned_process_if_exited "$pid"
    return 0
  fi
  kill "-$initial_signal" "$pid" 2>/dev/null || true
  for _ in $(seq 1 "$cleanup_initial_attempts"); do
    if ! owned_process_is_alive "$pid"; then
      reap_owned_process_if_exited "$pid"
      return 0
    fi
    sleep "$cleanup_poll_interval"
  done
  echo "cleanup: $role process $pid did not exit after $initial_signal; escalating" >&2
  if [[ "$initial_signal" != TERM ]] && owned_process_is_alive "$pid"; then
    kill -TERM "$pid" 2>/dev/null || true
    for _ in $(seq 1 "$cleanup_term_attempts"); do
      if ! owned_process_is_alive "$pid"; then
        reap_owned_process_if_exited "$pid"
        return 1
      fi
      sleep "$cleanup_poll_interval"
    done
  fi
  if owned_process_is_alive "$pid"; then
    kill -KILL "$pid" 2>/dev/null || true
  fi
  for _ in $(seq 1 "$cleanup_term_attempts"); do
    if ! owned_process_is_alive "$pid"; then
      reap_owned_process_if_exited "$pid"
      return 1
    fi
    sleep "$cleanup_poll_interval"
  done
  echo "cleanup: $role process $pid remained alive after KILL" >&2
  return 1
}

cleanup() {
  local status="$?"
  local cleanup_failed=0
  trap - EXIT
  if [[ -n "$direct_proxy_pid" ]]; then
    stop_owned_process "$direct_proxy_pid" INT "direct proxy" || cleanup_failed=1
  fi
  if [[ -n "$server_pid" ]]; then
    stop_owned_process "$server_pid" TERM "stock conformance server" || cleanup_failed=1
  fi
  if [[ -n "$labby_pid" ]]; then
    stop_owned_process "$labby_pid" TERM "Labby server" || cleanup_failed=1
  fi
  rm -rf "$work_dir" || cleanup_failed=1
  if [[ "$status" -eq 0 ]] && [[ "$cleanup_failed" -ne 0 ]]; then
    status=1
  fi
  exit "$status"
}
trap cleanup EXIT

python3 "${repo_root}/scripts/ci/check_mcp_sdk_pin.py" \
  "${repo_root}/Cargo.toml" "$LABBY_RMCP_REPOSITORY" "$LABBY_RMCP_REVISION"

if [[ "$check_sdk_pin_only" == true ]]; then
  exit 0
fi

mkdir -p "$output_dir"

run_direct_proxy() {
  local ready_file="${work_dir}/direct-proxy-ready.json"
  local error_file="${work_dir}/direct-proxy.stderr"
  local child_pid_file="${work_dir}/direct-proxy-child.pid"
  local direct_home="${work_dir}/direct-home"
  mkdir -p "$direct_home"

  # Identical to the top-level build below so the second invocation is a
  # no-op rather than a third distinct fingerprint.
  cargo build -p labby --all-features --features proxy-testkit --locked \
    --bins \
    --example mcp_multihop_conformance
  HOME="$direct_home" LABBY_HOME="$direct_home" LABBY_LOG="labby=warn" \
    "${cargo_target_dir}/debug/labby" --json proxy --local --auth none \
    --port "$MCP_CONFORMANCE_DIRECT_PROXY_PORT" \
    "${cargo_target_dir}/debug/stdio-mcp-fixture" --pid-file "$child_pid_file" \
    >"$ready_file" 2>"$error_file" &
  direct_proxy_pid="$!"

  local ready=false
  for _ in $(seq 1 100); do
    if [[ -s "$ready_file" ]] && jq --exit-status \
      '.url and (.local_addr | startswith("127.0.0.1:"))' "$ready_file" >/dev/null 2>&1; then
      ready=true
      break
    fi
    if ! kill -0 "$direct_proxy_pid" 2>/dev/null; then
      break
    fi
    sleep 0.1
  done
  if [[ "$ready" != true ]]; then
    # Preserve a bounded diagnostic after the temporary work tree is removed.
    # This fixture uses auth=none and the log is still capped defensively.
    tail -c 65536 "$error_file" >"${output_dir}/direct-proxy-readiness.stderr" || true
    echo "direct stdio proxy did not become ready" >&2
    return 1
  fi

  local direct_url
  direct_url="$(jq -r .url "$ready_file")"
  local method marker body_file status
  for method_marker in \
    'tools/list|fixture.echo' \
    'resources/list|fixture://status' \
    'prompts/list|fixture.prompt'; do
    IFS='|' read -r method marker <<<"$method_marker"
    body_file="${work_dir}/direct-${method//\//-}.body"
    status="$(curl --silent --show-error --max-time 10 \
      --output "$body_file" --write-out '%{http_code}' \
      --header 'Content-Type: application/json' \
      --header 'Accept: application/json, text/event-stream' \
      --header 'MCP-Protocol-Version: 2026-07-28' \
      --header "Mcp-Method: ${method}" \
      --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"${method}\",\"params\":{\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\",\"io.modelcontextprotocol/clientInfo\":{\"name\":\"direct-proxy-conformance\",\"version\":\"1\"},\"io.modelcontextprotocol/clientCapabilities\":{}}}}" \
      "$direct_url")"
    if [[ "$status" != 200 ]] || ! grep -Fq "$marker" "$body_file"; then
      echo "direct proxy ${method} failed with HTTP ${status}" >&2
      return 1
    fi
  done

  kill -INT "$direct_proxy_pid"
  local stopped=false
  for _ in $(seq 1 100); do
    if ! kill -0 "$direct_proxy_pid" 2>/dev/null; then
      stopped=true
      break
    fi
    sleep 0.1
  done
  if [[ "$stopped" != true ]]; then
    tail -c 65536 "$error_file" >"${output_dir}/direct-proxy-shutdown.stderr" || true
    kill -TERM "$direct_proxy_pid" 2>/dev/null || true
    for _ in $(seq 1 50); do
      if ! kill -0 "$direct_proxy_pid" 2>/dev/null; then
        break
      fi
      sleep 0.1
    done
    if kill -0 "$direct_proxy_pid" 2>/dev/null; then
      kill -KILL "$direct_proxy_pid" 2>/dev/null || true
    fi
    wait "$direct_proxy_pid" 2>/dev/null || true
    direct_proxy_pid=""
    echo "direct stdio proxy did not exit after Ctrl+C" >&2
    return 1
  fi
  wait "$direct_proxy_pid"
  direct_proxy_pid=""
  if [[ -f "$child_pid_file" ]] && kill -0 "$(<"$child_pid_file")" 2>/dev/null; then
    echo "direct proxy fixture child survived Ctrl+C" >&2
    return 1
  fi

  cat >"${output_dir}/direct-proxy.json" <<'EOF'
{
  "auth": "none",
  "bind": "loopback",
  "cleanup": "passed",
  "fixture": "stdio-mcp-fixture",
  "primitives": ["prompts", "resources", "tools"],
  "result": "passed",
  "runtime": "labby"
}
EOF
}

if [[ "$direct_proxy_only" == true ]]; then
  run_direct_proxy
  echo "Direct proxy conformance results written to ${output_dir}"
  exit 0
fi

git clone --quiet --depth 1 --branch "$RMCP_TAG" \
  https://github.com/modelcontextprotocol/rust-sdk.git \
  "${work_dir}/rust-sdk"

actual_commit="$(git -C "${work_dir}/rust-sdk" rev-parse HEAD)"
if [[ "$actual_commit" != "$RMCP_COMMIT" ]]; then
  echo "rmcp tag ${RMCP_TAG} resolved to ${actual_commit}, expected ${RMCP_COMMIT}" >&2
  exit 1
fi

fixture_locks="${repo_root}/tools/verification/conformance"
mkdir -p "${work_dir}/js"
cp "${fixture_locks}"/package{,-lock}.json "${work_dir}/js/"
if [[ "$MCP_CONFORMANCE_VERSION" == "$(node -p "require(process.argv[1]).dependencies['@modelcontextprotocol/conformance']" "${fixture_locks}/package.json")" ]]; then
  npm_config_cache="${work_dir}/npm-cache" npm ci --prefix "${work_dir}/js" --ignore-scripts --no-audit --no-fund
else
  # Explicit local qualification against a different runner version.
  npm_config_cache="${work_dir}/npm-cache" npm install --prefix "${work_dir}/js" --ignore-scripts --no-audit --no-fund "@modelcontextprotocol/conformance@${MCP_CONFORMANCE_VERSION}"
fi

cp "${fixture_locks}/dated-sdk.Cargo.lock" "${work_dir}/rust-sdk/Cargo.lock"

conformance="${work_dir}/js/node_modules/.bin/conformance"

cargo build \
  --locked --manifest-path "${work_dir}/rust-sdk/Cargo.toml" \
  -p mcp-conformance
cargo test \
  --locked --manifest-path "${work_dir}/rust-sdk/Cargo.toml" \
  -p mcp-conformance \
  --bin conformance-server
cargo build -p labby --all-features --features proxy-testkit --locked \
  --bins \
  --example mcp_multihop_conformance

# Exercise a real client -> root Labby -> middle Labby -> leaf chain. The
# driver verifies modern discovery; multi-page tools, prompts, resources, and
# templates; tool and MRTR forwarding; task lifecycle; progress and cancellation;
# mutable subscription catalogs; resource reads; completion; and provenance.
"${cargo_target_dir}/debug/examples/mcp_multihop_conformance" driver \
  >"${output_dir}/labby-multihop.log" 2>&1
grep --fixed-strings --line-regexp "Labby multi-hop conformance passed" \
  "${output_dir}/labby-multihop.log" >/dev/null

# Exercise Labby's real authenticated, stateless HTTP boundary with production
# tools. The upstream conformance fixture remains necessary because the dated
# suite calls synthetic image/audio/resource/prompt tools that must not be
# exposed by a production Labby catalog.
conformance_token="mcp-conformance-test-token"
# This smoke test asserts the direct gateway descriptor, independently of the
# product default catalog regime. Bind its configuration to an isolated home.
smoke_home="${work_dir}/home"
mkdir -m 700 "$smoke_home"
printf '[code_mode]\nenabled = false\n' >"${smoke_home}/config.toml"
HOME="$smoke_home" LABBY_HOME="$smoke_home" LABBY_MCP_HTTP_TOKEN="$conformance_token" \
  LABBY_AUTH_MODE=bearer LABBY_E2E_BOOTSTRAP_STATIC_OWNER=1 \
  LABBY_LOG="labby=warn,labby_auth=warn" \
  "${cargo_target_dir}/debug/labby" serve \
  --host 127.0.0.1 --port "$MCP_CONFORMANCE_LABBY_PORT" \
  >"${output_dir}/labby-server.log" 2>&1 &
labby_pid="$!"
labby_ready=false

for _ in $(seq 1 30); do
  if curl --fail --silent --show-error --output /dev/null \
    "http://127.0.0.1:${MCP_CONFORMANCE_LABBY_PORT}/ready"; then
    labby_ready=true
    break
  fi
  sleep 1
done

if [[ "$labby_ready" != true ]]; then
  echo "Labby MCP smoke server did not become ready" >&2
  exit 1
fi

mcp_request='{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"independent-auth-smoke","version":"1"},"io.modelcontextprotocol/clientCapabilities":{}}}}'
unauth_status="$(curl --silent --show-error \
  --output "${output_dir}/labby-unauthenticated.json" \
  --write-out '%{http_code}' \
  --header 'Content-Type: application/json' \
  --header 'Accept: application/json, text/event-stream' \
  --header 'MCP-Protocol-Version: 2026-07-28' \
  --header 'Mcp-Method: tools/list' \
  --data "$mcp_request" \
  "http://127.0.0.1:${MCP_CONFORMANCE_LABBY_PORT}/mcp")"
if [[ "$unauth_status" != 401 ]]; then
  echo "unauthenticated Labby MCP request returned HTTP ${unauth_status}, expected 401" >&2
  exit 1
fi

auth_status="$(curl --silent --show-error \
  --output "${output_dir}/labby-tools-list.json" \
  --write-out '%{http_code}' \
  --header "Authorization: Bearer ${conformance_token}" \
  --header 'Content-Type: application/json' \
  --header 'Accept: application/json, text/event-stream' \
  --header 'MCP-Protocol-Version: 2026-07-28' \
  --header 'Mcp-Method: tools/list' \
  --data "$mcp_request" \
  "http://127.0.0.1:${MCP_CONFORMANCE_LABBY_PORT}/mcp")"
if [[ "$auth_status" != 200 ]]; then
  echo "authenticated Labby MCP request returned HTTP ${auth_status}, expected 200" >&2
  exit 1
fi
jq --exit-status '.jsonrpc == "2.0" and .id == 1 and (.result.tools | map(.name) | index("gateway") != null)' \
  "${output_dir}/labby-tools-list.json" >/dev/null

LABBY_CONFORMANCE_TOKEN="$conformance_token" python3 "${repo_root}/scripts/ci/mcp_conformance_labby.py" server \
  --port "$MCP_CONFORMANCE_LABBY_PORT" --runner "$conformance" \
  --output "${output_dir}/labby-official"

# Score the dated protocol against rmcp's purpose-built fixture catalog.
PORT="$MCP_CONFORMANCE_PORT" \
  "${rmcp_target_dir}/debug/conformance-server" \
  >"${output_dir}/server.log" 2>&1 &
server_pid="$!"
server_ready=false

for _ in $(seq 1 30); do
  if curl --silent --output /dev/null \
    "http://127.0.0.1:${MCP_CONFORMANCE_PORT}/mcp"; then
    server_ready=true
    break
  fi
  sleep 1
done

if [[ "$server_ready" != true ]]; then
  echo "rmcp conformance fixture server did not become ready" >&2
  exit 1
fi

"$conformance" server \
  --url "http://127.0.0.1:${MCP_CONFORMANCE_PORT}/mcp" \
  --requirements "$MCP_SPEC_VERSION" \
  --expected-failures "$dated_baseline" \
  -o "${output_dir}/server-dated"

# Keep post-release and optional failures enforceable: --requirements reports
# unscored failures without failing its exit status.
"$conformance" server \
  --url "http://127.0.0.1:${MCP_CONFORMANCE_PORT}/mcp" \
  --suite all --spec-version "$MCP_SPEC_VERSION" \
  --expected-failures "$dated_baseline" \
  -o "${output_dir}/server-latest"

server_extensions=(
  tasks-lifecycle tasks-capability-negotiation tasks-wire-fields
  tasks-request-state-removal tasks-mrtr-input tasks-request-headers
  tasks-dispatch-and-envelope tasks-status-notifications
  tasks-required-task-error tasks-mrtr-composition
  sep-2640-skills-directory sep-2640-skills-enumeration sep-2640-skills-manifest
)
for scenario in "${server_extensions[@]}"; do
  "$conformance" server \
    --url "http://127.0.0.1:${MCP_CONFORMANCE_PORT}/mcp" \
    --scenario "$scenario" \
    --expected-failures "$extension_baseline" \
    -o "${output_dir}/server-extensions"
done

# Session lifecycle and SSE retry belong to the legacy wire, not stateless HTTP.
"$conformance" server \
  --url "http://127.0.0.1:${MCP_CONFORMANCE_PORT}/mcp" \
  --scenario server-session-lifecycle --spec-version 2025-11-25 \
  -o "${output_dir}/server-legacy"
"$conformance" client \
  --command "${rmcp_target_dir}/debug/conformance-client" \
  --scenario sse-retry --spec-version 2025-11-25 \
  -o "${output_dir}/client-legacy"

"$conformance" client \
  --command "${rmcp_target_dir}/debug/conformance-client" \
  --requirements "$MCP_SPEC_VERSION" \
  -o "${output_dir}/client-dated"

"$conformance" client \
  --command "${rmcp_target_dir}/debug/conformance-client" \
  --suite all --spec-version "$MCP_SPEC_VERSION" \
  -o "${output_dir}/client-latest"

"$conformance" client \
  --command "${rmcp_target_dir}/debug/conformance-client" \
  --suite extensions \
  --expected-failures "$extension_baseline" \
  -o "${output_dir}/client-extensions"

# The stock SDK client does not implement all optional authorization extensions.
# Qualify the actual production fork's public APIs separately, against its own
# strict baseline (the scenarios stock rmcp 3.16 also fails).
git init --quiet "${work_dir}/production-sdk"
git -C "${work_dir}/production-sdk" fetch --quiet --depth 1 \
  "$LABBY_RMCP_FIXTURE_REPOSITORY" "$LABBY_RMCP_REVISION"
git -C "${work_dir}/production-sdk" checkout --quiet --detach FETCH_HEAD
if [[ "$(git -C "${work_dir}/production-sdk" rev-parse HEAD)" != "$LABBY_RMCP_REVISION" ]]; then
  echo "production SDK fixture does not match the pinned revision" >&2
  exit 1
fi
cp "${fixture_locks}/production-sdk.Cargo.lock" "${work_dir}/production-sdk/Cargo.lock"
CARGO_TARGET_DIR="$rmcp_target_dir" cargo build --locked --manifest-path "${work_dir}/production-sdk/Cargo.toml" \
  -p mcp-conformance --bin conformance-client
"$conformance" client \
  --command "${rmcp_target_dir}/debug/conformance-client" \
  --suite extensions \
  --expected-failures "$production_baseline" \
  -o "${output_dir}/production-client-extensions"

# Exercise the gateway's production Skills client, not the SDK fixture, which
# does not implement these scenario-specific host operations.
skills_client_command="$(python3 -c 'import shlex, sys; print(shlex.join(["python3", sys.argv[1], "client", "--binary", sys.argv[2]]))' \
  "${repo_root}/scripts/ci/mcp_conformance_labby.py" "${cargo_target_dir}/debug/labby")"
for scenario in sep-2640-client-no-prefetch sep-2640-client-verify-digest \
  sep-2640-client-verify-size sep-2640-client-verify-frontmatter; do
  "$conformance" client \
    --command "$skills_client_command" \
    --scenario "$scenario" --spec-version "$MCP_SPEC_VERSION" --force \
    -o "${output_dir}/labby-client-skills"
  python3 "${repo_root}/scripts/ci/mcp_conformance_labby.py" evidence \
    --output "${output_dir}/labby-client-skills" --scenario "$scenario"
done

run_direct_proxy

echo "MCP conformance results written to ${output_dir}"
