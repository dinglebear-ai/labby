#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

failed=0

forbidden_paths=(
  crates/labby-apis/src/acp.rs
  crates/labby-apis/src/acp
  crates/labby-apis/src/acp_registry.rs
  crates/labby-apis/src/acp_registry
  crates/labby-apis/src/mcpregistry.rs
  crates/labby-apis/src/mcpregistry
  crates/labby-apis/src/marketplace.rs
  crates/labby-apis/src/marketplace
  crates/labby-apis/src/device_runtime.rs
  crates/labby-apis/src/device_runtime
  crates/labby-apis/src/deploy.rs
  crates/labby-apis/src/deploy
  crates/labby/src/access/dev_container.rs
  crates/labby/src/dispatch/dev_containers.rs
  crates/labby/src/dispatch/dev_containers
  crates/labby-runtime/src/dev_container_runtime.rs
  crates/labby-primitives/src/dev_container.rs
  apps/web/components/registry
  apps/web/lib/api/mcpregistry-client.ts
  apps/web/lib/hooks/use-registry.ts
  config/acp-adapters.package.json
  config/acp-providers.docker.json
  plugins/scripts/acp-smoke-check
  .config/incus
  .github/workflows/build-incus-image.yml
  .github/workflows/incus-image.yml
  crates/labby/src/cli/incus.rs
  crates/labby/src/dispatch/setup/incus.rs
  scripts/incus-bootstrap.sh
  crates/labby-agent-host/src/acp.rs
  crates/labby-agent-host/src/acp
  crates/labby-tailcat
  crates/labby/src/dispatch/tailcat.rs
  crates/labby/src/dispatch/tailcat
  packages/labby-tailcat-browser
  packages/labby-microsandbox
  tools/tailcat-bridge
  apps/tauri
  crates/labby/src/desktop_install.rs
  crates/labby-auth/src/authorize/desktop_handoff.rs
  .github/workflows/build-desktop.yml
  crates/labby/src/dispatch/fs
  crates/labby/src/dispatch/fs.rs
  crates/labby/src/api/services/fs.rs
  crates/labby/src/mcp/services/fs.rs
  apps/web/lib/fs
  crates/labby-apis/src/artifact_control.rs
  crates/labby-auth/src/depot_delegation.rs
  crates/labby-auth/src/managed_depot_delegation.rs
  crates/labby-auth/src/reauth.rs
  crates/labby-auth/src/reauth_browser.rs
  crates/labby-auth/src/sqlite/reauth.rs
  crates/labby-auth/src/sqlite/reauth_browser.rs
  crates/labby-primitives/src/authority_projection.rs
  crates/labby-primitives/src/canonical_json.rs
  crates/labby-runtime/src/phabby_delivery.rs
  crates/labby/src/access/outbox.rs
  crates/labby/src/api/services/depot.rs
  crates/labby/src/api/services/depot_publish.rs
  crates/labby/src/api/services/depot_read_access.rs
  crates/labby/src/api/services/depot_readiness.rs
  crates/labby/src/api/services/remote_control.rs
  crates/labby/src/config/depot.rs
  crates/labby/src/dispatch/artifact_control.rs
  crates/labby/src/dispatch/depot.rs
  crates/labby/src/dispatch/depot
  crates/labby/src/dispatch/depot_publish.rs
  crates/labby/src/dispatch/remote_control.rs
  'apps/web/app/(admin)/administration'
  'apps/web/app/(admin)/bundles'
  'apps/web/app/(admin)/depot'
  'apps/web/app/(admin)/jobs'
  'apps/web/app/(admin)/publishing'
  'apps/web/app/(admin)/settings/depot'
  'apps/web/app/(admin)/sources'
  'apps/web/app/(admin)/uploads'
  apps/web/components/auth/reauth-dialog.tsx
  apps/web/components/depot
  apps/web/components/settings/depot-managed-sources.tsx
  apps/web/components/settings/depot-provider-dialog.tsx
  apps/web/components/settings/depot-providers-page.tsx
  apps/web/components/skills/artifact-control-plane.tsx
  apps/web/lib/api/artifact-control-client.ts
  apps/web/lib/api/artifact-upload-workflow.ts
  apps/web/lib/api/depot-client.ts
  apps/web/lib/auth/reauth.ts
  apps/web/lib/depot
)

for path in "${forbidden_paths[@]}"; do
  if [[ -e "$path" ]]; then
    printf 'retired-feature guard: forbidden path exists: %s
' "$path" >&2
    failed=1
  fi
done

active_roots=(
  Cargo.toml
  crates
  apps/web/app
  apps/web/components
  apps/web/lib
  config
  scripts
  plugins/scripts
  .github
)

