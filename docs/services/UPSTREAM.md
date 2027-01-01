---
title: "Upstream MCP Proxy"
created: "2026-07-30"
updated: "2026-12-29"
---

# Upstream MCP Proxy

Labby can act as an MCP gateway, proxying tool calls and resource reads to upstream MCP servers. This lets a single Labby instance aggregate tools from multiple MCP servers behind one authenticated endpoint.

Upstream servers are first-class providers in the merged MCP tool catalog. After discovery, their tools appear in `list_tools()` beside built-in Labby tools. Callers do not need a separate tool or namespace to invoke proxied upstream tools themselves.

If gateway-wide `[code_mode].enabled = true`, raw upstream tools are hidden from
`list_tools()` and exposed through the primary synthetic `codemode` tool.
That mode is documented in [GATEWAY.md](./GATEWAY.md#gateway-code-mode).

Labby also exposes a separate `gateway` management surface for editing and reloading upstream definitions. That management surface is documented in [GATEWAY.md](./GATEWAY.md).

Gateway-managed protected MCP routes are a different mode: they publish an
inline public MCP route with Labby-owned OAuth protected-resource metadata and
proxy the whole Streamable HTTP MCP route to a backend. Use
[GATEWAY.md — Gateway-Managed Protected MCP Routes](./GATEWAY.md#gateway-managed-protected-mcp-routes)
for that setup instead of `[[upstream]]` tool merging.

The reusable upstream pool lives in `crates/labby-gateway/src/upstream/`; `crates/labby/src/dispatch/upstream.rs` is the Labby product compatibility and adaptation boundary. The runtime proxy path described in this document is wired into the MCP surface. The HTTP API exposes `/v1/gateway` for gateway management and authenticated `/v1/palette/execute` for bounded, contract-checked launcher calls.

## Palette execution receipts

The authenticated `POST /v1/palette/execute` response includes an
`executionMode` in its receipt: `exact` for a contract-checked upstream MCP tool
call, or `labby_action` for a registered Labby action. This identifies the
launcher dispatch path, not the tool's internal implementation, model usage,
retry count, or a separate durable audit record. Existing request IDs remain
correlation identifiers. Older servers may omit this additive field.

## What Operators Configure

To proxy an upstream server through Labby, prefer `labby server add` and
`labby server set`. For offline editing, first identify the selected
installation root: `LABBY_HOME` when set, otherwise `~/.labby`. Edit only its
`config.toml`, optionally provide bearer-token env vars in its `.env`, then
start `labby serve` normally. Labby does not merge a second XDG or
current-directory configuration authority.

Labby will:

1. seed enabled upstream names into the gateway catalog at startup without opening connections
2. connect to an upstream lazily on first code mode, exact tool execution, Code Mode call, or explicit gateway test path that needs live discovery
3. merge discovered tools into its own MCP catalog after that upstream is first contacted
4. serve the combined catalog through whichever MCP transport you expose from Labby

OAuth upstreams are discovered only when Labby has upstream OAuth runtime state
and an explicit subject for selecting the token set. Subject-less discovery
deliberately skips OAuth upstreams so a user-specific token view is not cached
globally.

That means the client connects only to Labby:

- `labby mcp` for stdio clients such as Claude Desktop
- `labby serve` for streamable HTTP MCP clients over TCP or a configured Unix-domain socket

The client never connects directly to the upstreams once Labby is acting as the gateway.

A catalog heartbeat timeout does not cancel an active upstream RPC. Automatic
reconnection waits until that upstream's call admission gate is idle. The
replacement holds that same gate so a new call cannot dispatch onto the peer
being replaced. The failed heartbeat remains visible; unrelated upstream calls
do not block recovery. Explicit operator lifecycle changes retain their own
contracts.

## Configuration

Upstream servers are configured in `config.toml` using `[[upstream]]` array entries.

### HTTP Upstream

```toml
[[upstream]]
name = "remote-lab"
url = "https://lab2.example.com/mcp"
bearer_token_env = "LABBY_UPSTREAM_TOKEN"
proxy_resources = true
expose_tools = ["search_repos", "github_*"]
```

### Unix-Socket Upstream

Unix-socket upstreams speak the same Streamable HTTP protocol as TCP upstreams. `socket_path` selects the local connection endpoint, while `url` supplies the request path and `Host` authority.

```toml
[[upstream]]
name = "cortex"
transport = "unix_socket"
socket_path = "/run/labby/cortex.sock"
url = "http://cortex.local/mcp"
bearer_token_env = "CORTEX_MCP_TOKEN"

[upstream.headers]
x-labby-tenant = "infrastructure"
```

Filesystem paths work on Unix targets. Linux also supports abstract `@name` notation, for example `socket_path = "@cortex-mcp"`. The gateway and upstream must share the same socket namespace, directly or through a bind mount. Unix sockets are same-host transports; cross-node and Tailscale traffic remains HTTP/TCP.

Unix-socket upstreams use the same client as HTTP/TCP ones; only its connection goes to the socket instead of the network. The socket carries plain HTTP, also when `url` says `https`. The configured `url` is split deliberately: its authority becomes the HTTP `Host` header, while only its path and query are sent as the request target (for example `http://cortex.local/mcp?tenant=infra` becomes `POST /mcp?tenant=infra`).

The same gateway policies remain in force as for HTTP/TCP: bounded ordinary response bodies, bounded SSE events, request/discovery deadlines, one bounded lifecycle fallback from `server/discover` to legacy `initialize`, bearer or OAuth credentials, custom headers, relay notifications, and explicit cancellation. The relay-cancellation side channel uses the same Unix client. A redirect is not followed over a Unix socket.

A failed Unix socket degrades only that upstream. Startup/refresh discovery records an unhealthy catalog entry and sanitized `last_error`, while healthy upstreams remain connected and routable. With `[gateway].auto_reconnect = true`, the standard reprobe loop retries the failed socket with the same jitter/backoff and circuit-breaker rules as other non-OAuth upstreams. Structured logs use `transport = "unix_socket"`, redacted targets, classified failure `kind`, and connect/reprobe timing; filesystem socket paths are not emitted as log targets.

### Stdio Upstream

```toml
[[upstream]]
name = "local-server"
command = "my-mcp-server"
args = ["--port", "5000"]
proxy_resources = false
```

Stdio upstreams execute a local child process on the host running `labby`.
Testing or reconciling a stdio definition requires admin authority and passes
the spawn guard. Those actions are not destructive solely because they mutate
restartable configuration or spawn a restartable child; permanent or
hard-to-recover loss is the separate destructive criterion. Clients must use
the flags in the generated action catalog as the policy authority. See
[GATEWAY.md](./GATEWAY.md#stdio-gateways).

The Linux host service requires filesystem isolation for every stdio child.
Each child receives a private temporary directory and read-only access to the
system runtime plus its resolved executable and safe absolute arguments. It
cannot read Labby's home, user credential/configuration trees, `/proc`, or
another upstream's temporary directory; only `/dev/null` is exposed from
`/dev`. Other platforms fail closed when this required host-service sandbox is
requested.

Only the host service requires it. Started any other way, on Linux or elsewhere,
Labby runs a stdio child without file isolation: the child can read what the
account that runs Labby can, `LABBY_HOME` and its secrets file included. Run only
servers you trust there. [Doctor](./DOCTOR.md) reports this as
`stdio:file-isolation`.

The default Linux backend is Landlock. A host without Landlock can explicitly
set `LABBY_STDIO_SANDBOX_BACKEND=bubblewrap` in its service environment. This
requires `/usr/bin/bwrap` and unprivileged user namespaces. Bubblewrap mounts
only the same explicit filesystem grants, isolates process and mount namespaces,
and retains network access for upstream connections. It starts in a granted
working directory or `/`. An unavailable or failed backend stops the connection;
Labby never switches backends after a sandbox failure.

Persistent or additional input paths are explicit, audited opt-ins in the
upstream's `env` table:

```toml
[[upstream]]
name = "filesystem"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/srv/data"]

[upstream.env]
UPSTREAM_STATE_DIR = "/var/lib/labby-upstreams/filesystem"
UPSTREAM_READ_ONLY_PATHS = "/srv/data"
```

`UPSTREAM_STATE_DIR` grants that one existing absolute directory read/write
access; it must not be inside `LABBY_HOME` or the service user's home. Point a
package runner's cache variable (for example `npm_config_cache`) at the same
directory when it needs a writable cache. `UPSTREAM_READ_ONLY_PATHS` is a
platform path-list of existing absolute inputs. It rejects the user/Labby home
and overlapping credential trees such as `.ssh`, `.aws`, `.gnupg`, `.config`,
and `.labby`. Absolute command arguments are subject to the same rejection.
For SSH, use dedicated service-owned input files outside these protected homes,
project the key and known-hosts file explicitly, and disable dependence on
home-directory SSH configuration. Pass the remote executable as part of one
fixed remote shell command rather than as a separate absolute local argument.
See the [SSH examples](./GATEWAY.md#stdio-gateways).

Grant only the narrow directory needed by that upstream; these values expand
the child filesystem trust boundary and should be reviewed like executable or
command changes.

Labby stops the stdio upstreams it started when it stops itself, whether it runs
as `labby serve` or as a standalone `labby mcp`. Each one first sees its input
close; its process group then receives `SIGTERM` and `SIGKILL`, so a server that
ignores both does not outlive Labby. This last step takes at most about eleven
seconds, also when a tool call is still running. A Labby that is itself killed
with `SIGKILL` cannot do this.

### Config Fields

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | string | yes | Stable identifier, used as the Code Mode tool namespace, skill origin label, OAuth state key, and route reference. Must be non-empty, unique, and URI-safe (ASCII letters, digits, `-`, `_`, `.`). With `proxy_skills` enabled it must also be lowercase letters, digits, and interior hyphens. |
| `display_name` | string | no | Operator-facing label shown in the web UI instead of `name`. Presentation only: it never affects routing, tool names, auth, or exposure. 1-80 characters, single line. |
| `lifecycle` | string | no | Handshake override. `auto` (default) tries `server/discover` and falls back to `initialize` when the peer proves it is legacy, for example by answering with the JSON-RPC code `-32601` (method not found), whatever its message says. A peer that answers `initialize` with that code too is reported as knowing neither handshake method. `initialize` always opens with `initialize`, for legacy servers that exit on an unknown first request and so leave nothing to classify. |
| `transport` | string | Unix socket only | Explicit `http`, `websocket`, `stdio`, or `unix_socket`. Legacy URL/command inference remains supported when omitted. |
| `url` | string | HTTP/WebSocket/Unix | Network URL, or for `unix_socket`, the HTTP(S) request URI and `Host` authority. |
| `agent_host_url` | string | no | HTTP only. Agent host address of a linked Labby whose `url` path neither ends in `/mcp` nor is under `/mcp/`. See [Linked Labbys](./AGENT_HOST.md#linked-labbys). |
| `socket_path` | string | Unix socket | Filesystem socket path, or Linux abstract `@name` notation. |
| `headers_env` | table | no | HTTP/Unix-socket header names mapped to environment variable names. Missing, empty, non-Unicode, or invalid values fail connection setup. Authorization is forbidden. |
| `headers` | table | no | Custom headers for HTTP and Unix-socket requests. Inline `Authorization` is forbidden; use `bearer_token_env` or OAuth. |
| `command` | string | stdio | Command to run for stdio transport. |
| `args` | string[] | no | Arguments to pass to a stdio command. |
| `env` | table | no | Environment variables injected into a stdio child process. |
| `secret_env` | table | no | Stdio only. Child environment variable names mapped to the credential-file variable that holds each value. Values are write-only; see [secret stdio environment values](#secret-stdio-environment-values). |
| `bearer_token_env` | string | no | Required credential reference when configured: bearer auth for HTTP/WebSocket/Unix socket, or injection into a stdio child. Not the token itself. |
| `proxy_resources` | bool | no | Whether to proxy resources from this upstream. Default: `true`. Also gates direct `lab://upstream/<name>/...` reads; a tools-only upstream's resources read as unknown. |
| `proxy_prompts` | bool | no | Whether to proxy prompts from this upstream. Default: `true`. When `false`, its prompts are neither listed nor readable, on the root endpoint and on protected routes. |
| `proxy_skills` | bool | no | Whether to aggregate this upstream's Agent Skills (SEP-2640). Default: **`false`**, unlike the other `proxy_*` flags — see below. |
| `proxy_apps` | bool | no | Whether to pass this upstream's MCP App widgets (`ui://` resources) and A2UI surfaces (`a2ui://` layouts) through to hosts. Newly added upstreams default to **`false`**; an entry saved before this flag existed (key absent) keeps its widgets (`true`). Labby always writes the key. Requires `proxy_resources`. See [MCP App trust](../surfaces/MCP.md#upstream-mcp-app-trust). |
| `share_with_members` | bool | no | Whether people who are not administrators may use an upstream that runs with the installation's own access. Default: `false`. Refused on an upstream where each person signs in on their own. See [Who may use an upstream](#who-may-use-an-upstream). |
| `expose_tools` | string[] | no | Optional allowlist of tool names/patterns to expose from this upstream. Supports exact names and `*` wildcards. An empty list exposes nothing; omit the key to expose all. |
| `expose_resources` | string[] | no | Optional allowlist of bare upstream resource URIs/patterns to expose. Same matching rules as `expose_tools`. An empty list exposes nothing; omit the key to expose all. |
| `expose_prompts` | string[] | no | Optional allowlist of prompt names/patterns to expose. Accepts the bare or `{upstream}/{name}` spelling. An empty list exposes nothing; omit the key to expose all. |
| `expose_skills` | string[] | no | Optional allowlist of skill names/patterns to expose. An empty list exposes nothing; omit the key to expose all. |

### Who may use an upstream

Some upstreams act as the person who set Labby up, whoever makes the call:

- a local command (stdio) or a Unix socket;
- an HTTP or WebSocket upstream with `bearer_token_env`, `headers`,
  `headers_env`, or a `url` that carries user info or a query;
- an upstream with an unattended OAuth grant, or one that uses the central Google
  sign-in (`oauth.credential.source = "google_provider"`), which is one account
  for everybody.

Only administrators (`lab:admin`) use these, until `share_with_members = true`
shares one with everyone who may sign in to Labby:

```toml
[[upstream]]
name = "house-notes"
command = "house-notes-mcp"
share_with_members = true
```

`labby server add` and `labby server set` take the same option as
`--share-with-members true|false`, `gateway.add` and `gateway.update` as the
`share_with_members` field, and the web console as **Share with everyone** in the
server's settings. Gateway listings show it
with `admin_only`, which is true for an upstream kept for administrators.

The rule holds on the main MCP address for listing and for direct use: tools,
resources, prompts, completions, tasks, subscriptions, and extension methods. It
also holds for everything a Code Mode run or a snippet does, over MCP and HTTP.
To anyone else such an upstream reads as unknown. A change counts from the next
request.

These need no sharing:

- An upstream where each person signs in on their own
  (`authorization_code_pkce` with its own credential), and a plain URL without a credential.
- An upstream that a [protected route](./GATEWAY.md) or a Loadout names. Naming
  it there shares it with the people that route admits. A Team administrator who
  is not an administrator of the installation cannot newly name one that is not
  shared; what a route or Loadout already names stays.
- A palette token whose `gateway:<name>` scope names the upstream.
- Local use without sign-in: the CLI, stdio, and an open loopback listener. The
  operator's own token carries `lab:admin`, so a single-user installation sees no
  difference.

An agent that an administrator starts on the [agent host](./AGENT_HOST.md) uses
what the administrator does. An MCP client keeps the scopes it was granted: an
administrator's client that holds `lab` without `lab:admin` has to sign in again
and ask for `lab:admin` to use upstreams that are not shared.

When `transport` is omitted, an HTTP/WebSocket `url` or stdio `command` preserves legacy inference. `unix_socket` must be explicit and requires both `socket_path` and an HTTP(S) `url`; it cannot also configure `command`.

### Config File Locations

Labby loads process environment over the selected installation root's `.env`,
then its `config.toml`, then built-in defaults. `LABBY_HOME` selects that root;
otherwise it is `~/.labby`.

For upstream bearer credentials, keys present in the external process
environment before dotenv loading remain authoritative for the process lifetime.
File-managed keys are read from the selected `.env` when connecting; a gateway
token-value mutation reconnects upstreams referencing that key, and
`gateway.reload` reconnects bearer upstreams to observe external file edits.
Neither operation replaces a true external environment override. Failed gateway
credential/configuration commits compensate only the affected `.env` key.

So a typical gateway setup looks like:

`$LABBY_HOME/config.toml` (normally `~/.labby/config.toml`)

```toml
[mcp]
transport = "http"
host = "127.0.0.1"
port = 8765

[[upstream]]
name = "remote-lab"
url = "https://lab2.example.com/mcp"
bearer_token_env = "LABBY_UPSTREAM_TOKEN"
proxy_resources = true
expose_tools = ["gateway", "search_*"]

[[upstream]]
name = "filesystem"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/srv/data"]
proxy_resources = false
```

`$LABBY_HOME/.env` (normally `~/.labby/.env`)

```bash
LABBY_UPSTREAM_TOKEN=replace-me
LABBY_MCP_HTTP_TOKEN=replace-this-too
```

### Config Validation

Validation runs before discovery. Invalid entries are skipped with a warning during startup discovery. The runtime `gateway` management surface rejects invalid mutations before writing them to disk.

| Condition | Result |
|-----------|--------|
| Empty name | Skipped |
| Duplicate name | Startup keeps the first and warns; runtime gateway mutations reject the write |
| Name contains `/`, `?`, or `#` | Skipped |
| URL scheme does not match the selected transport | Skipped |
| URL uses bind-all address (`0.0.0.0`, `::`) | Skipped |
| `socket_path` without `transport = "unix_socket"` | Skipped |
| Unix socket missing `socket_path` or HTTP(S) `url` | Skipped |
| Abstract `@name` socket on a non-Linux target | Skipped |
| Custom header name/value is invalid, or attempts to set `Authorization` | Skipped |
| Transport configures conflicting fields such as both `url` and `command` | Skipped |
| `share_with_members` on an upstream where each person signs in on their own | Skipped |
| No transport can be inferred | Skipped |

### Bearer Token

The `bearer_token_env` field names an environment variable; it does not contain the token directly. At connection time, the pool reads the env var and sends the token as a bearer header for HTTP and Unix-socket upstreams. For stdio upstreams, the same named variable is injected into the child process after Labby clears the ambient environment and applies its allowlist.

An explicitly configured `bearer_token_env` is required. A missing or empty
credential returns `upstream_credential_missing` before HTTP, WebSocket, or
Unix-socket connection I/O, and before a stdio child is spawned. The same rule
applies to protected-route forwarding and the HTTP/Unix cancellation side
channel. Labby never retries these paths anonymously. Omitting the reference
continues to select anonymous access; OAuth-configured upstreams retain their
separate OAuth credential flow. Stdio still rejects OAuth and custom HTTP headers.

Credential lookup keeps process-environment precedence over the selected
installation's `.env`. An explicitly empty or non-Unicode environment value
does not fall back to an older file value. Errors contain the reference name,
not credential bytes or file paths. Restore the credential and reload the
upstream rather than removing the reference to bypass the failure.

A token saved through the gateway (`bearer_token_value`) goes into a variable
that no other upstream uses. When the requested or generated name is taken, the
upstream gets a numbered one, such as `ACME_TOKEN_2`, and `bearer_token_env`
shows it. An upstream that already has a variable keeps it,
unless an older Labby generated the same one for another upstream too.

Saving a changed bearer token in `.env` reconnects the upstreams that reference it, through the config watcher. This includes the host service: a key that systemd's `EnvironmentFile=` pre-loaded with the same value as the file counts as file-managed. A token set to a different value in the external process environment does not hot-apply; restart Labby. `gateway.reload` still re-reads every `bearer_token_env` on demand.

### Lifecycle and transport failures

In `auto` lifecycle mode, compatibility fallback is bounded to one legacy
`initialize` attempt. Discovery HTTP 401, 403, 429, and 5xx responses do not
trigger a downgrade. Network HTTP 400 with an explicit unsupported
`MCP-Protocol-Version` marker can retry legacy initialization. Generic legacy
JSON-RPC codes `-32600` and `-32000` can also retry when the error rejects
`2026-07-28` and advertises `2025-11-25` among its supported versions. An
uncorrelated error or ambiguous unsupported-protocol text is not sufficient
legacy evidence. Network discovery can still fall back on
plain 400, 404, 405, 415, or 422 responses and recognized lifecycle errors;
modern protocol-contract errors retain their failure classification. Stdio
classification uses the transport's protocol error, not arbitrary child stderr.

A live stdio server that answers `server/discover` with `-32601` triggers an
informational `upstream.lifecycle.fallback`. A following
`upstream.protocol.discovered` confirms negotiation. If the server only supports
`initialize`, setting `lifecycle = "initialize"` on that upstream skips the probe
at startup. Leave `auto` in place to discover future protocol upgrades.

Malformed JSON returned for an HTTP request expecting a response is a terminal,
sanitized transport error rather than an accepted response that waits for a
timeout. Notification responses keep their no-result semantics. See the
[HTTP transport](../../crates/labby-gateway/src/upstream/http_client.rs) and
[lifecycle classifier](../../crates/labby-gateway/src/upstream/pool/lifecycle_compat.rs).

### Rate limits (HTTP 429)

An HTTP 429 from an HTTP or Unix-socket upstream means "slow down", not a
broken peer. Labby keeps a live connection and its catalog, and holds new
connects for that `(upstream, subject)`: while the hold lasts, a caller that
needs a new connection fails at once with `<upstream> is rate limiting this
gateway (HTTP 429 Too Many Requests); retry after N s`, which Code Mode reports
as kind `rate_limited`. A relayed tool, prompt, resource or extension request
and an Events call report the same kind and message to the MCP client, and a
task request that has to reconnect the message; a held request was never sent.
That includes a pooled request whose connection had already closed; one that may
have reached the upstream keeps its transport failure.
`gateway.mcp.restart` fails with kind `rate_limited` while the connection it
would replace (the caller's own on an OAuth upstream) is held, and leaves a live
connection in place.
The wait is the upstream's `Retry-After` delay-seconds (at most 15 minutes),
otherwise 15 seconds doubling to 5 minutes. A 429 that arrives during a hold (a
burst of parallel calls, or calls on the kept connection) is the same rate limit
and does not double the wait again: a wait it names replaces the current one,
and without one the hold can only move later. The `N` a caller is told is rounded
up, so a retry after it is not refused by the same hold. A successful connect or
a changed upstream definition clears the hold. The values are not configurable
([`pool/rate_limit.rs`](../../crates/labby-gateway/src/upstream/pool/rate_limit.rs)).

A 429 on a pooled call, on a relayed tool, prompt, resource or extension
request, on a published prompt or resource, on a catalog listing, on lazy
connect, on a relay connect, on a heartbeat, on a restart, on an Events call or
on a pooled extension request records the hold and does not count toward the
[circuit breaker](#circuit-breaker). A 429 counts whatever its body: one that
carries a JSON-RPC error is still a rate limit.

Legacy `resources/subscribe` stops at the first 429. The heartbeat still sends its
`tools/list` during a hold, and a relayed extension request records no breaker
result and no hold.

## Upstream OAuth (authorization_code + PKCE)

OAuth upstream credentials are selected by explicit subject. Trusted-local and
`lab:admin` callers use the shared `gateway` subject; authenticated non-admin
callers use their verified request subject and never fall back to that shared
credential. Missing, empty, or whitespace-only subjects fail closed for
non-admin callers, including Code Mode callers wrapped in host authority.
Configuration shape and examples live in
[CONFIG.md — Upstream OAuth](../runtime/CONFIG.md#upstream-oauth-authorization_code--pkce).
Operator browser flow lives in [GATEWAY.md](./GATEWAY.md).

### Workload identity federation

Unattended upstreams can use an externally issued workload JWT with
`oauth.mode = { workload_identity_federation = { assertion_env = "WORKLOAD_JWT" } }`.
Use a preregistered public client ID without `client_secret_env`. The provider's
discovered metadata must explicitly advertise the JWT-bearer grant and `none`
client authentication; absent or incompatible metadata rejects the exchange.

The operator supplies a fresh, audience-bound assertion through the named
environment variable. Labby sends it once to the approved token endpoint using
the SDK's RFC 7523 grant, with the configured resource and scopes. It never
falls back to another grant or a browser flow after rejection. Token requests
reject redirects. Labby stores only the resulting access token, encrypted and
bound to the upstream, caller and grant configuration; it does not retain the
workload assertion. Access tokens require a positive lifetime and renew through
the same configured assertion source when they expire. The external identity
provider or operator owns assertion renewal.

### Scope

- HTTP upstream transport only at the wire level. `labby mcp` stdio mode now
  supports native upstream OAuth with the shared trusted subject `gateway`.
  It binds a callback listener to `127.0.0.1`, opens the authorization URL in
  the default browser on first use, and waits for the loopback callback. The
  hosted HTTP mode continues to use the public callback route.
- Subject-less discovery skips OAuth upstreams. Hosted gateway startup and
  `gateway.reload` only seed configured upstream names; live discovery happens
  later from a lazy path with an explicit subject. Shared background refresh and
  `gateway.test` use the explicit shared subject `gateway` so configured OAuth
  upstreams can be discovered after an operator completes the upstream OAuth
  flow. If no credential exists yet, they remain configured but report no
  discovered capabilities until authorization succeeds.
  The authorization initiation flow (`POST /v1/gateway/oauth/start`) requires
  an authenticated HTTP session.
- `/mcp` over HTTP, the hosted web UI, and `labby mcp` stdio are supported call
  surfaces. Stdio native OAuth requires `LABBY_OAUTH_ENCRYPTION_KEY` and uses
  `LABBY_STDIO_OAUTH_CALLBACK_PORT` when a fixed loopback port is required by
  an authorization-server registration; the default `0` selects an ephemeral
  port.

### Stdio Flow

1. Configure the upstream with an HTTP `url` and `[upstream.oauth]`; do not
   wrap it in `mcp-remote`.
2. Start `labby mcp`. The first connection that needs the upstream opens the
   provider authorization URL in the default browser.
3. The provider redirects to the process-local loopback listener. Labby
   validates the state against the encrypted SQLite store, exchanges the code,
   and retries the waiting MCP connection.
4. Later calls reuse the encrypted per-upstream credential and refresh it under
   the existing manager locks. Concurrent first calls share one browser flow.

The loopback listener is not exposed on the LAN, accepts callbacks only for a
pending state created by the current process, and never prints the callback
query or authorization code.

### Flow

1. Operator runs `POST /v1/gateway/oauth/start { "upstream": "<name>" }`; the
   server returns a JSON `{ "authorization_url": "..." }` body.
2. Browser navigates to that URL; the upstream AS authenticates the user.
3. AS redirects to `/auth/upstream/callback?code=...&state=...`
   on the same origin as `LABBY_PUBLIC_URL`.
4. Labby resolves the upstream and credential owner from the expiring pending
   state. A shared grant does not require a session cookie; a personal grant
   requires the initiating browser identity. It atomically consumes the state
   (`DELETE ... RETURNING`), exchanges the code for tokens, encrypts the token
   response with chacha20poly1305, and persists it keyed by upstream and subject
   (`gateway` for this operator flow).
5. Subsequent `/mcp` and UI requests find the persisted credential and proxy
   through a per-`(upstream, subject)` `AuthClient` cached in the gateway. The
   default shared subject is `gateway`.

CLI examples:

```bash
labby server auth login --no-browser chrome-devtools
labby server auth login chrome-devtools --wait
labby server auth status chrome-devtools
labby server auth logout chrome-devtools
```

### Spec-Aligned Invariants

- **PKCE S256-only.** The AS metadata must advertise `S256` in
  `code_challenge_methods_supported`. Missing or `plain`-only metadata is
  refused with `oauth_unsupported_method`; Labby never falls back to `plain`.
- **RFC 8707 `resource`.** The canonical upstream MCP URL (RFC 3986 §6.2.2
  normalized: lowercase scheme + host, normalized percent-encoding, default
  port elided, trailing slash preserved as configured) is sent on **both** the
  authorization request and the token request, byte-identical between the
  two. Canonicalization runs at config-validation time so the stored URL and
  the `resource` wire value are the same string. Mismatched `aud` claims on
  the returned token surface as `oauth_resource_mismatch`. Labby's pinned,
  provenance-checked rmcp patch also re-emits the same `resource` parameter on
  `refresh_token` grants; the conformance suite asserts authorization, code
  exchange, and refresh all retain the discovered audience.
- **Issuer binding.** After AS metadata discovery, `metadata.issuer` is
  required — missing `issuer` surfaces as `oauth_issuer_mismatch`. The
  `authorization_endpoint`, `token_endpoint`, `revocation_endpoint`, and
  (when present) `registration_endpoint` and `userinfo_endpoint` origins
  (scheme + host + port) must match the issuer origin; any drift surfaces as
  `oauth_issuer_mismatch` (RFC 8414 §3.3). A provider's documented split
  endpoint origins must be declared per upstream with
  `oauth.additional_endpoint_origins`; Labby does not hardcode provider
  exceptions.
- **Provider credential broker.** Generic upstream OAuth clients remain
  per-upstream and per-subject. Google-backed upstreams may instead use the
  authenticated subject's centralized, encrypted Google provider credential.
  The broker shares only that subject-bound credential and lifecycle; it does
  not expose provider tokens to callers.

### Tokens tied to Labby (DPoP)

Experimental, and off by default. With `[mcp.extensions.dpop] enabled = true`, a
new sign-in to a connected server asks for a token tied to a key that only this
Labby has, if the server and its authorization server both take `ES256` proofs.
The authorization server says so in `dpop_signing_alg_values_supported`; the
server says so in the same field of its protected-resource metadata or with a
`DPoP` challenge.
Anywhere else, and if the authorization server answers with a bearer token after
all, the sign-in is a bearer one as before. An existing sign-in keeps its kind
until the next sign-in; with `client_credentials`, which Labby renews by signing
in again, until the next renewal. If Labby cannot find out whether the server takes DPoP,
it logs a warning and the new sign-in keeps the kind of the last one.

- Each upstream and subject has its own key, derived from
  `LABBY_OAUTH_ENCRYPTION_KEY`. Nothing more is stored. Changing that
  variable loses the stored tokens and their keys together.
- Labby signs each request that carries such a token: MCP calls, Code Mode
  calls, file transfers, OpenAPI operations with `oauth_upstream`, protected
  routes, linked Labbys and the signed-in CLI. It remembers the 16,384 such
  tokens used last. One it forgot goes out without a proof, which the server
  refuses, until Labby reads the stored sign-in again.
- A server may ask for its nonce; Labby then sends the refused request once
  more. A streamed upload cannot be sent again, so it fails once if the server
  wants a newer nonce. A WebSocket handshake uses the last nonce that MCP calls
  to that server got. With `private_key_jwt`, the repeated token request carries
  the same assertion, which a strict server may refuse; the next try works. The
  CLI's MCP connection and the sign-in identity lookup do not answer nonce
  requests.
- It works with interactive sign-in and with `client_credentials`. Central
  Google credentials, `enterprise_managed` and `workload_identity_federation`
  stay bearer.
- An OpenAPI operation that uses such a token needs an API that takes DPoP too.
- Turning the setting off affects new sign-ins only. A bound credential keeps
  its key. To get a bearer token again, turn it off and sign in again.

### Per-`(upstream, subject)` Client Cache

The gateway maintains a `DashMap<(upstream_name, subject), AuthClient>`
built atomically per key. Two subjects calling the same OAuth upstream get
two isolated `AuthClient` instances; one subject's tokens are never visible
to another.

Current operator surfaces default to the shared subject `gateway`, so the
common path is one cached `AuthClient` per upstream for the whole gateway.

The cache stores the `client_id` each entry was built with. A `gateway.reload`
that changes an upstream's `client_id` evicts cached entries with a stale
`client_id`; subsequent calls rebuild them. This closes a silent re-bind gap
where a config edit would otherwise keep old credentials attached to a new
upstream definition.

OAuth-tagged upstreams are never discovered by the subject-less
`discover_all` path. Gateway-owned startup/reload/test discovery uses an
explicit subject-scoped path with the shared `gateway` subject; MCP request
paths that need a real user subject use the per-request subject-scoped helpers.
The circuit breaker and catalog merging infrastructure applies to
static-bearer upstreams; OAuth upstreams are connected through the
subject-scoped auth client cache.

### Refresh Semantics

Refresh is single-flight per `(upstream_name, subject)` using a `tokio::sync::Mutex`
keyed on the pair. Lock entries are retained for the lifetime of the process.

The client refreshes expiring tokens and reacts to upstream authorization challenges:

- **Proactive:** rmcp refreshes an access token inside its 30-second expiry
  buffer. Operator status refresh starts inside the five-minute window. Neither
  closes a connection: running calls finish and later requests carry the new token.
- **Reactive (401):** the pinned rmcp HTTP auth client attempts one silent
  refresh after an authenticated request receives an authorization challenge.
  It retries the request only if a different access token was returned; a
  repeated challenge remains an authentication failure. This behavior also
  applies to MCP POST requests. An authentication rejection is expected to
  precede dispatch, but a transport error or uncertain completed response is
  not proof that a tool did not run. Do not add another automatic tool replay
  at the gateway surface; inspect side effects before manual retry. The one
  exception is a call that was refused for want of a sign-in, which Labby
  repeats once after the person [signed in again](#sign-in-links).
- Successful ordinary credential refreshes are persisted only if the encrypted
  credential loaded for that exchange is still current. Clear or reauthorization
  prevents an older response from overwriting the new authority.
- Google status refresh keeps one account transaction lock through persistence;
  cancelling the status request does not cancel the admitted refresh task.

On `invalid_grant` (refresh token revoked or rotated twice), Labby returns
`oauth_needs_reauth` to the caller. The user re-initiates authorization, most
easily with a [sign-in link](#sign-in-links).

### Sign-in Links

When a tool call needs its person to sign in again, Labby gives them a link and
then carries on with the same call. This works for direct tool calls and in Code
Mode.

- **Apps that can show links** (`elicitation.url`) get the link as a question. On
  MCP 2026-07-28 that is an `input_required` result, on an older session with a
  channel back to the app (such as stdio) an `elicitation/create` request. The
  retry waits up to 25 seconds per request and a little over 3 minutes in all, then
  the call goes upstream with the question state it had before. A sign-in that ends
  late in a request leaves the call to the next one, with that one's whole time.
  One state lets one request go on; a copy of it is refused. A state that Labby no
  longer knows never restarts a call the server had already answered once. In Code Mode the run asks once per
  server, its budget rests meanwhile for up to 4 minutes after the person accepts,
  and a refusal, or a sign-in that did not help, holds for the whole run. A client
  that leaves during such a wait ends its run after 5 minutes. A client without tasks gets such a wait
  in rounds of 25 seconds too, for a little over 3 minutes per run. Code Mode can ask only clients on MCP 2026-07-28.
- **Other apps** get an `oauth_needs_reauth` error. Its message has the link and
  says what to do, `sign_in_url` and `expires_in_seconds` hold the same as data,
  and `side_effects` is `none_expected`. The agent passes the link on and makes
  the same call again. If the sign-in lapsed after the server had already answered
  the call once, for example with a question, `side_effects` is `possible` and
  Code Mode does not repeat the call by itself.

The link opens `/auth/upstream/sign-in/<id>` on this Labby and lasts 15 minutes.
Its id signs in nobody by itself. The browser must be signed in to Labby as the
person whose credential it renews, or as an administrator for the shared one. Only
then does the server's own authorization start. Links live in memory: after a
restart the next call makes a new one.

Where there is no link, the message names the other way:

| Situation | What the message says |
| --- | --- |
| This process serves no pages (a stdio server), or has no login or `LABBY_PUBLIC_URL` | Call `gateway.oauth.authorize`, or `gateway.oauth.start` for the shared credential, and open its `authorization_url` |
| The same, for a connection that may only read | Sign in on the Gateway page, or from a connection with the `lab` scope |
| The shared credential, for a caller who is no administrator, without a page | Ask an administrator |
| A Google credential of the installation, for anyone but an administrator | Ask an administrator |
| A Team's credential | A Team administrator binds a new one with `access.gateway_credential.bind` |
| A configured bearer token or client credential | The operator repairs it |

Limits: while a sign-in is gone, a listing leaves that server's tools out. An app
that still knows a tool's name can call it and gets the link, as does a widget's
callback, until Labby restarts. In Code Mode a repeated call starts from the
beginning, so a server that had asked its own question asks it again. Resources, prompts
and extension methods answer with `oauth_needs_reauth` but give no link
themselves. A call that needs a sign-in again right after one is not asked about
twice. A server behind another Labby is signed in to on that Labby, whose question
or error passes through; its `requestState` travels with `signin.up.` in front.

### `oauth_needs_reauth` Triggers

A caller sees `oauth_needs_reauth` in any of these situations:

- no credential exists yet for `(upstream, subject)`
- the refresh token was rejected with `invalid_grant`
- decryption of the stored `token_blob` failed (operator rotated
  `LABBY_OAUTH_ENCRYPTION_KEY`)
- an interactive credential records no issuer, or a different one; rows saved
  before the rmcp 3.16 upgrade record none, so each interactive sign-in must
  be repeated once after upgrading (unattended grants re-exchange by
  themselves, see [RMCP.md](../surfaces/RMCP.md#fork-compatibility))

Recovery is identical in all cases: start a new authorization via
`POST /v1/gateway/oauth/start`.

### Token-At-Rest Encryption

Persisted token responses are sealed with chacha20poly1305 AEAD. A fresh 12-byte
nonce is generated on every `seal()` call; the refresh upsert stores the new
nonce and must never preserve the previous one. The key is loaded once at
startup from `LABBY_OAUTH_ENCRYPTION_KEY`; see the
[Upstream OAuth configuration](../runtime/CONFIG.md#upstream-oauth-authorization_code--pkce)
for the current key and callback settings.

### Prior Art

The cache implementation still supports per-`(upstream, subject)` isolation
internally, but the current operator-facing flow defaults to the shared subject
`gateway` for all three surfaces.

## Discovery

At startup, lab seeds enabled upstream names into the shared gateway catalog
without opening upstream connections. Live tool discovery is lazy: the first
code mode, exact tool execution, or Code Mode upstream call connects only the
needed upstream. Background search-index refreshes use the same bounded
discovery concurrency as bulk discovery paths.

With Code Mode off (`[code_mode] enabled = false`) upstream tools are listed by
name, so `labby serve` starts to connect every enabled non-OAuth upstream in the
background as soon as it is up. A call to a tool of an upstream that is still
loading waits for it as long as a listing would, then fails with the retryable
`upstream_connect_error`, not `unknown_tool`. Each `tools/list` also asks the
connected upstreams for their current tools: it uses an answer that comes within
250 ms, and a later change is announced with `tools/list_changed`.

Live discovery uses the larger of the configured request timeout and the transport floor (15 seconds for network upstreams, 60 seconds for stdio). With the default 30-second request timeout, the effective limits are 30 and 60 seconds respectively. They bound every pooled
connect, including heartbeat recovery, `gateway.mcp.restart`, and OAuth subject
connections. A connect still in progress when a configuration change replaces,
disables, or removes its upstream is given up at once, so the change never waits
for a server that does not answer. Failed upstreams are marked unhealthy. Healthy
upstreams continue operating. A single failed upstream does not prevent others
from connecting later.

After startup, proxied RMCP operations continue to use explicit per-RPC
timeouts. Tool calls, prompt reads, resource reads, and discovery/listing
operations must fail closed with logged timeout/error events rather than
blocking indefinitely behind one hung upstream.

```text
gateway lazy upstream catalog seeded  upstream_count=3
lazy upstream tools connected         upstream=remote-lab tool_count=12
gateway tool index reprobe failed     upstream=broken-server kind=upstream_reprobe_failed
```

## How Routing Works

The combined catalog is exposed as one MCP server, but ownership is still resolved internally.

For each incoming MCP tool call:

1. Labby checks whether the tool name belongs to a built-in local service
2. if not, it checks the discovered upstream tool map
3. if an upstream owns that tool name, the request is proxied there using the original MCP arguments
4. successful MCP result content and structured content are preserved; completed
   tool failures gain bounded Labby diagnostic/recovery metadata while retaining
   the original content and structured evidence

This internal precedence rule does not make upstream tools second-class. It is just how collisions are resolved.

### Confirmation is the upstream's job

Labby does not add its own confirmation step to proxied upstream tools, on any
path (raw proxy, relay, pooled, OAuth subject-scoped, MCP App widget callbacks,
or Code Mode). An upstream tool with `destructiveHint: true`, or with no
annotations at all, is dispatched as soon as authorization passes. Only the
[label extension](../surfaces/MCP.md#tool-and-data-labels-experimental), off by
default, makes Code Mode ask, and only before a call marked as impossible to undo. An upstream
that wants a human to confirm asks for it itself through MRTR `input_required`
(form elicitation): the relay passes the `input_required` result to the client
unchanged, and the client's retry, carrying the upstream's own `requestState`
and `inputResponses`, is forwarded to the upstream verbatim. Labby neither
injects nor consumes those fields.

### Legacy upstreams that ask the client

A legacy upstream (one that negotiated with `initialize`, 2025-11-25 or
earlier) has no `input_required`. It asks with a server-to-client request
(`elicitation/create` in form or URL mode, `sampling/createMessage`,
`roots/list`) while its `tools/call`, `prompts/get` or `resources/read` is
still running. On the relay path Labby answers that request for the
downstream session that made the call:

- **2026-07-28 client.** Labby parks the running upstream call and returns
  `input_required` for the client's request. `inputRequests` carry the
  upstream's own requests under Labby keys (`labby-<round>-<n>`);
  `requestState` is an opaque Labby token (`labby.relay-input.v1.` plus 256
  random bits) naming an in-memory pending entry. The client's retry with
  that `requestState` and `inputResponses` answers the upstream and waits for
  its next event: the final result, or another question, which is another
  round, up to 10 rounds. The token is single use and bound to the request
  kind, upstream, OAuth subject, caller subject, target (tool, prompt or
  resource) and, for tools, the route's task authorization. A pending entry
  lives for `upstream_relay_timeout_ms` (default 5 minutes) and then cancels
  the upstream call; cancelling the client's retry cancels the upstream call
  and drops the entry. While parked, the relay connection moves to a private
  cache key, so the end of a stateless HTTP request does not close it, while
  upstream reconcile, OAuth invalidation and gateway drain still do.
  Pending entries live in one Labby process: the retry must reach the same
  instance, so a multi-instance deployment needs sticky routing for it.
- **Legacy client with a live session** (stdio, and the stdio bridge's own
  client): the request is forwarded to that session as the same legacy
  request, and its answer goes back to the upstream.
- **Client that cannot answer** (it did not declare the capability, or a
  legacy stateless HTTP session, which has no channel back to the client):
  the upstream is never told the capability exists. Labby advertises to a
  legacy upstream only the elicitation, sampling and roots capabilities the
  downstream session can serve, and answers an undeclared request with
  `method_not_found` (sampling with tools with `-32602`, see
  [RMCP.md](../surfaces/RMCP.md#fork-compatibility)). `roots/list` is never answered with a made-up empty
  list.

Labby keeps one relayed request per relay connection able to receive these
questions; when an upstream asks while two relayed requests share the
connection, the question is refused rather than guessed.

The pooled path's shared connection belongs to no session, so it refuses
these requests with `method_not_found` and does not advertise them at
`initialize`.

Authorization is unchanged: route scopes, `expose_tools`, the read/execute
ceiling (a caller without `lab` or `lab:admin` may only call tools whose own
annotations declare `readOnlyHint: true` without `destructiveHint: true`), and
Code Mode's `destructive_permitted` check still treat a tool without
annotations as destructive.

### Servers that keep state

With Code Mode off, Labby gives a client's calls a relay connection of their own,
so that progress, cancellation, and the questions a server asks reach that
client. Over HTTP, and over stdio when a `labby serve` already runs, that
connection lasts for one request: each call starts a new process of a stdio
upstream, or a new session of an HTTP one. A server that keeps state between
calls, such as an open browser or a selected project, starts empty every time.

Set `MCP_UPSTREAM_RELAY_MODE` to `pooled` in the upstream's `env` to keep one
connection for all calls:

```toml
[[upstream]]
name = "browser"
command = "browser-mcp"
env = { MCP_UPSTREAM_RELAY_MODE = "pooled" }
```

All callers then share that connection and its state, and the server cannot use
elicitation, sampling, or roots.

## Tool Collision Handling

When upstream tools are merged into the lab tool catalog:

1. Built-in and reserved tool names take precedence. An upstream tool with a conflicting name is skipped.
2. Upstream MCP tools keep their bare names. When several eligible upstreams advertise the same name, the first upstream in alphabetical order wins, and a call by that name runs on the same upstream. Call `<upstream>::<tool>` to choose another one. Code Mode uses qualified IDs.

Upstream tools appear alongside built-in tools in `list_tools()`. Callers do not need to know whether a tool is built-in or proxied.

## Linked Labbys

An upstream can be another Labby. With Code Mode on, Code Mode here also finds
and calls the tools behind it by their own names: `tracker::find`, not only
`main::codemode`. Saved snippets are found and run the same way, and so are the
prompts and resources that the link passes on. Nothing has to be configured, but both Labbys need a version that
supports it.

```toml
[[upstream]]
name = "main"
url = "https://labby.example.com/mcp"
```

- **Names:** a name that is already used here keeps its meaning here. The one
  behind the link is then `main.tracker`, which always works. A link keeps its
  names while it is down.
- **Permissions:** the linked Labby shows and runs only what it would for the
  same caller in its own Code Mode. In a read-only run here it runs only tools
  that are read-only there.
- **Exposure:** `expose_tools` on the link matches these tools as
  `tracker::find`. `["codemode*", "tracker::*"]` passes on one server, and
  `["codemode*"]` none.
- **When it is down:** its tools leave the search results, and a call to one says
  that the link could not be reached.
- **Size:** a link that lists more than 5,000 entries, or more bytes than one
  response may have, is left out. Narrow what it exposes.

MCP `tools/list` does not change. See the
[contract](../contracts/linked-labby.md) for loops, chains and the wire format.

## Exposure Filtering

Each upstream may optionally restrict which discovered primitives become visible
downstream: `expose_tools`, `expose_resources`, and `expose_prompts`. All three
compile through the same allowlist matcher and behave identically.

- an unset allowlist means "expose everything discovered for that capability"
- exact entries match one name/URI
- entries containing `*` use simple wildcard matching
- malformed allowlists fail closed: the upstream stays connected, but nothing
  from that capability is exposed until the config is fixed

What each allowlist matches:

| Field | Matched against |
|-------|-----------------|
| `expose_tools` | the tool name the upstream advertises; `<namespace>::<tool>` for what is behind a [linked Labby](#linked-labbys) |
| `expose_resources` | the bare, upstream-native resource URI — the form reported by `gateway.discovered_resources`, **not** the `lab://upstream/{name}/…` rewrite |
| `expose_prompts` | the bare prompt name the upstream advertises, or the `{upstream}/{name}` namespaced form reported by `gateway.discovered_prompts` — either spelling works |

Every allowlist applies to both discovery and direct access, on the shared
catalog path, the OAuth subject-scoped path, and the MRTR relay path:

1. listing (`list_tools`, `resources/list`, `prompts/list`), so filtered items
   are never advertised
2. direct access (`tools/call`, `resources/read`, `prompts/get`) and
   `completion/complete`, so a filtered item cannot be reached by name or URI
   even by a caller that already knows it

With an `expose_resources` allowlist set, a resource URI that has a `.` or `..`
path segment, plain or percent-encoded, matches no entry: it is neither listed
nor read.

Filtering only the listing would be a bypass rather than a restriction, so the
direct-access gate is the load-bearing half.

The cached inspection snapshots (`gateway.discovered_resources` /
`gateway.discovered_prompts`) deliberately stay **unfiltered** — they are what
the admin UI shows while an operator edits the allowlist, and hiding excluded
entries there would make the allowlist un-editable.

Resource *templates* (`resources/templates/list`) are not filtered by
`expose_resources`, and neither is `completion/complete` for a
`Reference::Resource`: a template is a URI pattern, not a concrete URI, so there
is nothing well-defined to match. Reads of any URI a template expands to are
still gated by `expose_resources`. `completion/complete` for a
`Reference::Prompt` *is* gated, because a prompt reference is an exact name.

## Circuit Breaker

Each upstream has independent health tracking.

| Constant | Value |
|----------|-------|
| `CIRCUIT_BREAKER_THRESHOLD` | 3 consecutive failures |
| `REPROBE_INTERVAL` | 30 seconds |

### State Transitions

- **Healthy** — upstream is routable. 0 consecutive failures.
- **Unhealthy (below threshold)** — upstream has 1-2 consecutive failures. Still routable and included in tool listings.
- **Unhealthy (at/above threshold)** — upstream has 3+ consecutive failures. Excluded from tool listings.

### What Counts as a Failure

- Connection errors
- Transport-class prompt, resource, and tool RPC failures
- Dropped connections
- Timeouts
- Response size cap exceeded

An HTTP 429 is not a failure: see [Rate limits](#rate-limits-http-429).

### Recovery

A completed `isError: true` tool result or typed MCP application error proves
the peer responded and does not increment the transport breaker. Caller
cancellation likewise does not count as an upstream failure. Health is tracked
per capability, so failed prompt/resource discovery need not hide working tools.

- A successful proxied call resets the upstream to healthy (0 failures).
- Set `[gateway].auto_reconnect = true` to arm a long-lived recovery task for
  each enabled non-OAuth upstream. The task probes every 30 seconds with
  bounded exponential backoff after failures.
- A failed heartbeat removes the stale connection and starts a fresh MCP
  transport. This covers stdio child-process restarts and HTTP reconnects.
- A heartbeat is skipped while all of the upstream's call slots are in use: the
  calls themselves show whether it answers.
- The heartbeat itself never holds the upstream's connect gate; only the
  reconnect does, and the prompt/resource cache refresh after a reconnect or a
  `gateway.mcp.restart` runs once the gate is released, so callers waiting to
  connect are not parked behind a slow listing.
- Recovery tasks are disabled by default. Ephemeral `gateway.test` probes never
  create background tasks.

## Cancellation and trace context

Caller-attributed RPCs retain the pool's admission, deadline, and cancellation
rules. An already-cancelled caller must not dispatch; cancellation is not a
circuit-breaker failure. HTTP/Unix cancellation forwarding requires the same
configured credential as the call and never falls back to anonymous delivery.
Cancellation delivery is bounded and cooperative, not proof that a remote
side effect was undone. An abandoned Code Mode Core-provider call also schedules
a cancellation request when its guard drops; unavailable runtime or delivery
failures are logged rather than reported as confirmed remote cancellation.

Direct MCP tool proxying and Code Mode use the shared gateway trace injector.
It derives a child `traceparent`, preserves valid optional `tracestate` and
`baggage`, and preserves unrelated request metadata. Host-owned Code Mode
execution/call correlation replaces caller-supplied correlation. Trace context
is observability data, never authorization; see
[MCP trace metadata](../surfaces/MCP.md#trace-metadata) and
[Observability](../dev/OBSERVABILITY.md).

## Response Size Cap

Upstream responses are subject to a size cap to prevent oversized payloads from consuming memory or being forwarded to callers.

| Setting | Default |
|---------|---------|
| `LABBY_UPSTREAM_MAX_RESPONSE_BYTES` | 10 MiB (10,485,760 bytes); manifest-bound Skills resource responses receive a 24 MiB wire allowance when neither environment nor configuration overrides the cap |

HTTP bodies, WebSocket messages, and stdio JSON lines are capped before MCP
deserialization. The capability-specific semantic check still runs after parsing;
in-process transports rely on that semantic guard.
A stdio answer above the cap is dropped and only its own caller gets an error;
the server and its other requests go on.
Because one transport connection multiplexes ordinary and Skills calls,
its transport ceiling uses the larger 24 MiB default allowance, even without
Skills support compiled; ordinary capabilities are still rejected at 10 MiB after parsing.
Isolating the pre-parse ceilings would require a dedicated Skills connection or
request-aware transport framing.

The upstream HTTP transport also applies process-wide admission budgets to the
bytes of responses being read. A response reserves what it has delivered so far,
not its maximum: a JSON or error body until it is parsed, an SSE stream its
largest buffered event until the stream closes.

| Budget | Total | Share of one upstream | Headroom in each |
|--------|-------|-----------------------|------------------|
| Calls, reads, and streams | 80 MiB | 56 MiB | 16 MiB |
| Connection upkeep: `initialize`, `server/discover`, `ping`, notifications, relayed cancellations, and the `tools`, `resources`, `resources/templates`, `prompts`, and `skills` listings | 48 MiB | 24 MiB | 8 MiB |

All connections of one upstream use its share together, so one upstream's large
or slow answers cannot take the whole total, and call traffic cannot take what
connects and heartbeats need. A share is raised to the configured
response cap when that is larger, up to the total. The headroom is the part of a
total or share that only one response at a time may use once the rest is taken,
so large answers that arrive together finish one after another; endless streams
(a GET stream, `subscriptions/listen`, `events/stream`) never use it. A response
that still needs more than is free waits up to one second for it and then fails
with `response_budget_exhausted`, even when long-lived SSE streams hold the
reservations.

The ordinary cap applies to `call_tool` and ordinary `read_resource`; the Skills
cap applies to manifest-bound resource reads. `skills/list` and `skills/get`
also have their own validation and discovery budgets. An explicit environment
or configuration cap overrides both response ceilings.

## Resource Proxying

Resource and prompt proxying default to enabled. Set `proxy_resources = false`
and `proxy_prompts = false` explicitly for a tools-only upstream. Agent Skills
remain opt-in via `proxy_skills = true`.

### URI Namespacing

Upstream resources are prefixed to avoid URI collisions with lab's own resources:

```text
lab://upstream/{name}/{original_uri}
```

For example, if upstream `remote-lab` exposes a resource `lab://gateway/actions`, it appears as:

```text
lab://upstream/remote-lab/lab://gateway/actions
```

An upstream also names resources in its answers: in `resource_link` and embedded
`resource` blocks of tool results, prompt messages and completed tasks. Labby
gives those URIs the same prefix, so `resources/read` and
`codemode.readResource` accept them as received. A URI stays as the upstream
sent it when:

- No caller could read it back, because `proxy_resources` is off,
  `expose_resources` hides the URI, or the upstream declares no resources.
- It is a UI address, which Labby serves as it is: `ui://` and `a2ui://`.
- The client opens it without Labby: `https://`, `http://` and `data:`.

The prefix grants nothing: each read still checks the caller's route, loadout
and grants, so a route without resources refuses these URIs too.

Labby never looks for URIs in text, `structuredContent` or `_meta`.

A link from one of an upstream's tools also works as input for another. When a
tool or prompt argument, at any depth, is exactly a URI that Labby gave one of
that upstream's resources, the upstream receives its own URI. Labby leaves
another upstream's URI, and one inside a longer text, as they are. Code Mode
checks arguments against the tool's schema before this, so a schema that accepts
only the upstream's own form (a `pattern` such as `^demo://`) refuses the link.

### Operations

- `resources/list` serves the cached per-upstream snapshot for regular upstreams and returns namespaced URIs. Labby refreshes that snapshot with a live `resources/list` on connect, reconnect, gateway reload, an upstream `resources/list_changed`, and when discovery finds a connected upstream with no snapshot yet. A snapshot older than 60 seconds on an upstream without a live `subscriptions/listen` stream is re-listed in the background while its current rows are served. OAuth subject-scoped upstreams are listed over the per-subject connection and cached with it under the same 60-second bound; an upstream `resources/list_changed` clears every subject's cached catalog for it.
- A legacy upstream that declares `resources.subscribe` gets a legacy `resources/subscribe` for every URI in its cached resource listing over its shared pooled connection, at most 4 at a time within the discovery deadline. Each `resources/subscribe` takes the upstream's call permit; a 429 records a [hold](#rate-limits-http-429) and stops the remaining subscribes, and nothing is sent while the upstream is held. The URIs it accepts become subscribable downstream exactly as an acknowledged `subscriptions/listen` filter would make them. Subscriptions belong to the connection: a new generation (reconnect, reload, re-list) subscribes only URIs that no live generation on that connection already holds, and a URI is unsubscribed only when no live generation lists it any more.
- Upstream `tools/list_changed` and `resources/list_changed` refreshes run on a worker per upstream, off the notification consumer, with a 250 ms coalescing window so a burst from one upstream collapses into one re-list. The downstream `list_changed` for that upstream is forwarded only after its refresh completes, and one upstream's slow re-list never delays another upstream's notifications. `prompts/list_changed` travels through the same worker and re-lists that upstream's cached prompt source (which Code Mode reads) before it is forwarded, so one upstream's notifications stay ordered with each other. Events for the *same* upstream are serialized: one arriving while that upstream's re-list is in flight waits for that refresh plus the coalescing window, bounded by `catalog_listing_timeout`.
- `read_resource()` strips the prefix, identifies the upstream by name, and forwards the read only when the caller's route allows that upstream, any route Team credential validates, and the upstream is enabled with `proxy_resources = true`. The relay and pooled paths share this check. A read outside the route or from a tools-only upstream is reported as an unknown resource; an unvalidated Team credential is reported as `forbidden`.
- Code Mode prompt metadata comes from each upstream's cached prompt listing, not a live `prompts/list` per run. A connected upstream with no listing yet gets a single-flight warm-up that the run waits on for at most 250 ms; a failed warm-up is retried after one minute. Unlike the published prompt catalog, this projection degrades per upstream.

Failed resource listings from individual upstreams are logged as warnings. Other upstreams continue to serve. A listing whose rows Labby rejects when it admits them (a duplicate or malformed URI, a row over 1 MiB, or a breach of the 8 MiB fleet retention budget) is handled the same way: that upstream is omitted from the cached listing and from the published `lab://upstream/...` route catalog until it is re-listed, the rejection is logged once and shown as that server's resources warning in `gateway.status`, and every other upstream stays published. Two limits are still fleet-wide rather than per-upstream, and a breach of either makes the whole published resource catalog unavailable: the 1000-route cap across all upstreams, and the byte ceiling applied when the catalog is published. Prompt publication is likewise all-or-nothing today; Code Mode's prompt metadata instead omits only the offending upstream.

The same graceful-degradation rule applies to prompt/resource discovery and
reads: one upstream failure must not prevent healthy upstreams from serving
partial results.

## Extension Passthrough

Every MCP extension (SEP-2133) and `experimental` key an upstream declares,
other than the ones Labby implements (Tasks, MCP Apps, Skills, Events), is
passed through generically; see
[MCP.md](../surfaces/MCP.md#upstream-extensions) for the client-facing
contract. Pool side (`upstream/pool/extensions.rs`):

- `upstream_extension_declarations()` reads the recorded handshake of shared
  connections. In-process services and OAuth subject-scoped upstreams are left
  out, so one caller's identity never shapes another caller's advertisement or
  routing. Lazy upstreams appear once connected.
- `extension_subjects.rs` keeps what each person's own connection to an OAuth
  upstream declared, per `(upstream, subject)`. It outlives an idle connection
  and goes with the sign-in or a configuration change.
  `declared_extensions_of(config, subject)` connects if needed and returns one
  upstream's declaration, including extensions that Labby implements.
  `learn_subject_extensions` does the same for a connect that nobody asked for:
  only with a stored sign-in, never through a browser, and with a backoff after a
  failure.
  `relay_extension_notices` holds the stream behind a listening client's
  extension fields.
- The relay keeps the caller's extension and `experimental` keys in its
  capability projection. Relay connections are keyed by a SHA-256 fingerprint
  of the canonical (sorted) projection, so the key is bounded and independent
  of key order.
- `custom_request_pooled` forwards an extension request through the same
  capability-call path as other proxied requests: one deadline for the permit
  wait and the call, cancellation, the response-size cap, breaker and usage
  records, the [429 hold](#rate-limits-http-429) and error passthrough.
  `subject_scoped_custom_request` is the same on one person's own connection.
  `custom_request_relayed` has the timeout, cancellation, response-size cap and
  error passthrough, but records no breaker result and no hold.
- A relay connection forwards an upstream's extension notification only when
  the request's client declared the extension, adds
  `_meta["ai.dinglebear.labby/upstream"]` and keeps the upstream's own `_meta`.
  An extension notification on a shared `subscriptions/listen` stream is
  published on the notification bus as `UpstreamNotificationEvent::Extension`.

A legacy upstream sends its notifications on the shared pooled connection
itself rather than on `subscriptions/listen`. Once that connection is
installed, its `tools/list_changed`, `prompts/list_changed` and
`resources/list_changed` go through the same refresh-then-forward workers,
`resources/updated` reaches resource subscribers, and extension notifications
are published as `UpstreamNotificationEvent::Extension`, except ones that name
a request (a `progressToken`, `relatedRequestId` or `requestId` in `_meta` or
`params`): those belong to one caller's request and are dropped. A `list_changed`
that arrives between the first listing and installation is replayed on
install. Progress and log messages on that connection have no owning request
and are dropped. A legacy upstream on the pooled path still sees only its
connection's own `initialize` capabilities.

## Skills Aggregation

Skills aggregation implements the accepted
[SEP-2640](../contracts/skills-extension.md) extension. The contract doc pins
the exact canonical revision this code was written against; read it before
changing anything here.

It is opt-in per upstream via `proxy_skills = true`, and unlike every other
`proxy_*` flag it defaults to **`false`**. That asymmetry is deliberate: a
skill is a set of instructions an agent will act on, so aggregating one is a
trust decision about the upstream, not a convenience toggle.

```toml
[[upstream]]
name = "acme"
command = "acme-mcp-server"
proxy_skills = true
expose_skills = ["refunds"]   # omit to expose all
```

Enable it from the CLI with:

```bash
labby server add acme --command acme-mcp-server --proxy-skills true
```

### Per-origin namespacing

Every aggregated skill is relabelled under the upstream's host-assigned origin,
so two upstreams may each publish a skill named `refunds` without collision:

```text
skill://{gateway-origin}/skill/{upstream-origin}/{upstream-path...}
skill://acme/skill/native/refunds/SKILL.md
```

The host-assigned gateway origin is the configured upstream name. The original
upstream skill URI is preserved after the literal `/skill/` marker so routing can
recover the exact upstream identity without guessing or colliding with another source.

`labby` is **reserved** for Labby's own first-party skills and can never be
claimed by an upstream. Nothing is ever deduplicated by skill name — two
origins publishing the same name are two distinct skills.

Provenance travels in the entry's `_meta` under
`ai.dinglebear.labby/skillOrigin`, never in `frontmatter`. Frontmatter is
content the upstream authored; putting provenance there would let an upstream
forge its own origin.

### Verified reads

A skill entry publishes a per-file sha256 digest. When a client reads one of
those files, the bytes are hashed and compared against the digest the entry
published **before any byte reaches the client**:

- content that does not match its digest → `skill_digest_mismatch`, zero bytes
  served
- a file the manifest does not list → `skill_manifest_stale`; an unlisted file
  is a *changed skill*, not a fetchable one, so it is refused rather than
  fetched

Both classify as `validation` / `rediscover` / `same_arguments: never` — an
agent must refresh the entry rather than replay the identical read, because a
changed resource set revokes any approval bound to the previous content.

Digests are an integrity check against drift and corruption, **not a security
boundary**: an upstream that serves malicious content can publish a matching
digest for it. The trust decision is `proxy_skills`.

### Caching

Upstream `skills/list` TTL hints are bounded by Labby: 5 seconds minimum, 1 hour
maximum, and 5 minutes when the upstream omits a TTL. Cache entries idle for 30
minutes are eligible for eviction. The process retains at most 512 `(upstream, subject)`
entries, so subject-bound upstream load scales with active subjects and can churn beyond
that cap. Failed stale refreshes are negatively cached with bounded exponential backoff,
and operator views expose refresh age and retry delay.

### Degradation

One unreachable upstream is skipped rather than emptying the listing, and
per-upstream errors surface in `gateway.skills.list` rather than being folded
into a silent empty result. Per the SEP, an empty or partial listing is never
proof that a server has no skills — an unlisted skill may still be loadable by
URI.

### Labby's own skills

Labby serves first-party skills under the reserved `labby` origin: those
embedded in the binary, plus any operator-provided skill directories under
`$LABBY_HOME/skills`. Operator skills are read and digested in a single pass
into an immutable snapshot — re-reading per request would let a file change
between publishing a digest and serving the file it describes, which is exactly
the mismatch a conforming client must refuse. The daemon watches the directory
and publishes a fresh snapshot when a skill is added, edited, or removed, so no
restart is needed; see [Skills](SKILLS.md#storage-and-recovery). A skill is
skipped, with a logged reason, if it contains a symlink at any depth, omits
`SKILL.md`, exceeds the size or file-count caps, or its directory name
disagrees with its frontmatter `name`.

## What Is Exposed Where

### MCP

The upstream gateway is active on both MCP transports exposed by Labby:

- stdio
- streamable HTTP at `/mcp`

If an upstream tool is discovered successfully, MCP clients connected to Labby can call it as a normal tool.

### HTTP API

The product HTTP API serves built-in routes, `/v1/gateway` for management, and
`/v1/palette/execute` for bounded upstream calls against a caller-visible exact
descriptor and expected contract hash. It does not accept arbitrary proxy URLs.

Keep this distinction explicit in operator docs:

- use MCP when you want the upstream gateway behavior
- use `/v1/gateway` when you want to manage `[[upstream]]` entries over HTTP
- use the authenticated Palette descriptor/execute pair for contract-checked HTTP calls
- use the rest of `/v1/*` for Labby's built-in HTTP API surface

## End-to-End Setup

### 1. Configure upstreams

Prefer `labby server add`/`set`. For offline editing, add `[[upstream]]`
entries to the selected `$LABBY_HOME/config.toml` (normally
`~/.labby/config.toml`).

### 2. Provide any required secrets

Set bearer-token env vars named by `bearer_token_env` in the selected
`$LABBY_HOME/.env` or the process environment.

### 3. Start `labby`

For local stdio clients:

```bash
labby mcp
```

For network MCP clients:

```bash
labby serve
```

### 4. Point the client at `labby`, not the upstreams

Example `.mcp.json` for stdio:

```json
{
  "mcpServers": {
    "labby": {
      "command": "labby",
      "args": ["mcp"]
    }
  }
}
```

This is the local stdio bridge: the client does not need an HTTP URL. If a
`labby serve` daemon is already running, `labby mcp` forwards the session to
that daemon; otherwise it starts a standalone local gateway. See the
[transport guide](../surfaces/TRANSPORT.md#local-bridge-to-the-running-daemon)
for explicit-target and fallback behavior.

Example HTTP MCP endpoint:

```text
https://lab.example.com/mcp
```

### 5. Verify discovery

Startup logs should show lazy seeding rather than live upstream discovery:

```text
phase="discovery.lazy" upstream_count=3
```

Then trigger a first search or invoke and verify live discovery for only the
requested upstream, for example `lazy upstream tools connected upstream=remote-lab`.

Then an MCP client connected to Labby should see the upstream tools in `list_tools()`.

## Operational Notes

- Upstream tool schemas are cached from discovery and reused for MCP tool metadata.
- Upstream calls preserve the original MCP argument payload rather than forcing it through Labby's `action` + `params` wrapper.
- Transport failures and completed tool failures remain distinct. Completed
  errors retain upstream evidence and receive the shared agent-error contract;
  Code Mode converts them into structured JavaScript rejections.
- HTTP body, WebSocket message, and stdio line limits apply before MCP deserialization; a
  second capability-specific semantic limit applies after parsing.

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `LABBY_UPSTREAM_MAX_RESPONSE_BYTES` | 10485760 | Maximum ordinary response size from upstream servers. Without an environment or configuration override, manifest-bound Skills resources use a separate 24 MiB wire allowance for a 16 MiB SEP-2640 binary resource after base64 expansion; an explicit cap overrides both limits. |
| (per `bearer_token_env`) | — | Bearer token for each upstream, named in config. |

## Observability

Discovery events are logged at `INFO` (success) and `WARN` (failure/timeout).

Circuit breaker state changes are logged:

- `WARN` when the breaker opens (3+ failures).
- `INFO` when the breaker resets (successful call after failure).

The gateway logs skipped duplicate upstream tools at `DEBUG`.

## Related Docs

- [CONFIG.md](../runtime/CONFIG.md) — `[[upstream]]` config section
- [MCP.md](../surfaces/MCP.md) — upstream tool merging in MCP surface
- [ERRORS.md](../dev/ERRORS.md) — `upstream_error` kind
- [TRANSPORT.md](../surfaces/TRANSPORT.md) — HTTP transport setup

### Bubblewrap service permissions

When `LABBY_STDIO_SANDBOX_BACKEND=bubblewrap` is explicitly selected, the host
service must permit the sandbox's user, mount, PID, IPC, UTS and cgroup
namespaces and its mount syscalls. For the systemd unit, a scoped drop-in can
extend the existing policy with `RestrictNamespaces=user mnt pid ipc uts cgroup`
and `SystemCallFilter=@mount`. Keep `LABBY_STDIO_SANDBOX_REQUIRED=1`; do not
disable sandboxing or change host-wide namespace policy to recover an upstream.

The helper binds the explicitly granted `/dev/null` as a device, without
exposing other host devices. SSH grants cover local option files, including
identities and known-hosts files; the destination and remote command
are not interpreted as local paths. Protected-path checks still apply to every
local file grant, including SSH option values.

### Environment-backed HTTP headers

Use `headers_env` for secrets in custom headers, independently of the upstream
bearer token. Values are environment variable **names**, not shell expressions.
Literal `headers` values are unchanged and do not expand `${...}`. Names must
be unique ignoring case across both maps; `Authorization` remains reserved for
`bearer_token_env` or OAuth. WebSocket and stdio transports reject both maps.

```toml
[[upstream]]
name = "account"
url = "https://account.example.com/mcp"
bearer_token_env = "ACCOUNT_API_TOKEN"

[upstream.headers_env]
CF-Access-Client-Id = "CF_ACCESS_CLIENT_ID"
CF-Access-Client-Secret = "CF_ACCESS_CLIENT_SECRET"
```

Make these variables available to the gateway process using its normal environment
configuration. Environment names use `[A-Za-z_][A-Za-z0-9_]*`. Resolution occurs
when a connection is established (including reconnection), without persisting
resolved values. Reconnect after changing credentials; an existing connection
retains its headers. Missing, blank, non-Unicode, or invalid HTTP header values
fail closed without reporting secret contents. Environment-backed header values
are marked sensitive for transport debug output. Existing destination and redirect
policies apply to these headers just as to literal custom headers.

Management surfaces accept the same `headers_env` map in `gateway.add`'s `spec`
and `gateway.update`'s `patch`. An omitted patch field preserves the map; `{}`
clears it. CLI equivalents:

```bash
labby server set account --headers-env '{"CF-Access-Client-Id":"CF_ACCESS_CLIENT_ID","CF-Access-Client-Secret":"CF_ACCESS_CLIENT_SECRET"}'
labby server set account --clear-headers-env
```

`labby server add` also accepts `--headers-env`. These commands carry only
variable names; configure secret values through the selected installation's
normal environment workflow.

### Secret stdio environment values

A stdio server that takes an API key or token in its environment uses
`secret_env` instead of a plain `env` value. The upstream stores names only:

```toml
[[upstream]]
name = "figma"
command = "npx"
args = ["-y", "figma-developer-mcp", "--stdio"]

[upstream.secret_env]
FIGMA_API_KEY = "LABBY_GW_FIGMA_ENV_FIGMA_API_KEY"
```

Set the values with `--env NAME`, which reads each value from standard input:

```bash
printf '%s\n' "$FIGMA_TOKEN" | labby server add figma --command npx --arg=-y --arg figma-developer-mcp --arg=--stdio --env FIGMA_API_KEY
printf '%s\n%s\n' "$KEY_A" "$KEY_B" | labby server set figma --env FIGMA_API_KEY --env OTHER_TOKEN
```

- **Framing.** One value per line, in `--env` flag order. Lines end in LF or
  CRLF, and the final newline is optional. The number of lines must equal the
  number of flags. A value is taken verbatim apart from the line ending, so it
  cannot contain a line break. Values never come from argv, and the command
  refuses a terminal on standard input rather than echo a secret.
- **Validation.** Names match `^[A-Z][A-Z0-9_]*$`. Labby refuses names the stdio
  launcher forwards or sets (`PATH`, `HOME`, `TMPDIR`, TLS and locale variables,
  and the rest of the parent allowlist), the sandbox grants
  `UPSTREAM_STATE_DIR` and `UPSTREAM_READ_ONLY_PATHS`, loader and interpreter
  injection names (`LD_*`, `DYLD_*`, `NODE_OPTIONS`, `PYTHONPATH`, and similar),
  `LABBY_*`, and the upstream's own `bearer_token_env`. A `secret_env`
  credential name must be `LABBY_GW_<UPSTREAM>_ENV_<NAME>` (or the numbered form
  below), so a configuration
  cannot hand a child an unrelated installation secret. A value must be
  non-empty and at most 16384 bytes; an upstream holds at most 32. Standard
  input is capped at the sum of those limits. Invalid input fails before any
  write, and errors name the variable, never the value.
- **Storage.** The gateway writes each value to its credential file
  (`$LABBY_HOME/.env`) through the same backed-up, transactional path as
  `bearer_token_value`, under `LABBY_GW_<UPSTREAM>_ENV_<NAME>`. If another
  upstream already uses that variable, as `git-hub` and `git_hub` would, the new
  one gets a number: `LABBY_GW_<UPSTREAM>_2_ENV_<NAME>`. A later `set`
  rotates the same key, also after a rename, unless an older Labby gave it to
  two upstreams: then this one gets a number. `set` adds or replaces only the
  named values and keeps every other `env` and `secret_env` entry; a plain
  `env` entry with the same name becomes secret. A failed reconcile restores the
  previous values. `server remove` leaves the credential-file entries in place,
  as it does for bearer tokens.
- **Spawn.** Values are read again from the credential file on every spawn (a
  genuine external process override keeps precedence) and are layered over the
  cleared, allowlisted child environment. A missing or empty value refuses the
  spawn with `upstream_credential_missing`. A credential write reconnects every
  upstream that references the key and revokes its retained tasks.
- **Redaction.** Reads return names only: `gateway.get`/`gateway.list` and
  `labby server get|list` report `secret_env` as a list of child variable
  names. The spawn log records variable names only. Dry-run previews show
  `[redacted]`, and Code Mode parameter traces redact `secret_env_values`,
  `secret_header_values` and `bearer_token_value`.

API and MCP callers pass the values as the write-only `secret_env_values`
object (child name to value) on `gateway.add` or `gateway.update`, with the
same validation. No action returns a value.

An upstream with an address can need a secret in a header other than
`Authorization`, such as `X-API-Key`. `secret_header_values` (header name to
value) on the same two actions stores each one in the credential file as
`LABBY_GW_<NAME>_HEADER_<HEADER>` and keeps only that name, in `headers_env`.
`Authorization` is refused there; it is `bearer_token_value`.
