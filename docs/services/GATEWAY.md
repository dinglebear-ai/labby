---
title: "Gateway Management"
created: "2026-07-30"
updated: "2026-12-26"
---

# Gateway Management

Labby exposes a first-class `gateway` management surface for the upstream MCP proxy defined in [UPSTREAM.md](./UPSTREAM.md).

The `gateway` service owns upstream MCP configuration and runtime reconciliation. It does not own unrelated host identity or orchestration concerns.

Use it when you want to inspect, test, add, update, remove, or reload `[[upstream]]` entries without editing `$LABBY_HOME/config.toml` (normally `~/.labby/config.toml`) by hand.

## Scope

- `[[upstream]]` in `$LABBY_HOME/config.toml` (normally `~/.labby/config.toml`) remains the persisted source of truth.
- `gateway.*` actions mutate that config, reconcile runtime state, and trigger MCP list-changed notifications when the merged catalog changes.
- In-flight MCP requests keep using the pool they already captured. New requests observe the swapped pool after reconcile completes.
- gateway management is exposed by the running Labby gateway host through CLI, MCP, API, and web surfaces

Secrets remain indirect:

- config and management responses may include `bearer_token_env`
- token values are never returned
- token values are never written into TOML
- saving a changed value in `.env` reloads the daemon and reconnects the upstreams that use it, including under the host service's `EnvironmentFile=`; a different value set in the external process environment needs a restart
- tool exposure filters are stored as names/patterns only; the gateway never rewrites upstream tool payloads

## Actions

The complete gateway action inventory is generated from `ActionSpec`:

- [generated action catalog](../generated/action-catalog.md)
- [generated action catalog JSON](../generated/action-catalog.json)

Labby uses `destructive` only for actions that can permanently lose data that
cannot be quickly and easily regenerated with minimal effort. Reversible gateway
lifecycle work is still admin-gated, but it is not destructive under that
definition. In particular, clearing OAuth tokens, enabling/disabling an
upstream, and killing restartable upstream processes do not require destructive
confirmation.

Runtime views include optional `server_name`, `server_version`, and
`protocol_version` from the connected upstream's negotiated server information.
These are peer-reported metadata; missing values do not prove the upstream is
absent. Runtime inspection does not start a connection just to fill them in.

### Local Stdio Owner

A standalone `labby mcp` process runs as the operating-system user who owns
`$LABBY_HOME`. It has no network listener, and its requests carry no
authentication context or verified identity. Labby treats that caller as the
local owner of the installation. It may run installation-scoped `gateway.*`
actions (`gateway.add`, `gateway.update`, `gateway.mcp.enable`,
`gateway.mcp.disable`, `gateway.remove`, `gateway.list`, `gateway.oauth.authorize`, and the other
platform gateway actions) without a set-up access store. These actions use the
same validation and atomic configuration writes as the daemon.

The grant has limits:

- It applies only to the stdio transport. Loopback HTTP is not a local owner,
  because any local process can connect to it. HTTP callers, including
  unauthenticated loopback callers, keep the access-store authority rules.
- Team-scoped actions (a `team_id` parameter or a Team-bound route) still need
  a verified Team member.
- When `labby mcp` finds a running daemon, it forwards requests to that daemon.
  The daemon then applies its own authority rules.

The CLI does not fall back to local state. `labby server add`, `enable`, and
`disable` still need a reachable daemon (see
[Remote gateway authority](../design/REMOTE_GATEWAY_TARGET.md)). A local
program that cannot start `labby serve` can spawn `labby mcp` and call these
actions over stdio.

### Seed Upstreams For A New Labby

Use one of the supported routes to give a new Labby a prepared set of
upstreams, some enabled and others present but disabled:

- **Before the first run.** Write `$LABBY_HOME/config.toml` with
  `config_version = 1` and one `[[upstream]]` table for each server. Set
  `enabled = false` on the servers that must be present but off. See
  [Runtime Configuration](../runtime/CONFIG.md#gateway-upstreams). Use this
  route only when no `config.toml` exists, because it replaces the file.
- **On an existing configuration.** Spawn `labby mcp` and call `gateway.add`
  once for each server, with `params.spec` set to the upstream configuration,
  including `enabled`. `gateway.add` adds only. It refuses a name that is
  already configured and does not change existing servers. Skip or report the
  refused names. To preview, call `gateway.list` first and compare names.

`labby server import` reads MCP configurations that editors have installed. It
does not accept a seed file. A name that no scanned configuration has is listed
under `errors`, and the command then exits nonzero.

### Capability Observation

Gateway inspection distinguishes a catalog that has been observed to contain
zero items from a catalog that has not been discovered. The
`capability_observation` object accompanies server, runtime, and OAuth status
views. Its `scope` is `global` for ordinary upstreams or `credential` for an
OAuth credential scope. It does not disclose the credential subject.

Each family (`tools`, `resources`, `prompts`, and `skills`) carries a `state`
and nullable `discovered` and `exposed` counts:

| State | Meaning |
| --- | --- |
| `known` | The applicable catalog was observed; zero is a valid result. |
| `unknown` | No applicable observation is available; counts are not confirmed. |
| `stale` | A retained observation no longer describes a current connection or catalog. |
| `failed` | Discovery failed; do not interpret missing counts as an empty catalog. |

A completed initialization that explicitly does not advertise skills is a known
empty skills observation. While a catalog is retained, a failed refresh keeps
its previous measurement and failure diagnostic until a successful refresh
supersedes it. Retained counts do not confer exposure when the transport is
unavailable.

The older numeric count fields remain for compatibility. Clients that understand
`capability_observation` use its availability and scope when rendering counts
and totals, rather than treating a compatibility zero as proof of an empty
catalog. An incomplete total identifies the families whose counts are unknown,
stale, or failed.

`gateway.list`, `gateway.server.get`, `gateway.get`, and `gateway.mcp.list`
inspect the applicable cached observation without starting discovery. Explicit
`gateway.status` refresh discovers capabilities with the configured concurrency
and deadline bounds. OAuth status for a configured upstream observes the same
runtime credential catalog; temporary onboarding probes remain private.
Connection tests for OAuth upstreams label that private catalog as credential
scoped, including when the test discovers no capabilities.
Discovered tool, resource, and prompt inventories use the same credential scope
as their counts and retain the configured exposure rules.

Authentication, a live transport, and a known catalog are separate facts.
Optional resource or prompt discovery failures do not hide working tools.
Credential replacement or revocation and configuration changes invalidate or
fence observations; subject-specific catalogs are never published into the
global catalog. Installation, personal, Team, and protected-route authorization
continue to select the credential scope before inspection.

### Saving An Upstream And Protected Route

`gateway.add` and `gateway.update` accept an optional `protected_route` mutation
alongside the upstream `spec` or `patch`. The backend validates both drafts,
then commits configuration, credentials, and runtime reconciliation under one
configuration lease. A validation failure changes neither resource. A failed
reconciliation restores the previous configuration, including private OAuth
registration and scopes; browser read responses still expose only
`oauth_enabled`.

Use `{ "operation": "upsert", "route": { ... } }` to add a route or update an
existing route of that name. Include `name` to address an existing route with a
different replacement name. Use `{ "operation": "remove", "name": "route" }`
to remove one. Omitting `protected_route` leaves route policy unchanged; upstream
renames still update existing upstream references.

Combined saves currently support installation routes only. A selected Team or
a Team-qualified route returns `invalid_param` before any write; use the
separately scoped `gateway.protected_route.*` workflow for Team route changes.
Ordinary gateway edits with an unchanged route omit the nested mutation and
remain available with a Team selected. Startup-mounted `gateway_subset` routes
continue to require staged route actions and a restart.

### Restarting An Upstream Connection

`gateway.mcp.restart` replaces one enabled upstream's live connection without
touching its desired configuration. It is one transaction on that upstream's
connect gate: the owned connection is shut down, stale runtime processes left by
earlier gateway generations are reaped by the same
[ownership rule](#runtime-process-cleanup) as `gateway.mcp.cleanup`, and the
replacement connects. The response is `{completed, gateway, cleanup}`: the
scoped `GatewayView` plus the `GatewayCleanupView` for that reap. When the
restart is still running after the 20-second wait, the action returns
`{completed: false}` and the restart finishes in the background; a later
`gateway.get` or `gateway.mcp.list` shows the reconnected runtime.

Restarts are deduplicated per upstream: a request while one is already in
flight returns `{completed: false, in_flight: true}` at once and queues
nothing. A restart writes no configuration and never holds the configuration
mutation lease, so restarting many upstreams cannot block `gateway.add`,
`gateway.update`, `gateway.remove`, or `gateway.reload`.

The stop and cleanup phases are the transaction; whether the replacement
connects is runtime state, not the action's result. A reconnect that fails,
whether the caller was still waiting or not, is recorded as the upstream's
runtime `last_error`, and the action still completes with the view reporting
`connected: false` and that `last_error`, exactly as `gateway.test` reports a
failed probe. The upstream's tools stay listed, and the next tool call connects
again unless a hold or the circuit breaker's cooldown refuses it. The action
fails only when the transaction cannot run: the upstream is unknown or
disabled, the gateway runtime is not initialized, the configuration changed
under the connect gate, an HTTP 429
[holds new connects](./UPSTREAM.md#rate-limits-http-429) (kind `rate_limited`;
nothing is stopped), or the process cleanup failed.

### Runtime Process Cleanup

`gateway.mcp.restart`, `gateway.mcp.cleanup`, and `gateway.mcp.disable` with
`cleanup` signal only processes Labby can prove it started. The proof is the
runtime journal (`config.runtime.json` beside the configuration), which records
each registered stdio runtime's PID, process group, start ticks, boot, and the
gateway process that started it whenever a reload, restart, cleanup, or
`gateway.mcp.list` observes it. Command lines and server names are never
matched, so another program is out of reach even when it runs the same command.

A recorded process is stopped, with the process group Labby created for it, when
all of these hold:

- its PID still has the start ticks recorded during this boot and still leads its
  own group;
- the gateway that started it is this one or has exited (another running Labby
  that shares the configuration keeps its children);
- it is not registered to another upstream.

`aggressive` also stops descendants of those processes that moved to a process
group of their own. `dry_run` lists the same processes without signalling them,
and `likely_stale_count` in `gateway.mcp.list` counts exactly the leftovers a
cleanup would stop. A process that Labby did not record, or an older journal row
without a complete identity, is reported by neither and must be stopped by hand.
The `local_*` fields of the cleanup result are retained for clients and are
always zero.

Process identity is available on Linux only; elsewhere cleanup signals nothing.
Source: [owned processes](../../crates/labby-gateway/src/gateway/runtime/owned_process.rs).

OAuth upstreams are projected per calling subject: `gateway.get`,
`gateway.list`, and `gateway.mcp.list` report that subject's connection,
counts, and `last_error`, never another caller's. A subject connection that
fails stays visible as that view's `last_error` (sanitized, never token
material) until a connect for the same subject succeeds.

Unix-socket upstreams use the same runtime health projection. If a local socket
is absent, refuses a connection, times out, or exceeds the configured response
budget, that upstream becomes degraded/unhealthy without suppressing healthy
peers. `gateway.get`, `gateway.list`, `gateway.mcp.list`, and the Gateway Status
MCP App surface the resulting connection state and sanitized `last_error`.
Structured gateway logs identify `transport = "unix_socket"` and a classified
failure `kind` while redacting the filesystem socket path from the target.
When `auto_reconnect` is enabled, normal reprobe scheduling/backoff performs the
recovery; there is no socket-specific recovery loop.

The web UI turns that error into product copy wherever it shows a server's
state, such as the Home cards, notifications, and capability tooltips. A
request that never got through reads "Could not connect to" with the configured
address, and any other transport failure keeps its cause without the internal
type name. A Home card shows at most eight lines of the reason; the map
inspector and the server page show all of it. Source:
[gateway adapter](../../apps/web/lib/server/gateway-adapter.ts).

Configuration mutations wait at most two minutes for the shared mutation lease
and then fail with `service_unavailable`; retry once the running change
finishes.

### Servers In The Web Console

The Servers page (`/gateways/`) opens on **All**: every configured server,
disabled ones included, so a server that was just disabled stays in the list as
Disabled and can be enabled again from its row menu. Each status chip opens
exactly the servers that its number counts:

| Chip | Servers |
| --- | --- |
| All | every configured server, enabled or not |
| Connected | connected, with nothing that needs attention |
| Degraded | connected, but a warning, failed discovery or health check needs attention |
| Offline | enabled and not connected |

A server that is still discovering its catalog, is idle or is disabled is
counted under All only. The filter finds a server by its identifier, by that
identifier spelled out ("Github MCP" for `github-mcp`), by its display name, and
by its address, command, source and transport. **Reload all** restarts the
enabled servers that are on screen; a disabled server has no connection to
restart. The note that capability totals are incomplete counts enabled servers
only. `/` moves to the filter field.

A server's page turns its last error into advice: check the credentials, the
account permissions, the server's availability or, for any other failure, the
connection settings. Only the cause counts. Addresses, file paths, the name
of a missing credential and the server's own name, host, command and arguments are left
out, so a missing command named `srv-403` is not reported as denied access.
**Technical diagnostics** shows the full message.

### Stdio Gateways

Stdio upstreams run a configured command on the local host running `labby` when
they are tested or reconciled. This is an admin-gated execution path, but it is
not marked destructive unless the action risks permanent, hard-to-recreate data
loss.

#### Spawn Guard

The gateway validates that the `command` basename of any stdio upstream is in a
built-in allowlist (`npx`, `uvx`, `docker`, `node`, `bun`, `python`, `python3`,
`deno`, `pipx`, `dnx`, `ssh`, `claude`) before writing the config. Claude Code
is intentionally allowed so a local `claude mcp serve` endpoint works without
disabling the spawn guard. SSH can be used directly as a stdio transport for
MCP services that speak MCP over a remote command. `[gateway]` knobs in `config.toml` control this:

The Add Server form lists concrete `Host` aliases from the SSH config of the
account running the Labby gateway (`~/.ssh/config`). Select a device and enter
the command that starts its MCP stdio server. The form builds the SSH launch
command, while the command-line field remains available for custom stdio
setups. This list reflects the gateway host or container, not the operator
browser's filesystem. Missing SSH config yields an empty device list.

A save that has started cannot be cancelled, because the gateway finishes it
either way: Cancel, Escape and the close button wait for the result, and the
form takes no edits until then. Leaving the page during a save still reports
its result. Closing a form with unsaved changes asks before discarding them.

```toml
[[upstream]]
name = "remote-mcp"
transport = "stdio"
command = "/usr/bin/ssh"
args = [
  "-F", "/dev/null",
  "-i", "/var/lib/labby-upstreams/remote-ssh/identity",
  "-o", "UserKnownHostsFile=/var/lib/labby-upstreams/remote-ssh/known-hosts",
  "-o", "IdentitiesOnly=yes", "-o", "StrictHostKeyChecking=yes",
  "-o", "BatchMode=yes", "-o", "ConnectTimeout=10",
  "user@example.test", "exec /usr/local/bin/remote-mcp mcp",
]

[upstream.env]
UPSTREAM_READ_ONLY_PATHS = "/var/lib/labby-upstreams/remote-ssh/identity:/var/lib/labby-upstreams/remote-ssh/known-hosts"
```

```toml
[gateway]
# Allow additional binaries beyond the built-in list. An entry may be a bare
# binary name, which matches that basename at any path ("myserver" allows
# /usr/local/bin/myserver), or a full command path, which matches only that
# exact command ("/opt/tools/myserver" does not allow /tmp/myserver).
extra_stdio_commands = ["myserver", "/opt/tools/pinned-server"]

# Or disable the guard entirely (operator takes full responsibility).
disable_spawn_guard = true

# Periodically reconnect enabled upstreams whose MCP transport closes.
# Recovery is opt-in because stdio recovery can restart child processes.
auto_reconnect = true
```

The guard applies only to stdio upstreams. HTTP upstreams are never checked.
See [`docs/runtime/CONFIG.md`](../runtime/CONFIG.md) for the full `[gateway]`
config reference.

#### Claude Code MCP

Claude Code exposes its native MCP server with `claude mcp serve`. Prefer the
native, current Claude Code binary on the target machine and verify its path
before persisting the upstream. A local Claude Code MCP on the same host as
Labby needs no spawn-guard override:

```bash
claude doctor
command -v claude
labby server add claude-local \
  --command /absolute/path/to/claude \
  --arg=mcp \
  --arg=serve
labby server test claude-local
```

For a Claude Code MCP on another machine, use `ssh` as the local stdio command
and invoke the remote native Claude binary directly. Use a dedicated key,
`BatchMode=yes`, a dedicated known-hosts file, strict host-key verification,
and a bounded connect/keepalive policy. Do not rely on an interactive shell
profile to locate Claude:

```toml
[[upstream]]
name = "claude-remote"
enabled = true
command = "/usr/bin/ssh"
args = [
  "-F", "/dev/null",
  "-i", "/var/lib/labby-upstreams/claude-ssh/identity",
  "-o", "IdentitiesOnly=yes",
  "-o", "UserKnownHostsFile=/var/lib/labby-upstreams/claude-ssh/known-hosts",
  "-T", "-S", "none",
  "-o", "ControlMaster=no",
  "-o", "BatchMode=yes",
  "-o", "ConnectTimeout=10",
  "-o", "ServerAliveInterval=30",
  "-o", "ServerAliveCountMax=3",
  "-o", "StrictHostKeyChecking=yes",
  "user@remote-host",
  "exec /absolute/path/to/claude mcp serve",
]
proxy_resources = true
proxy_prompts = true
proxy_skills = false

[upstream.env]
UPSTREAM_READ_ONLY_PATHS = "/var/lib/labby-upstreams/claude-ssh/identity:/var/lib/labby-upstreams/claude-ssh/known-hosts"
```

On the Linux host service, stdio children also run in the required filesystem
sandbox. Create the selected key and known-hosts files before testing, owned by
and readable only as needed by the service account. They must be outside both
the service user's home and `LABBY_HOME`, including after resolving symlinks.
Project only these files through `UPSTREAM_READ_ONLY_PATHS`; the sandbox cannot
use credentials from `~/.ssh` or SSH aliases in that directory. `/dev/null`
disables local SSH configuration for these examples. The remote command is one
fixed shell command beginning with `exec`, so its remote absolute executable is
not interpreted as a local filesystem input. Adjust that literal only to a
trusted, shell-quoted remote executable; do not interpolate untrusted values.
See [Upstream configuration](./UPSTREAM.md#configuration) for the filesystem contract.

The same definition can be created with `labby server add --command /usr/bin/ssh`
and repeated `--arg` options. Validate the raw non-interactive SSH command as
the Labby service account first, then run `labby server test claude-remote`.
After the upstream is reachable, use one safe Claude MCP tool
to verify `hostname`, `whoami`, platform, and current working directory so a
Windows, WSL, macOS, or Linux target cannot be silently confused with a
similarly named machine.

Keep `disable_spawn_guard = false` (the default). A global bypass allows any
configured command to execute and is unnecessary for either the built-in
`claude` or `ssh` integration.

## Tool, Resource, and Prompt Exposure

Gateway config can optionally restrict which discovered upstream primitives are
republished by Labby, via `expose_tools`, `expose_resources`, and
`expose_prompts`.

- when an allowlist is unset, everything discovered for that capability remains exposed
- allowlists accept exact names and simple `*` wildcards
- an empty allowlist blocks everything for that capability. To clear a filter and
  go back to exposing everything, set it to `null` (omit the key in
  `config.toml`, or send `null` in a `gateway.update` patch) — not `[]`
- filtered items disappear from the merged MCP listing **and** cannot be reached
  directly through the proxy — `tools/call`, `resources/read`, `prompts/get`, and
  `completion/complete` all re-check the allowlist, on the shared, OAuth
  subject-scoped, and relay paths alike

`expose_resources` matches the bare upstream resource URI (not the
`lab://upstream/{name}/…` rewrite); `expose_prompts` matches either the bare
prompt name or the `{upstream}/{name}` form the admin UI displays. See
[`docs/services/UPSTREAM.md`](UPSTREAM.md#exposure-filtering) for details.

Example:

```toml
[[upstream]]
name = "github"
url = "https://github.example.com/mcp"
bearer_token_env = "GITHUB_MCP_TOKEN"
proxy_resources = false
expose_tools = ["search_repos", "github_*"]
expose_resources = ["repo://github/readme"]
expose_prompts = ["review_pr"]
```

Typical patch payloads:

```json
{ "action": "gateway.update", "params": { "name": "github", "patch": { "expose_tools": ["search_repos", "github_*"] } } }
```

```json
{ "action": "gateway.update", "params": { "name": "github", "patch": { "expose_tools": null } } }
```

## Agent Skills and Loadouts

Agent Skills over MCP and reusable protected-route Loadouts are first-class Gateway control-plane surfaces. See [Agent Skills and Loadouts](../guides/SKILLS_AND_LOADOUTS.md) for the trust model, exposure semantics, CLI/API actions, route projection rules, graceful degradation, observability, WebUI behavior, and verification commands.

Team-scoped `gateway.loadout.*` and `gateway.protected_route.*` actions act inside one explicitly selected Team: the HTTP API reads the `x-labby-team-id` header, MCP reads `params.team_id`, and the CLI sends its global `--team-id` flag as that header. See [Selecting the authority context](../access-control/MULTI_USER_AUTHORITY.md#selecting-the-authority-context) for the full per-surface list and validation rules.

## Gateway Code Mode

When enabled, Labby hides raw proxied upstream tools from MCP `list_tools()` and
exposes bounded synthetic Code Mode entry points:

| Tool | Purpose | Status |
|------|---------|------|
| `codemode` | Run one JavaScript async arrow function in the Code Mode sandbox. Use `codemode.search()` and `codemode.describe()` inside the same execution to discover upstream tools, then call them through generated helpers or `callTool(id, params)`. | Primary |
| `codemode_read` | Run the same payload with enforced read-only admission. It accepts `lab:read`, `lab`, or `lab:admin` and exposes only tools whose live descriptor is explicitly read-only and non-destructive. Disable it with `read_tool_enabled = false`. | Primary (default on) |
| `codemode_ui` | Optional MCP App twin of full-authority `codemode`, enabled by `mcp_ui_enabled`. | Optional |

This keeps the MCP catalog small while still allowing clients to reach every exposed upstream tool.
Per-upstream `expose_tools` filters still apply before tools enter the searchable catalog.

Configuration lives at root `[code_mode]` in `config.toml`:

```toml
[code_mode]
enabled = true
mcp_ui_enabled = false
read_tool_enabled = true
trace_params = true
result_shape_policy = "off"
timeout_ms = 300000
max_response_bytes = 24576
max_response_tokens = 6000
max_programmatic_response_bytes = 1048576
token_estimate_divisor = 4
max_log_entries = 1000
max_log_bytes = 65536

[code_mode.search]
sources = ["personal_labby"]
kinds = ["tool", "skill", "command", "prompt", "subagent", "snippet"]
```

`read_tool_enabled` controls only the `codemode_read` entry point. Set it to
`false` on a single-operator gateway that never issues `lab:read`-only tokens:
`codemode_read` then leaves `tools/list`, a direct call fails with
`unknown_tool`, and the server instructions point agents at `codemode`. A
`lab:read`-only caller has no Code Mode entry point while it is off. Toggling
it publishes immediately and sends `notifications/tools/list_changed` without
rebuilding upstream connections.

Both search lists default to all values shown above. An empty list disables that part
of search. `personal_labby` is the only source: the Skills and stored Artifacts
of this installation, plus Skills from its route-visible MCP upstreams. Search
still enforces the caller's project, route, and tool scope. Changes through the
actions below apply to the next search without restarting Labby.

CLI:

```bash
labby code status
labby code enable
labby code disable
labby code read disable   # hide codemode_read; codemode stays available
labby code read enable
labby code run --code 'async () => (await codemode.search("GitHub issues")).total'
labby code catalog status
labby code catalog set --source personal_labby --kind skill --kind command
```

HTTP/MCP gateway management actions:

```json
{ "action": "gateway.code_mode.get", "params": {} }
```

```json
{ "action": "gateway.code_mode.set", "params": { "enabled": true, "trace_params": true, "result_shape_policy": "truncate", "timeout_ms": 5000, "max_log_entries": 100 } }
```

To change only search participation, send `search_sources` and/or
`search_kinds` to `gateway.code_mode.set`; omitted fields keep their current
values. The same action is available through the authenticated HTTP gateway
API and the MCP `gateway` tool. The `gateway` control-plane tool remains
available on the root MCP route when Code Mode hides other raw tools.

MCP `codemode` call shape:

```json
{ "code": "async () => { const matches = await codemode.search(\"github issues\"); const docs = await codemode.describe(matches.results[0].path); return { docs, issues: await codemode.github.search_issues({ q: \"repo:dinglebear-ai/labby gateway\" }) }; }" }
```

Execution runs in a QuickJS child process. A bounded warm pool reuses
processes while constructing a fresh JavaScript runtime and working directory
for every execution; overflow and disabled-pool paths use ephemeral runners.
The child gets an empty environment, a temporary working directory, no Node/Deno
host APIs, and no direct access to the Labby runtime. Host access uses
the injected `codemode.<namespace>.<tool>()` typed helpers and the escape-hatch
`callTool(id, params)` function, which sends each requested call back to the
parent gateway for normal visibility, scope, destructive-action, and upstream
exposure checks. `params` must be JSON-serializable.

### Code Mode Call Inspector

When Code Mode UI is enabled, the synthetic MCP `codemode_ui` tool advertises a
read-only inspector UI through `_meta.ui.resourceUri`; the tool itself retains
the same execution authority as `codemode`.

- `codemode_ui` attaches `ui://lab/code-mode/codemode`
- recent in-memory history is available at `ui://lab/code-mode/history`

The inspector is passive observability only. It renders tool-result
`structuredContent` and recent server-injected history snapshots; it does not
initiate tool calls, call Labby HTTP APIs, or execute app-originated operations in
v1. The `ui://` resource body is self-contained HTML so MCP hosts do not need to
resolve exported Next.js chunk assets from the resource body. The Next route in
`apps/web/app/mcp/code-mode/` remains available for browser/static
build verification.

`codemode` emits a runtime trace (`code_mode_execute_trace`) from the broker's
actual upstream calls, including upstream, tool, status, elapsed time, error
kind, compact result shape, and optional params. In-sandbox
`codemode.search()` and `codemode.describe()` are discovery helpers, not
separate MCP tools or separate structured trace kinds.

Trace params are redacted and capped before leaving the broker boundary. Raw
params are consumed only for upstream dispatch; they must not enter public
response structs, structured content, history, resources, logs, UI state, or
tests. Set `code_mode.trace_params = false` to omit params from traces entirely.
History is process-local, memory-only, maintained under entry/byte caps on a
best-effort basis, and cleared on restart; do not treat it as a durable audit log
or a hard storage quota until the backend history-cap follow-up lands.

### Labby MCP App Manager

Root-gateway clients with `lab` or `lab:admin` also receive the always-on
`mcp_app` tool bound to `ui://lab/apps/manage`. Its UI is the recovery
switchboard for Labby's own app surfaces: Code Mode Inspector, Gateway Status,
Server Logs, and Add Server. Status reads require `lab` or `lab:admin`;
enable/disable mutations require `lab:admin`. The `mcp_app` control tool is
intentionally omitted from protected subset routes. Its own manager UI can be
disabled, but the text-only control tool remains available on the root gateway.

The Code Mode Inspector keeps its compatibility switch at
`code_mode.mcp_ui_enabled`. The other visibility switches are
`mcp_apps.manager`, `mcp_apps.skill_library`, `mcp_apps.gateway_status`,
`mcp_apps.server_logs`, `mcp_apps.add_server`, and `mcp_apps.settings`. Labby-owned MCP App UIs default
to `false` and are opt-in on a fresh install; `code_mode.enabled` remains `true`
so the text-only Code Mode execution surface stays available. Existing installs
with explicit visibility settings keep those values, while configs that omit the
UI switches inherit the off defaults. Enable only the app surfaces a client
actually needs. The `mcp_app` control tool remains available without UI metadata
so an administrator can inspect or restore any app, including its own manager UI. App-only mutations persist without
rebuilding the upstream pool and publish both tool and resource list-changed
notifications. Upstream MCP Apps are not governed by these switches. Their app
tools/callbacks pass through only when an allowed upstream exposes a real
resource-backed app owner, `proxy_resources` is enabled, and the bound `ui://`
URI passes `expose_resources`. Callback markers without such an owner and
ambiguous tool names fail closed. Destructive app tools require execute scope,
and OAuth app resources remain subject-bound on read.

The gateway lists resource templates from regular upstreams. OAuth upstreams
contribute concrete resources through the signed-in subject’s connection. Their
URI templates are omitted from `resources/templates/list`. A subject’s concrete
listing is fresh for 60 seconds. For the next 60 seconds the gateway can return
it while refreshing the same live connection in the background. A catalog
change, connection replacement, or refresh error ends this reuse. Exact
per-upstream lookups require fresh rows.

### Add Server MCP App

When `mcp_apps.add_server = true`, admin-capable MCP Apps hosts may also
receive a synthetic `add_server` tool bound to `ui://lab/gateway/add-server`.
Calling the tool with no arguments opens a responsive form for a server name and
either an HTTP endpoint or local stdio command. The app auto-detects the
transport, can probe the proposed server, and can add it to the gateway catalog
while controlling resource and prompt exposure.

The app callbacks remain thin MCP adapters: `test` delegates to
`gateway.test`, and `create` delegates to `gateway.add`. The tool and resource
require `lab:admin`; they are omitted from lower-scope catalogs.

### Gateway Status MCP App

When `mcp_apps.gateway_status = true`, admin-capable MCP Apps hosts may also
receive a synthetic `gateway_status` tool bound to `ui://lab/gateway/status`.
Calling it opens a responsive, read-only snapshot of connected upstreams, their
exposed capability counts, transport, and warnings. Its `refresh` callback
delegates to `gateway.list`, and late launch output cannot overwrite a newer
manual refresh.

### Prompt and resource discovery warnings

Prompts and resources are optional MCP capabilities, so a failure to list them
never marks an upstream disconnected — its tools keep working and the row keeps
reading **Connected**. That would otherwise make a broken capability look
identical to an absent one, so a genuine failure raises a warning instead:

| Code | Meaning |
| --- | --- |
| `prompts_unavailable` | `prompts/list` failed or timed out. The server's prompts are missing from the catalog; its tools are unaffected. |
| `resources_unavailable` | `resources/list` failed or timed out, with the same consequences. |

An upstream that simply does not implement the capability replies `-32601`, and
that is treated as success — it produces no warning and no error. So seeing one
of these codes means discovery genuinely broke, not that the server has nothing
to offer. Reconnecting an upstream clears the capability's circuit breaker and
retries discovery.

The tool and resource require `lab:admin`. They are advertised only when the
active MCP route has a gateway manager, includes the `gateway` service, and
allows `gateway.list`; a protected gateway subset that omits any of those
prerequisites will not expose the app. Labby sends tool/resource list-changed
notifications when this catalog changes. Reconnect clients that cache their
initial catalog and do not honor those notifications. If the app is still
missing, compare the running `labby --version` and binary with the build that
introduced `gateway_status`; updating a source checkout does not replace an
already-running service binary.

### Settings MCP App

When `mcp_apps.settings = true`, admin-capable MCP Apps hosts receive a synthetic `settings` tool bound to
`ui://lab/settings/editor`. The responsive app reads Labby's canonical settings
schema and presents section-scoped controls for Code Mode, proxying, surfaces,
features, and other safe scalar settings. Read-only and advanced values remain
redacted; restart requirements and effective value sources stay visible.
Every update entry carries the value it replaces as `previous`, which the server
requires, so a setting changed elsewhere is refused instead of overwritten. A
setting that the environment decides is shown but cannot be edited.

The callbacks delegate to the existing `setup` service's `settings.schema`,
`settings.state`, `settings.config.update`, and `settings.env.update` actions.
The tool and resource require `lab:admin` and are omitted when the active route
does not expose `setup`. Writes retain the setup dispatcher's backup-first,
atomic-write, validation, and MRTR elicitation behavior. `config.update` and
`env.update` inherit the destructive policy of their canonical `setup` actions;
the app does not send a payload-level confirmation flag or bypass the host's
native confirmation UI.

`code_mode.result_shape_policy` defaults to `"off"`. When set to `"truncate"`,
Labby shapes only successful completed final `result` values after the `__ui`
unwrap and before envelope truncation. Sandbox-visible `callTool()` and
`codemode.<upstream>.<tool>()` results are unchanged, `calls[]` remains
metadata-only, and MCP text JSON plus `structuredContent` are built from the
same shaped response. This does not retain the raw result for audit; use
`writeArtifact()` for large detailed payloads. The truncate policy is an output
bound, not redaction, and must not be used to sanitize secrets.

Code Mode resolves configured upstream tools and eligible in-process service
projections through its caller-filtered catalog. Discover exact IDs rather than
guessing service actions. Reserved `state`, `git`, and `openapi` providers have
separate host-enforced authority rules; see [Code Mode](../dev/CODE_MODE.md).
Upstream IDs use `<upstream-name>::<tool-name>`.

Advertised tools per active mode:

| Mode | Advertised MCP tools |
|------|---------------------|
| `[code_mode].enabled = true` | `codemode`, `codemode_read` (unless `read_tool_enabled = false`), optional `codemode_ui`; root peers also receive `mcp_app`, plus eligible enabled admin app tools |
| Neither | raw Labby service tools + healthy upstream tools; root peers also receive `mcp_app`, plus eligible enabled admin app tools |

Use `codemode` for gateway Code Mode. Discovery happens inside the sandbox with
`codemode.search()` and `codemode.describe()`.

Rules:

- `code_mode.timeout_ms` is validated in the range `1..=300000`
- `code_mode.result_shape_policy` accepts `"off"` or `"truncate"`
- `code_mode.max_response_bytes` is validated in the range `1024..=1048576`
- `code_mode.max_programmatic_response_bytes` is `0` (programmatic budget
  requests off) or in the range `1024..=4194304`; see
  [Programmatic response budgets](../dev/CODE_MODE.md#programmatic-response-budgets)
- `code_mode.max_response_tokens` is validated in the range `256..=256000`
- `code_mode.token_estimate_divisor` is validated in the range `1..=64`
- `code_mode.max_log_entries` is validated in the range `1..=100000`
- `code_mode.max_log_bytes` is validated in the range `1..=104857600`
- `codemode` requires a non-empty `code` string
- `codemode` and `codemode_ui` require `lab` or `lab:admin`; `codemode_read`
  also accepts `lab:read` and rechecks explicit live read-only annotations.
  `code_mode.read_tool_enabled = false` removes `codemode_read` from listing
  and rejects direct calls
- only catalog-admitted in-process actions are callable; caller-bound services
  do not gain a context-free execution path through Code Mode
- gateway action provenance fields (`origin` and `owner`) are reserved in Code Mode and are overwritten by the broker
- `codemode` enforces `timeout_ms` by killing the child process; tool calls are
  bounded by the run deadline, host-side policy, and a configurable per-run
  call budget (512 by default, up to 2048)
- invalid Code Mode ids return `invalid_code_mode_id`
- unavailable or overlarge upstream schemas may be omitted; generated signatures fall back to `unknown`
- old `[[upstream]].code_mode` blocks are accepted only as migration input and are dropped on the next gateway config write
- `gateway.update` rejects `patch.code_mode`; use `gateway.code_mode.set` instead

Tool-search observability:

- root MCP `list_tools` logs include `visibility_mode`, `hide_raw_tools`,
  `manager_code_mode_enabled`, `process_code_mode_enabled`,
  `suppressed_builtin_tool_count`, the returned `page_tool_count`, and
  `has_next_cursor`
- in-process Labby service peer discovery logs `in_process.list_tools.start` and
  `in_process.list_tools.finish` with `process_code_mode_enabled` and
  `tool_count`; internal peers use their own raw projection even when root
  Code Mode is enabled, with caller filtering applied by the gateway host
- process-wide enablement changes log `code_mode.process_enablement` with
  `previous_enabled` and `enabled`

## Validation

- select HTTP, WebSocket, stdio, or explicit Unix-socket transport with matching
  fields; URL/command inference remains supported for legacy entries
- HTTP uses `http://` or `https://`; WebSocket uses `ws://` or `wss://`;
  Unix sockets require `socket_path` plus an HTTP(S) URL for request authority
- the runtime configuration supports WebSocket upstreams, but gateway mutation
  validation still applies the HTTP-only `validate_gateway_url` check after
  transport validation. `gateway.add`/`update` therefore reject WebSocket URLs;
  runtime transport support does not imply those actions accept them
- bind-all addresses (`0.0.0.0`, `::`) are rejected
- RFC1918 and other private-network URLs are allowed
- stdio gateways are allowed. Proposed or persisted enabled stdio specs can
  execute local commands during `gateway.test`, `gateway.add`, and
  `gateway.update`; these paths require admin scope but are not marked
  destructive under Labby's permanent-data-loss definition.

`gateway.oauth.probe` is intentionally stricter than general gateway URL
validation: its `url` must use HTTPS and must not contain userinfo, a query, or
a fragment. Loopback HTTP remains supported by the shared OAuth client for
native development flows, but is not accepted by the remote probe action.

## Reconcile Model

Every mutating action follows the same sequence:

1. read and validate config
2. write `$LABBY_HOME/config.toml` with temp-file-in-same-dir plus rename
3. build and lazy-seed a fresh upstream pool outside the config mutation lock
4. atomically swap the runtime handle
5. leave Code Mode catalog refresh to the next `codemode` call, which
   reprobes live upstream metadata through the gateway manager
6. notify connected MCP peers when visible tool/resource/prompt catalogs changed

Reload does not live-connect every configured upstream. It records enabled
upstream names in the new shared pool and defers live discovery until a search,
exact tool execution, Code Mode call, or explicit gateway test needs one. Code
Mode search has no durable vector or lexical index to reindex; a stale search
catalog with successful direct execute is catalog freshness/session drift, not
upstream callability failure.

Observability requirements for that reconcile:

- log intent before config mutation begins
- log each phase transition (`config_write`, `pool_build`, `swap`, `notify`)
- log outcome with success/failure and elapsed time
- redact credential-bearing URLs, commands, args, and token-derived values in
  both logs and returned management views

## CLI Vs. Live Daemon

The reconcile model above describes what happens *inside one process*. The
CLI and the running `labby serve` daemon are separate processes, each with
their own in-memory `GatewayManager` -- a `labby server add` invocation
that builds its own throwaway manager would write `config.toml` correctly
but leave an already-running daemon (and the WebUI/MCP clients it serves)
unaware of the change until its config watcher picks up the save, or
until it is restarted or sent `SIGUSR1` when the watcher is off
(`LABBY_CONFIG_WATCH=0`).

To avoid that divergence, `labby gateway <subcommand>` first resolves an
explicit client target (`CLAUDE_PLUGIN_OPTION_SERVER_URL`, then
`LABBY_SERVER_URL`) or probes opportunistically (local bind address, then
`LABBY_MCP_GATEWAY_URL`/`LABBY_PUBLIC_URL`). If one responds, it dispatches
through the daemon's real HTTP API
(`POST /v1/gateway`, or the `codemode` MCP tool for `code run`) --
the same path the WebUI itself uses, since the WebUI is served *by* the live
daemon and shares its manager directly. Explicit targets remain authoritative
through dispatch, response decoding, Code Mode, and stdio MCP initialization;
failures are returned and local fallback is suppressed. Only bounded
opportunistic discovery may fall back to local `config.toml`, which keeps
bootstrap flows working standalone. Opportunistic discovery always probes the
loopback daemon first, even when the config advertises a non-loopback bind
address such as a Tailscale IP; configured and public addresses remain fallback
candidates. This keeps same-host CLI traffic on a Host header accepted by the
daemon's DNS-rebinding protections without weakening those protections.

Running the CLI from a different machine than the daemon should use
`LABBY_MCP_HTTP_TOKEN` and `LABBY_SERVER_URL`; see `docs/runtime/ENV.md` §
"Remote Gateway CLI Usage" for the exact precedence and fallback behavior.

When `code run` falls back to the local manager (and for
`snippets.exec`, which runs on the same CLI-surface catalog path), the
`codemode.*` proxy is built from the on-disk catalog cache
(`$LABBY_HOME/cache/codemode-catalog.json`, `~/.labby/cache/codemode-catalog.json`
when `LABBY_HOME` is unset; per-upstream entries fingerprinted against the
upstream config and valid for six hours). Non-OAuth upstreams are served from
the cache when their entry is fresh; only those with a missing, stale, or
mismatched entry are connected. OAuth upstreams are subject-scoped, so they are
connected on every run and never cached. Connects run concurrently (bounded by
`[gateway] upstream_discovery_concurrency`, default 3, or the
`LABBY_UPSTREAM_DISCOVERY_CONCURRENCY` override) under a wall-clock budget of
half `[code_mode] timeout_ms`, so proxy generation leaves the sandbox roughly
the other half. Upstreams that fail, are still connecting, or were never
attempted when that budget ends are omitted from the proxy for that run, named
in a warning, and not cached, so the next run retries them; every non-OAuth
upstream that did connect is cached even when the budget cut the pass short. If
nothing was served from cache and nothing connected, the run fails with
`upstream_connect_error` naming the failed and unfinished upstreams rather than
executing against an empty proxy, or with `rate_limited` when that run probed
every one of them and each answered HTTP 429. Tool calls still resolve the target upstream
live, so a stale cache can only change which `codemode.*` helpers are offered,
never what a call executes.

The long-lived MCP Code Mode catalog refresh, used while `auto_reconnect` is off
or no upstream has tools yet, has the same half-timeout wall-clock budget but
rarely waits that long. Once any real upstream has tools, a run waits only for an
upstream it is the first to contact, up to that upstream's
[discovery limit](UPSTREAM.md#discovery). Upstreams contacted before are
re-checked for at most 250 ms; a check that takes longer finishes in the
background and serves a later run. An upstream that fails is recorded with its
`last_error`, named in a warning, and omitted; after three consecutive failures
it is checked again only after 30 seconds, then at most every 60. While no real
upstream has tools, every enabled one is tried and waited for within the budget;
if none is usable at its end, proxy generation fails closed with
`upstream_connect_error` instead of spending the sandbox's entire deadline or
silently serving only builtin helpers.

The local `GatewayManager` these CLI commands fall back to is built lazily --
only if remote detection genuinely fails -- so a successful remote dispatch
never touches `~/.labby/auth.db` or any other local state at all
(`crate::cli::gateway::LazyGatewayManager`).

### The stdio MCP surface follows the same principle

`labby` is meant to have exactly one canonical, long-running gateway --
`labby serve` (HTTP transport). Every other surface, including `labby serve
--transport stdio` (a.k.a. `labby mcp`), should be a thin client to it
whenever one is reachable, not a second independent instance with its own
config view, upstream connections, and OAuth state.

Concretely: before building any local `GatewayManager` or upstream pool,
stdio startup calls `crate::live_gateway::detect()` -- the exact same
detection logic the CLI uses above, shared via `crate::live_gateway` (moved
there specifically so both surfaces could use it). If a live daemon answers,
the stdio process runs as a pure `crate::mcp::bridge::BridgeServerHandler`:
every `tools/`, `resources/`, and `prompts/` request received over stdio is
forwarded to the live daemon's own MCP endpoint via a streamable-HTTP
`Peer<RoleClient>`, and the response is piped straight back -- this process
holds no gateway state of its own. Only when bounded opportunistic discovery
returns no daemon does it fall back to a full standalone instance. Invalid or
unreachable explicit targets fail closed instead.

## Examples

### CLI

```bash
labby server list
labby server get remote-lab
labby server test remote-lab
labby server add remote-lab --url https://lab2.example.com/mcp --bearer-token-env LABBY_UPSTREAM_TOKEN
labby server add deepwiki --url https://mcp.deepwiki.com/mcp
labby server add local-tools --command local-mcp-server
labby server set remote-lab --proxy-resources true
labby server set remote-lab --command local-mcp-server --arg=--stdio
labby server set local-tools --url https://lab2.example.com/mcp
labby server set remote-lab --clear-bearer-token-env
labby server remove remote-lab --dry-run
labby server remove remote-lab --yes
labby gateway reload
```

`labby server remove` asks for confirmation on a terminal. Without one, or with
`--json` or `--no-input`, it changes nothing and fails with
`confirmation_required` unless `-y`/`--yes` is passed. `--dry-run` prints the
request without sending it. `labby route remove` and `labby loadout remove`
do not ask.

### MCP

```json
{ "tool": "gateway", "input": { "action": "gateway.list", "params": {} } }
{ "tool": "gateway", "input": { "action": "gateway.add", "params": { "spec": { "name": "remote-lab", "url": "https://lab2.example.com/mcp", "bearer_token_env": "LABBY_UPSTREAM_TOKEN" } } } }
{ "tool": "gateway", "input": { "action": "gateway.add", "params": { "spec": { "name": "deepwiki", "url": "https://mcp.deepwiki.com/mcp" } } } }
{ "tool": "gateway", "input": { "action": "gateway.add", "params": { "spec": { "name": "local-tools", "command": "local-mcp-server" } } } }
{ "tool": "gateway", "input": { "action": "gateway.reload", "params": {} } }
```

For public streamable HTTP upstreams that require no upstream auth, omit
`bearer_token_env` and `oauth`. DeepWiki's deprecated `/sse` endpoint returns
HTTP 410; use `https://mcp.deepwiki.com/mcp`.

### HTTP API

```json
POST /v1/gateway
{ "action": "gateway.list", "params": {} }
```

```json
POST /v1/gateway
{ "action": "gateway.update", "params": { "name": "remote-lab", "patch": { "proxy_resources": true } } }
```

To switch transports over HTTP/MCP, set the new transport field and explicitly
clear the old one with `null`:

```json
{ "action": "gateway.update", "params": { "name": "remote-lab", "patch": { "command": "local-mcp-server", "args": ["--stdio"], "url": null } } }
{ "action": "gateway.update", "params": { "name": "local-tools", "patch": { "url": "https://lab2.example.com/mcp", "command": null, "args": [] } } }
```

## Gateway-Managed Protected MCP Routes

Gateway-managed protected MCP routes let Labby publish an arbitrary MCP backend at
a public host/path while Labby owns the OAuth protected-resource metadata,
challenge, token validation, and public error contract. The edge proxy points
the public MCP URL at Labby; Labby then proxies accepted Streamable HTTP MCP traffic
either to a raw backend MCP endpoint URL or to an existing named Gateway
upstream.

Use this for inline MCP services that should look like their own public OAuth
protected resources instead of appearing only as tools merged into Labby's `/mcp`
catalog.

Example public route:

```text
https://mcp.example.com/syslog
```

Example backend target:

```text
http://node.internal.example:3100/mcp
```

Persisted config lives in `[[protected_mcp_routes]]` entries in
`$LABBY_HOME/config.toml` (normally `~/.labby/config.toml`):

```toml
[[protected_mcp_routes]]
name = "syslog"
enabled = true
public_host = "mcp.example.com"
public_path = "/syslog"
backend_url = "http://node.internal.example:3100/mcp"
scopes = ["mcp:read", "mcp:write"]
health_path = "/health"
```

Protected routes can also publish an existing named Gateway upstream instead of
proxying directly to a raw backend URL:

```toml
[[protected_mcp_routes]]
name = "axon"
enabled = true
public_host = "mcp.example.com"
public_path = "/axon"
upstream = "axon"
scopes = ["mcp:read", "mcp:write"]
```

When `upstream` is set, the protected route does not need `backend_url`. Labby
resolves the target URL and auth mode from the named `[[upstream]]` entry. For
OAuth upstreams, Labby uses the upstream OAuth credential stored for the shared
Gateway subject `gateway`. Requests also carry the upstream's `headers` and
`headers_env`. The upstream needs an HTTP address: Labby refuses to add or test
such a route to a stdio, WebSocket or Unix-socket upstream, which a
`gateway_subset` route can publish instead.

The Protected route field of the Add Server and Edit Server forms creates such
a route on the host of the public MCP address: `LABBY_MCP_GATEWAY_URL` or
`[public_urls].mcp_gateway`, otherwise the public app URL. It needs an HTTPS
address. Changing the path keeps the route's scopes and health path. The field
manages only the enabled route that publishes this server on that host. When
another route already has the server's name, the save is refused; edit that
route on the Protected routes page.

On the first `tools/list` for a protected route, Labby resolves the route's
finite allowlist of enabled, non-OAuth upstreams before building the raw tool
contract. This prevents a cold protected route from advertising an empty
catalog while keeping the root route cache-only. Discovery is bounded by the
configured upstream request timeout and discovery concurrency; individual
upstream failures are logged and do not discard tools from healthy peers.

Stdio upstreams normally use a dedicated connection when downstream client
capabilities must be relayed. A singleton upstream that cannot safely spawn a
second process may set `MCP_UPSTREAM_RELAY_MODE=pooled` in its `[[upstream]].env`
table. That opt-out reuses the ordinary pooled connection, so the operator is
responsible for ensuring the upstream does not require the downstream
capabilities in its initial handshake.

Fields:

| Field | Purpose |
|-------|---------|
| `name` | Stable operator-facing route id. |
| `enabled` | Whether the route participates in metadata, challenge, auth, and proxy resolution. Defaults to `true`. |
| `public_host` | Public host, with an optional port (for example `mcp.example.com` or `mac.example.ts.net:5300`). Do not include a scheme, path, or user info. `:443` is folded into the bare host. The route's OAuth `resource` is `https://<public_host><public_path>`, port included, and Labby issues tokens only for that exact URL. Request routing: a route with a port matches only requests for that port; a route without one keeps matching its host on any port. |
| `public_path` | Public MCP path prefix. Must include a service segment and cannot use Labby-reserved paths like `/.well-known/*` or `/v1/*`. |
| `upstream` | Optional named Gateway upstream to publish at this path. If the upstream uses OAuth, Labby uses the shared Gateway upstream OAuth credential when proxying. Mutually exclusive with `backend_url`; when set, `backend_url` is intentionally empty. |
| `backend_url` | Full backend Streamable HTTP MCP endpoint URL, for example `http://node.internal.example:3100/mcp`. Origin-only URLs are accepted as legacy input and default to `/mcp`. Loopback, link-local, multicast and unspecified addresses are refused, also as `localhost.`, `*.localhost` or an IPv4-mapped IPv6 address; publish a local server through `upstream`. Mutually exclusive with `upstream`. |
| `backend_mcp_path` | Deprecated compatibility field for older configs. New routes should put the path in `backend_url`. |
| `scopes` | OAuth scopes advertised and enforced for this route. Defaults to `mcp:read` and `mcp:write`. |
| `health_path` | Optional backend health path used by route test actions. |
| `target.project_id` | Optional access-control Project binding for a `gateway_subset` target. It supplies project authorization context and is not valid for raw-backend or named-upstream routes. |

Management actions:

```json
{ "action": "gateway.protected_route.list", "params": {} }
{ "action": "gateway.protected_route.get", "params": { "name": "syslog" } }
{ "action": "gateway.protected_route.test", "params": { "route": { "name": "syslog", "public_host": "mcp.example.com", "public_path": "/syslog", "backend_url": "http://node.internal.example:3100/mcp" } } }
{ "action": "gateway.protected_route.test", "params": { "route": { "name": "axon", "public_host": "mcp.example.com", "public_path": "/axon", "upstream": "axon" } } }
{ "action": "gateway.protected_route.add", "params": { "route": { "name": "axon", "public_host": "mcp.example.com", "public_path": "/axon", "upstream": "axon", "scopes": ["mcp:read", "mcp:write"] } } }
{ "action": "gateway.protected_route.add", "params": { "route": { "name": "syslog", "public_host": "mcp.example.com", "public_path": "/syslog", "backend_url": "http://node.internal.example:3100/mcp", "scopes": ["mcp:read", "mcp:write"] } } }
{ "action": "gateway.protected_route.update", "params": { "name": "syslog", "route": { "name": "syslog", "enabled": false, "public_host": "mcp.example.com", "public_path": "/syslog", "backend_url": "http://node.internal.example:3100/mcp" } } }
{ "action": "gateway.protected_route.remove", "params": { "name": "syslog" } }
```

CLI equivalents:

```bash
labby route list
labby route get syslog
labby route test syslog \
  --public-host mcp.example.com \
  --public-path /syslog \
  --backend-url http://node.internal.example:3100/mcp
labby route test axon \
  --public-host mcp.example.com \
  --public-path /axon \
  --upstream axon
labby route add syslog \
  --public-host mcp.example.com \
  --public-path /syslog \
  --backend-url http://node.internal.example:3100/mcp \
  --scope mcp:read \
  --scope mcp:write
labby route add axon \
  --public-host mcp.example.com \
  --public-path /axon \
  --upstream axon \
  --scope mcp:read \
  --scope mcp:write
labby route test project-ops \
  --public-host mcp.example.com \
  --public-path /project-ops \
  --gateway-subset \
  --project-id project-42 \
  --loadout operations
labby route add project-ops \
  --public-host mcp.example.com \
  --public-path /project-ops \
  --gateway-subset \
  --project-id project-42 \
  --loadout operations \
  --stage-for-restart
labby route replace syslog \
  --public-host mcp.example.com \
  --public-path /syslog \
  --backend-url http://node.internal.example:3100/mcp \
  --enabled false
labby route remove syslog
```

For a gateway-subset update, omitting `--project-id` preserves the existing
Project binding. Use `--project-id <id>` to replace it or
`--clear-project-id` to remove it explicitly; an ordinary update never silently
unbinds the route. Project-bound gateway subsets are staged for restart under
the same rules as other gateway-subset routes.

Route testing has two layers:

- `labby route test ...` validates the route config and
  backend health path before saving or updating the Labby config.
- `labby doctor proxy --app-url https://lab.example.com --mcp-url
  https://mcp.example.com --route /syslog` verifies the deployed public flow:
  Labby app health, route-specific protected-resource metadata, and the
  unauthenticated OAuth bearer challenge through the reverse proxy.

The Gateway UI exposes the same split: **Test** validates the Labby route config,
and **Smoke** runs the public proxy check using the current browser origin as
the Labby app URL and the route's public host/path as the MCP URL.

Operational timeout:

- `LABBY_PROTECTED_MCP_CONNECT_TIMEOUT_SECS` controls the connect timeout for
  Labby's protected MCP upstream proxy HTTP client. The default is `10` seconds.
  Set this higher only when upstream TCP/TLS connection setup is expected to be
  slow; long-lived MCP streams are not bounded by this connect timeout.

### Migration From Legacy Env Routes

Older inline MCP proxy experiments used service-specific env vars such as
`MCP_<SERVICE>_URLS` or `MCP_<SERVICE>_BACKEND`. Move those values into a
Gateway-managed route instead:

| Legacy value | New Gateway field |
|--------------|-------------------|
| Service name in `MCP_<SERVICE>_*` | `name` |
| Public host from the URL clients used | `public_host` |
| Public path from the URL clients used | `public_path` |
| Backend origin from `MCP_<SERVICE>_BACKEND` | `backend_url` |
| Backend MCP endpoint from `MCP_<SERVICE>_BACKEND` | `backend_url` |
| Required OAuth scope policy | `scopes` |

For example, replace:

```bash
MCP_SYSLOG_URLS=https://mcp.example.com/syslog
MCP_SYSLOG_BACKEND=http://node.internal.example:3100/mcp
```

with:

```bash
labby route add syslog \
  --public-host mcp.example.com \
  --public-path /syslog \
  --backend-url http://node.internal.example:3100/mcp
```

The same fields are exposed in the Labby Gateway UI. Prefer the UI/CLI fields over
ad hoc env parsing so route validation, duplicate detection, OAuth metadata,
and public error redaction all use the same source of truth.

### Edge Proxy Requirements

The edge proxy must preserve the request authority and scheme Labby uses to match
the configured public resource:

- preserve `Host`
- set `X-Forwarded-Proto` to the original client scheme
- forward `Authorization`, `Accept`, `Content-Type`, `Mcp-Protocol-Version`,
  and every SEP-2243 `Mcp-*` routing header
- disable request/response buffering for the MCP proxy path
- avoid response compression on the MCP proxy path
- use long read/write/idle timeouts suitable for Streamable HTTP and SSE
- do not rewrite the public path before Labby sees it

Public route OAuth is not the same as Labby's static bearer compatibility path.
`Authorization: Bearer $LABBY_MCP_HTTP_TOKEN` remains an operator/admin shortcut
for Labby's admin/API routes, but public Gateway-managed MCP routes validate Labby
OAuth JWTs for the route resource, for example
`https://mcp.example.com/syslog`. Do not use the static bearer token as the
public MCP client credential for these routes.

Public errors must not leak backend origins, backend paths, private IPs, token
env var names, or upstream transport errors. Unknown, disabled, unhealthy, and
auth-failed routes should return stable public errors that identify only the
public route and public error kind.

### SWAG / nginx

For SWAG or plain nginx, route the MCP host/path to Labby and keep streaming
behavior unbuffered:

```nginx
location /syslog {
    proxy_pass http://labby:8765;
    proxy_http_version 1.1;

    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header Authorization $http_authorization;
    proxy_set_header Accept $http_accept;
    proxy_set_header Content-Type $content_type;

    proxy_buffering off;
    proxy_request_buffering off;
    gzip off;
    proxy_read_timeout 1h;
    proxy_send_timeout 1h;
}

location /.well-known/oauth-protected-resource/syslog {
    proxy_pass http://labby:8765;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-Proto $scheme;
}
```

If your SWAG include stack has a shared OAuth discovery location, make sure it
does not swallow path-suffixed metadata such as
`/.well-known/oauth-protected-resource/syslog`. Those requests must reach Labby.

### Traefik

With Traefik, match both the public MCP path and the route-specific protected
resource metadata path, and forward to the Labby service:

```yaml
http:
  routers:
    syslog-mcp:
      rule: Host(`mcp.example.com`) && (PathPrefix(`/syslog`) || PathPrefix(`/.well-known/oauth-protected-resource/syslog`))
      entryPoints: [websecure]
      service: labby
      tls: {}
  services:
    labby:
      loadBalancer:
        servers:
          - url: http://labby:8765
        passHostHeader: true
```

Do not attach compression or buffering middleware to this router. Set transport
timeouts high enough for long-lived SSE reads.

### Generic Tunnels

For Cloudflare Tunnel, Tailscale Funnel, Pangolin, or another generic tunnel,
publish the public host to Labby's HTTP listener and keep the path intact. The
tunnel or local reverse proxy in front of Labby must pass the original `Host` and
scheme-equivalent `X-Forwarded-Proto` headers. Avoid tunnel features that buffer
large request bodies, compress event streams, or enforce short idle timeouts on
SSE connections.

### Verification Checklist

Set:

```bash
BASE=https://mcp.example.com
ROUTE=/syslog
TOKEN=<lab-oauth-access-token-for-this-resource>
```

Metadata is public and route-specific:

```bash
curl -i "$BASE/.well-known/oauth-protected-resource$ROUTE"
```

Expected:

- `200`
- JSON `resource` is `https://mcp.example.com/syslog`
- `authorization_servers` points at the Labby issuer/public URL
- `scopes_supported` includes the route scopes
- no backend URL appears in headers or body

Unauthenticated MCP request returns a challenge:

```bash
curl -i -X POST "$BASE$ROUTE" \
  -H 'Content-Type: application/json' \
  -H 'Mcp-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: server/discover' \
  --data '{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"curl","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}'
```

Expected:

- `401`
- `WWW-Authenticate: Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/syslog"`
- structured public auth error
- no backend URL appears in headers or body

OAuth resource flow:

```bash
curl -i "$BASE/.well-known/oauth-protected-resource$ROUTE"
```

Use the advertised authorization server to request a token for resource
`https://mcp.example.com/syslog` and the configured scopes. The resulting access
token must be presented to the public route, not to the backend.

If the protected route publishes a named upstream that also uses OAuth, Labby
performs a second, separate auth step behind the route: it uses the upstream
OAuth credential stored for the shared Gateway subject when proxying to the
private upstream MCP server. The public Labby token is never passed through to the
upstream authorization server.

A `401` on the public route is therefore always about the caller's own Labby
token. When the server behind the route answers `401`, it refused the credential
that Labby sent, and the caller gets `502` with kind `bad_gateway` and a message
that names what the operator has to repair. An upstream OAuth account that needs
to sign in again also gives `502`, with kind `oauth_needs_reauth`. When that server answers `429`, the
caller gets `429` with kind `rate_limited`, the wait, and the same `Retry-After`.

Stateless server discovery:

```bash
curl -i -X POST "$BASE$ROUTE" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'Mcp-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: server/discover' \
  --data '{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"curl","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}'
```

Expected:

- success response advertises `2026-07-28` as the primary stateless protocol
  and declares the SDK-known historical versions that the legacy
  `initialize` compatibility path genuinely adapts
- no `Mcp-Session-Id` response header
- no public response reveals `backend_url`

Stateless tools list:

```bash
curl -i -X POST "$BASE$ROUTE" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'Mcp-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: tools/list' \
  --data '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"curl","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}'
```

Expected:

- `200` with a valid `tools/list` result
- no `Mcp-Session-Id` response header
- no backend URL appears in headers or body

Notification subscription:

```bash
curl -i -N -X POST "$BASE$ROUTE" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: text/event-stream' \
  -H 'Mcp-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: subscriptions/listen' \
  --data '{"jsonrpc":"2.0","id":3,"method":"subscriptions/listen","params":{"notifications":{"toolsListChanged":true,"resourcesListChanged":true,"promptsListChanged":true},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"curl","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}'
```

Expected:

- the stream acknowledges the accepted notification filter
- later catalog changes carry the subscription request ID in notification
  metadata
- cancelling the request ends the subscription; no session-delete request is
  required

Disabled and unknown route behavior:

```bash
curl -i "$BASE/.well-known/oauth-protected-resource/disabled"
curl -i -X POST "$BASE/disabled" -H 'Content-Type: application/json' --data '{}'
curl -i "$BASE/.well-known/oauth-protected-resource/not-a-route"
curl -i -X POST "$BASE/not-a-route" -H 'Content-Type: application/json' --data '{}'
```

Expected:

- disabled routes do not advertise protected-resource metadata and do not proxy
  to the backend
- unknown routes do not advertise metadata and do not proxy to any backend
- public errors are stable and redacted; they must not reveal backend origins,
  backend paths, private IPs, or configured token env var names

## Upstream OAuth Routes

For upstreams configured with `[upstream.oauth]` (see
[CONFIG.md](../runtime/CONFIG.md#upstream-oauth-authorization_code--pkce) and
[UPSTREAM.md](./UPSTREAM.md#upstream-oauth-authorization_code--pkce)), the
hosted HTTP gateway mounts admin-gated routes under `/v1/gateway/oauth`
(`upstreams`, `probe`, `start`, `status`, `clear`, and `google/revoke`). They
use ordinary `/v1` authentication and require verified durable platform management authority plus `lab:admin`; cookie-authenticated
mutations also require CSRF. The callback and result page are public browser
routes with the state and subject checks below. There is no master-node gate.

The `labby mcp` stdio surface uses the same managers and encrypted credential
store without requiring the hosted HTTP server. It starts a loopback-only
callback listener on `127.0.0.1`, opens the browser lazily on the first
reauthorization, and retries the waiting upstream connection after the callback.
Set `LABBY_OAUTH_ENCRYPTION_KEY` and, if a provider requires a stable registered
port, `LABBY_STDIO_OAUTH_CALLBACK_PORT`; otherwise Labby asks the OS for an
ephemeral port. Stdio OAuth always uses the trusted shared subject `gateway`.

| Method | Path | Purpose |
|--------|------|---------|
| `POST` | `/v1/gateway/oauth/start` | Begin authorization for the shared gateway subject `gateway`. Body `{ "upstream": "<name>" }`. Returns `{ "authorization_url": "..." }` (JSON only — no browser-redirect mode). |
| `GET` | `/auth/upstream/sign-in/{id}` | Where a [sign-in link](UPSTREAM.md#sign-in-links) opens. Needs a browser signed in to Labby as the person the link is for, or as an administrator for the shared credential; then redirects to the server's authorization page. |
| `GET` | `/auth/upstream/callback` | Authorization-code callback. Resolves `(upstream, subject)` from the expiring `state`; shared grants need no session cookie, while personal grants require the initiating browser identity. Atomically consumes pending state, exchanges the code, persists encrypted credentials, redirects to `/gateway/oauth/result?upstream=<name>&status=<ok\|fail>`. |
| `GET` | `/v1/gateway/oauth/status?upstream=<name>` | Returns `{ "authenticated": bool, "upstream": "<name>", "expires_within_5m": bool }`. Deliberately omits subject and raw expiry timestamp to avoid enumeration and fingerprinting. |
| `POST` | `/v1/gateway/oauth/clear?upstream=<name>` | Requires `upstream` (the upstream name). Deletes persisted credentials and evicts the cached `AuthClient`. Matching cached clients and live peers are invalidated. Peer cleanup runs asynchronously; active calls may fail and callers must check side effects before retrying. |

### OAuth Operator Examples

CLI:

```bash
labby server auth login --no-browser chrome-devtools
labby server auth login chrome-devtools --wait
labby server auth status chrome-devtools
labby server auth logout chrome-devtools
```

MCP tool calls:

```json
{ "tool": "gateway", "input": { "action": "gateway.oauth.start", "params": { "upstream": "chrome-devtools" } } }
{ "tool": "gateway", "input": { "action": "gateway.oauth.status", "params": { "upstream": "chrome-devtools" } } }
{ "tool": "gateway", "input": { "action": "gateway.oauth.clear", "params": { "upstream": "chrome-devtools" } } }
```

These actions now operate on the shared gateway OAuth subject `gateway`, so the
web UI, CLI, and MCP tool surface all refer to the same stored upstream
credential row.

When an OAuth upstream is also published through a protected MCP route with
`upstream = "<name>"`, successful upstream authorization is required before the
route can proxy MCP traffic. `gateway.test` and the Gateway UI capability
checks use the same shared subject and should report discovered tools/resources
after authorization.

Callback security invariants (enforced in code, spec-required):

- The callback accepts the provider's `code` and `state`; it does not require
  an `upstream` query parameter. The expiring server-stored state identifies
  both the upstream and credential owner; caller-supplied identity cannot
  select a different owner.
- Shared `gateway` grants can complete without a browser session cookie.
  Personal grants require a browser identity matching the subject stored
  when that authorization began.
- `state` is matched via a single `DELETE ... RETURNING` to prevent replay
  across connection-pool races.
- The result page HTML-escapes the operator-controlled `upstream` name.

### Reload And Credential Lifecycle

- Bearer-token values supplied with gateway add/update are committed with the
  configuration transaction. A failed commit restores that credential key
  without replacing unrelated `.env` entries. A successful change reconnects
  upstreams referencing the key, even when their TOML configuration is unchanged.
- `gateway.reload` reconnects bearer upstreams and reads current file-managed
  credentials from the selected installation's `.env`. Values provided by the
  external process environment before startup dotenv loading remain authoritative
  for that process; replacing those requires changing the service environment
  and restarting it.
- `gateway.reload` eagerly evicts all cached `AuthClient` entries for every
  OAuth upstream in the current config, then rebuilds a fresh upstream pool.
  OAuth upstreams are rediscovered with the shared `gateway` subject when the
  upstream OAuth runtime is configured.
  It does **not** delete persisted credential rows — `AuthClient`s are rebuilt
  on the next request using whatever credentials are in the store.
- `clear_credentials` deletes the selected persisted row and evicts its cache
  entry. Shared-provider revocation and terminal refresh invalidation are other
  credential lifecycle paths. Matching peers are detached
  immediately and shut down asynchronously; in-flight calls may be interrupted.
  Check operation outcomes before retrying a mutation. Late refresh responses
  cannot restore a deleted or newly authorized credential.
- Expired access-only credential rows (no refresh token) are pruned by the
  60-second `cleanup_expired` background task, alongside expired PKCE state.

## Inbound Clients

`gateway.clients.list` reports MCP clients/agents currently connected to this
gateway's own `/mcp` endpoint — the inbound side, distinct from everything
else in this document, which covers the outbound upstream proxy.

Each entry (`GatewayClientView`) carries a redacted actor display tag (never
the raw authenticated subject — see [OBSERVABILITY.md](../dev/OBSERVABILITY.md)
for the `actor_key` redaction convention this reuses), the client's
self-declared MCP client name/version from `server/discover` request metadata,
the transport (`stdio`, `http`, `in-process`, or `test`), and a connect
timestamp. An optional `authorized_client_id` separately records the validated
OAuth access token's `azp` (authorized-party client ID); static bearer and
unauthenticated observations do not gain that field from MCP client metadata.

Each entry also carries a `network_origin` and an optional `user_agent`. The
origin is the client IP as text, or `local` for stdio, in-process, Unix-socket
and loopback peers. Over HTTP it is the TCP peer address, or the first
`X-Forwarded-For` hop when `api.trust_forwarded_headers = true`. Behind a
reverse proxy such as SWAG, leave that flag off and every remote client shows
the proxy's address; turn it on and the origin is whatever the client's
forwarding chain claims. The origin is part of the fold key, so the same actor
and client on two machines are two entries. Both fields are descriptive labels,
never authority, and are returned only by this admin-only action.

```json
{ "action": "gateway.clients.list", "params": {} }
```

Two things this is explicitly **not**:

- **Not a live liveness view.** Entries are observations appended on
  `server/discover`, not durable connections. Stateless requests carry their
  own client metadata, while live catalog notifications use explicit
  `subscriptions/listen` streams that are removed when cancelled.
- **Not authenticated identity.** `client_name`/`client_version` are
  self-declared by the peer during the MCP handshake and are not verified —
  treat them as a display label, not an identity claim. The redacted subject
  tag and optional `authorized_client_id` are backed by authentication state;
  neither makes the self-declared name/version trustworthy.

The registry is bounded (drop-oldest past a fixed entry cap) and truncates
every peer-controlled string field before storage, since a client is
untrusted input from the gateway's perspective — a reconnecting or hostile
peer must not be able to grow this list, or any one field in it, unbounded.

## Limitations

- Bearer-token changes in an externally supplied process environment require a new process. Gateway credential updates and reload refresh file-managed values; they do not replace external environment overrides.
- The HTTP API exposes `/v1/gateway` for management and `/v1/palette/execute`
  for authenticated, contract-checked upstream execution; it is not a generic
  URL-selectable upstream proxy.
- Runtime counts depend on current discovery state; an unreachable upstream can remain configured while reporting zero discovered items.
- Gateway mutations write only the values that changed, using `toml_edit`. The file header, comments, unset defaults, ignored unknown keys and foreign top-level tables stay as written; a section that cannot be edited in place is rewritten without its comments and unknown keys. Each mutation first saves a numbered `config.toml.bak.*` recovery copy. Foreign top-level scalars are rejected; see [configuration ownership](../runtime/CONFIG.md).