forbidden_pattern='pub mod (acp|acp_registry|mcpregistry|marketplace|device_runtime|deploy)|feature = "(acp_registry|mcpregistry|marketplace|deploy|stash)"|labby_apis::(acp|acp_registry|mcpregistry|marketplace|device_runtime|deploy)|mcpregistry.url|ACP_SESSION_CWD|NodeRuntimeRole|DevicePreferences|ResolvedDeviceRuntime|Stash(Component|Revision|Origin|Provider|Target)|marketplace-stash|/v1/(acp|marketplace|nodes|fleet)|/dev/api/marketplace|marketplaceActionUrl|nodeDetailUrl|nodeLogsSearchUrl'
retired_stash_action_pattern='"(components\.list|component\.(get|create|import|workspace|save|revisions|export|deploy)|provider\.(link|push|pull)|target\.(add|remove))"'
retired_stash_listing_pattern='"(providers\.list|targets\.list)"'

# Portable POSIX grep, not ripgrep: this guard runs in the lightweight `changes`
# CI job, which installs no extra tooling. A missing `rg` previously made the
# scan silently pass while flipping the two presence checks below into false
# failures.
scan_roots=()
for root in "${active_roots[@]}"; do
  [[ -e "$root" ]] && scan_roots+=("$root")
done

if (( ${#scan_roots[@]} == 0 )); then
  printf 'retired-feature guard: no scannable roots found; refusing to pass vacuously\n' >&2
  exit 1
fi

# grep exits 0 on match, 1 on no match, >1 on error. Only 1 is a clean pass.
set +e
grep -rEn --binary-files=without-match \
  --exclude-dir=.git \
  --exclude-dir=target \
  --exclude-dir=node_modules \
  --exclude='check-retired-features.sh' \
  -- "$forbidden_pattern" "${scan_roots[@]}"
grep_status=$?
set -e

case "$grep_status" in
  0)
    printf 'retired-feature guard: forbidden active identifier found\n' >&2
    failed=1
    ;;
  1) ;;
  *)
    printf 'retired-feature guard: scan failed (grep exit %s)\n' "$grep_status" >&2
    failed=1
    ;;
esac

# The old Agent Artifact Manager action vocabulary must never reappear in
# executable product code. Documentation may name it only to explain retirement.
set +e
grep -rEn --binary-files=without-match \
  --exclude-dir=.git \
  --exclude-dir=target \
  --exclude-dir=node_modules \
  --exclude='check-retired-features.sh' \
  -- "$retired_stash_action_pattern" crates apps plugins
stash_action_status=$?
set -e

case "$stash_action_status" in
  0)
    printf 'retired-feature guard: retired Agent Artifact Manager action found\n' >&2
    failed=1
    ;;
  1) ;;
  *)
    printf 'retired-feature guard: retired action scan failed (grep exit %s)\n' "$stash_action_status" >&2
    failed=1
    ;;
esac

# The plural provider and target listings belonged to the same retired vocabulary.
set +e
grep -rEn --binary-files=without-match \
  --exclude-dir=.git \
  --exclude-dir=target \
  --exclude-dir=node_modules \
  --exclude='check-retired-features.sh' \
  -- "$retired_stash_listing_pattern" crates apps plugins
stash_listing_status=$?
set -e

case "$stash_listing_status" in
  0)
    printf 'retired-feature guard: retired Stash listing action found\n' >&2
    failed=1
    ;;
  1) ;;
  *)
    printf 'retired-feature guard: retired listing scan failed (grep exit %s)\n' "$stash_listing_status" >&2
    failed=1
    ;;
esac

require_present() {
  local pattern="$1" file="$2" message="$3"
  if [[ ! -f "$file" ]]; then
    printf 'retired-feature guard: %s (missing file: %s)\n' "$message" "$file" >&2
    failed=1
    return
  fi
  if ! grep -qE -- "$pattern" "$file"; then
    printf 'retired-feature guard: %s\n' "$message" >&2
    failed=1
  fi
}

require_absent() {
  local pattern="$1" file="$2" message="$3"
  if [[ -f "$file" ]] && grep -qE -- "$pattern" "$file"; then
    printf 'retired-feature guard: %s\n' "$message" >&2
    failed=1
  fi
}

require_present 'io\.modelcontextprotocol\.registry/publisher-provided' server.json \
  'server.json no longer publishes Labby to the official MCP Registry'
require_present 'dinglebear-ai/workflows/\.github/workflows/mcp-registry-publish\.yml@b2813662ca27ca8868752fb353d9dd568f2f97f9' .github/workflows/mcp-registry.yml 'MCP Registry publication must use the canonical pinned shared workflow'
require_absent 'auth-method:' .github/workflows/mcp-registry.yml 'MCP Registry caller must not pass the retired auth-method input'
require_present 'MCP_PRIVATE_KEY:.*secrets\.MCP_PRIVATE_KEY' .github/workflows/mcp-registry.yml 'MCP Registry publication must pass the DNS signing key to the shared workflow'
require_absent 'mcp-publisher|registry\.modelcontextprotocol\.io|MCP_REGISTRY_DOMAIN' .github/workflows/release.yml 'release.yml must not duplicate the shared MCP Registry publisher'
require_absent 'tootie\.tv' .github/workflows/mcp-registry.yml 'MCP Registry publication must not use the homelab tootie.tv domain'
require_present 'personal- or Team-scoped arbitrary' docs/services/STASH.md \
  'File Stash contract must remain limited to personal- or Team-scoped arbitrary files'
require_present 'stash://me/files/\{opaque_file_id\}' docs/services/STASH.md \
  'File Stash contract must preserve its opaque canonical resource URI'
require_present 'no components, revisions, workspaces' docs/services/STASH.md \
  'File Stash contract must explicitly exclude retired Agent Artifact Manager semantics'
require_present 'owned_shared_file_count' docs/services/STASH.md \
  'File Stash contract must define the shared summary statistic'
require_present 'AccessStore `PrincipalId`' docs/services/STASH.md \
  'File Stash contract must use the durable AccessStore principal identity'
require_present 'commit `pending` metadata' docs/services/STASH.md \
  'File Stash contract must retain its pending publication state'
require_present 'commit metadata as `committed`' docs/services/STASH.md \
  'File Stash contract must retain its committed publication state'
require_present 'Delete is destructive' docs/services/STASH.md \
  'File Stash contract must classify deletion as destructive'
require_present 'grant creation mutate state but are not destructive' docs/services/STASH.md \
  'File Stash contract must classify upload and grant creation as non-destructive mutations'
require_present '`invalid_param`, `not_found`, `conflict`, `quota_exceeded`, `busy`' docs/services/STASH.md \
  'File Stash contract must preserve stable error-kind names'
require_present 'RFC 5987 `filename\*`' docs/services/STASH.md \
  'File Stash contract must preserve safe download filename framing'

# The agent host is a generic AHP host, not the retired ACP service. Keep its
# safety contract written down; its provider module must not take the retired name.
# The one exception is spelled out whole, so that a wider one fails here. Its
# limits hold in the code by the tests named below.
require_present "^- \*\*The host never auto-approves\*\*, with one exception: calls to Labby's own tools, in a Codex session whose client asked for it when the session started, and never in read-only or plan mode\.$" \
  docs/services/AGENT_HOST.md \
  'Agent host contract must forbid auto-approving permission requests, with the one exception for Labby'"'"'s own tools'
for limit in \
  crates/labby-agent-host/src/host/tests.rs:only_labbys_own_server_can_be_approved \
  crates/labby-agent-host/src/host/tests/reopen.rs:a_name_that_was_approved_is_not_after_the_agent_starts_again \
  crates/labby-agent-host/src/host/tests.rs:only_a_codex_session_can_have_calls_approved \
  crates/labby-agent-host/src/map/tests/approvals.rs:a_client_that_did_not_ask_is_still_asked \
  crates/labby-agent-host/src/map/tests/approvals.rs:only_tool_calls_of_labbys_own_server_are_approved \
  crates/labby-agent-host/src/map/tests/approvals.rs:another_server_named_labby_is_not_approved \
  crates/labby-agent-host/src/map/tests/approvals.rs:a_question_that_no_open_call_waits_for_is_not_approved \
  crates/labby-agent-host/src/map/tests/approvals.rs:nothing_is_approved_while_the_session_only_reads_or_plans \
  crates/labby-agent-host/src/map/tests/approvals.rs:an_approval_is_in_the_log; do
  require_present "^async fn ${limit#*:}\(" "${limit%%:*}" \
    "Agent host must keep the test ${limit#*:}, a limit of what it approves"
done
require_present '^fn claude_is_told_to_keep_old_chats_whatever_else_it_is_told\(' \
  crates/labby-agent-host/src/provider/tests.rs \
  'Agent host must keep the test that its Claude sessions delete no old chats'
require_present 'reachable through Code Mode' docs/services/AGENT_HOST.md \
  'Agent host contract must keep the route out of Code Mode and agent tokens'
require_present 'Nothing is dropped' docs/services/AGENT_HOST.md \
  'Agent host contract must keep verbatim passthrough of unmapped ACP messages'

if (( failed != 0 )); then
  exit 1
fi

printf 'retired-feature guard passed
'
