---
title: "Environment Variables"
created: "2026-07-30"
updated: "2026-12-23"
---

# Environment Variables

This document lists the `labby` environment variables that matter for transport
and auth setup. The complete per-service env inventory is generated from
`PluginMeta` and lives in
[generated/env-reference.md](../generated/env-reference.md) and
[generated/env-reference.json](../generated/env-reference.json).

## State Root

`LABBY_HOME` selects Labby's durable state root and must be absolute. With an
explicit value, configuration is read from `$LABBY_HOME/config.toml`, dotenv
values from `$LABBY_HOME/.env`, and the access-control database from the fixed
path `$LABBY_HOME/access.db`. Without it, the durable state root defaults to
`~/.labby`. Do not use a relative working-directory path for daemon or stdio
launches.

An explicit `LABBY_HOME` is exclusive: Labby does not consult a conflicting
current-directory `config.toml` or `.env`, and gateway credential writes use
the same selected root. Without an explicit root, the same files live under
`~/.labby`; current-directory files are not implicit overrides. Selected dotenv
files fail visibly on read or parse errors rather than producing partial
settings state.

The fixed `labby.service` lifecycle preflight resolves its port only from
`/home/labby/.labby/.env`, then `/home/labby/.labby/config.toml`, then the
built-in `8765` default. An invoking administrator's `LABBY_MCP_HTTP_PORT`,
`HOME`, or `LABBY_HOME` is not inherited by systemd and cannot influence the
install/restart collision check.

The access store has no independent environment override.
`LABBY_AUTH_SQLITE_PATH` selects the OAuth authorization store, not
`access.db`. The OAuth authorization store and its signing key default to
`$LABBY_HOME/auth.db` and `$LABBY_HOME/auth-jwt.pem` in the same selected root;
only an explicit `LABBY_AUTH_SQLITE_PATH` or `LABBY_AUTH_KEY_PATH` (or the
matching `[auth]` setting) places them elsewhere.

An installation that starts using an explicit `LABBY_HOME` therefore stops
reading a pre-existing `~/.labby/auth.db`, which holds issued OAuth refresh
tokens and registered OAuth clients: the new root starts with an empty store
and a new signing key. Labby never moves, copies, or deletes those files. It
warns at startup and reports an `auth:legacy-store` doctor finding naming both
paths; move `auth.db` and `auth-jwt.pem` into the selected root, or set
`LABBY_AUTH_SQLITE_PATH` and `LABBY_AUTH_KEY_PATH` to the existing files.

The upstream dotenv fallback for `bearer_token_env` reads `$LABBY_HOME/.env`
as well; a non-absolute root is ignored there rather than read relative to the
working directory. An explicitly configured reference must resolve to a nonempty
credential or the upstream fails with `upstream_credential_missing` before
connection/spawn. An empty or non-Unicode process value never falls back to a
stale dotenv value; see [Upstream authentication](../services/UPSTREAM.md#bearer-token).
A standalone stdio fallback uses its own resolved state root, so
configure an explicit remote daemon target when stdio must share the daemon's
project and membership state.

## Dev Container Runtime

Production Dev Containers require one complete restricted Incus HTTPS
configuration:

```env
LABBY_DEV_CONTAINER_INCUS_URL=https://tootie:8443
LABBY_DEV_CONTAINER_INCUS_PROJECT=labby-dev-containers
LABBY_DEV_CONTAINER_INCUS_CLIENT_CERT=/home/labby/.labby/incus/client.crt
LABBY_DEV_CONTAINER_INCUS_CLIENT_KEY=/home/labby/.labby/incus/client.key
LABBY_DEV_CONTAINER_INCUS_SERVER_CERT=/home/labby/.labby/incus/server.crt
```

The URL must be an HTTPS origin with no credentials, query, fragment, or path.
The project is always added by Labby and cannot be overridden in the URL. All
three credential paths must be absolute, regular, non-symlink files of at most
64 KiB. The client key must have no group or world permissions. Labby disables
proxy discovery and built-in certificate roots for this client, pins the Incus
server certificate, and presents the configured client certificate and key.

Leaving all five variables unset makes the runtime unavailable. Setting only a
subset or supplying invalid values also fails closed; there is no local-socket,
default-project, or unauthenticated fallback. The test-only deterministic
runtime remains gated by the `proxy-testkit` feature and
`LABBY_E2E_DETERMINISTIC_EXECUTORS`.

## 1Password References

Labby reads an `op://vault/item/field` reference with the 1Password CLI
(`op read`) in two places: a Claude account's `token` in
[`agent_host.accounts.add`](../services/AGENT_HOST.md), and a source variable
named by `dev_containers.environment_secrets`, when a Dev Container that uses
it is created. Other variables take the text as is.

- `LABBY_OP_PROGRAM` names the `op` binary to run. Default: `op` on the `PATH`.
- `op` must be signed in for the OS user that runs Labby. For a service, set
  `OP_SERVICE_ACCOUNT_TOKEN` or a 1Password Connect server in its environment.
  On a workstation the 1Password desktop app also works.
- Each read may take up to 30 seconds, then fails.

## Depot Discovery Credentials

Named Depot discovery providers reference host-managed `LABBY_DEPOT_*_TOKEN`
keys from TOML. These keys follow the normal process-over-dotenv precedence;
their values stay server-side. Public Depot uses its fixed anonymous endpoint
unless the operator configures `[depot.public_read_binding]`; that binding
requires a protected read credential and an exact acquisition connection.
See [Depot discovery configuration](CONFIG.md#depot-discovery-configuration).

The legacy keys are `LABBY_DEPOT_URL`, `LABBY_DEPOT_ENABLED`, and
`LABBY_DEPOT_TOKEN`. The discovery configuration normalizer distinguishes an
absent enable flag from explicit disable and requires a token for an enabled
legacy URL. A persisted migration marker or removal tombstone takes precedence
over legacy environment normalization. See [CONFIG.md](CONFIG.md#depot-discovery-configuration).

## Operator Notifications

These process settings are editable through Settings → Notifications and use
the normal selected-installation dotenv loading. Settings changes are marked
restart-required. They are runtime/settings fields, separate from the generated
per-service `PluginMeta` inventory.

| Variable | Default | Behavior |
| --- | --- | --- |
| `LABBY_NOTIFICATIONS_ENABLED` | `true` | Enables the Depot failure monitor; `0`, `false`, `no`, or `off` disables it. Existing inbox records remain readable. |
| `LABBY_NOTIFICATION_RETENTION` | `200` | Recent inbox records; clamped to 10–2,000 when opening the persistent store. |
| `LABBY_DEPOT_MONITOR_INTERVAL_SECONDS` | `30` | Poll interval, clamped to 10–3,600 seconds. |
| `APPRISE_URL` | unset | Optional HTTP(S) Apprise API base URL; redirects are disabled. |
| `APPRISE_TOKEN` | unset | Optional secret stateful configuration key appended to `/notify/{KEY}`; without it, delivery uses `/notify`. |

The monitor currently requires the legacy `LABBY_DEPOT_ENABLED=1`,
`LABBY_DEPOT_URL`, and `LABBY_DEPOT_TOKEN` configuration. It does not iterate
named discovery providers. `APPRISE_TOKEN` values are never returned by the
settings API: state reports a configured marker and a process-local opaque
fingerprint for stale-write protection. Delivery has a three-second connect
and eight-second total request timeout. See
[Operations](../OPERATIONS.md#operator-notifications) for persistence, retries,
and coverage limits, and the
[settings field definitions](../../crates/labby/src/dispatch/setup/settings.rs)
for the editable schema.

## Direct Stdio Proxy

The default bearer secret is separate from the hosted daemon administrator
token:

```env
LABBY_PROXY_BEARER_TOKEN=replace-with-a-generated-secret
```

`proxy.bearer_token_env` may name another key. `labby config proxy set --auth
bearer` generates and writes the value when it is absent; piping a value to
`--bearer-token-stdin` replaces it without writing the literal to TOML.

Other proxy-adjacent process controls are:

```env
LABBY_TAILSCALE_BIN=tailscale
LABBY_GW_UPSTREAM_STDERR=debug
```

`LABBY_PROXY_TEST_RENEW_MS` exists only under the `proxy-testkit` feature and
is not production configuration. OAuth proxy runs also use the live-daemon
discovery/auth variables described below. There are no environment aliases for
the non-secret `[proxy]` exposure, auth, path, port/range, scope, inheritance,
or shutdown preferences. See the
[stdio MCP proxy guide](../guides/STDIO_MCP_PROXY.md#configuration-and-precedence)
and generated [proxy environment inventory](../generated/env-reference.md).

## HTTP Auth

Bearer mode:

```env
LABBY_AUTH_MODE=bearer
LABBY_MCP_HTTP_TOKEN=replace-me
```

OAuth mode:

```env
LABBY_AUTH_MODE=oauth
LABBY_PUBLIC_URL=https://lab.example.com
LABBY_GOOGLE_CLIENT_ID=google-client-id
LABBY_GOOGLE_CLIENT_SECRET=google-client-secret
LABBY_AUTH_ADMIN_EMAIL=admin@example.com
```

Authelia alternative (open beta; do not configure Google credentials at the same time):

```env
LABBY_AUTH_MODE=oauth
LABBY_AUTH_PROVIDER=authelia
LABBY_PUBLIC_URL=https://lab.example.com
LABBY_AUTHELIA_ISSUER_URL=https://auth.example.com
LABBY_AUTHELIA_CLIENT_ID=labby
LABBY_AUTHELIA_CLIENT_SECRET=replace-me
# Optional only when the exact issuer uses a private CA:
# LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN=https://auth.example.com
# LABBY_AUTHELIA_CA_CERT_PATH=/etc/labby/authelia-ca.pem
LABBY_AUTH_ADMIN_EMAIL=admin@example.com
```

Linear alternative ([setup and access policy](OAUTH.md#linear)):

```env
LABBY_AUTH_MODE=oauth
LABBY_AUTH_PROVIDER=linear
LABBY_PUBLIC_URL=https://lab.example.com
LABBY_LINEAR_CLIENT_ID=linear-oauth-client-id
LABBY_LINEAR_WORKSPACE_ID=2a5332a8-b7a7-465e-aaae-fc59f8e65566
LABBY_AUTH_ADMIN_EMAIL=admin@example.com
```

OpenID Connect alternative ([who gets in and what the login must offer](OAUTH.md#openid-connect-login)):

```env
LABBY_AUTH_MODE=oauth
LABBY_AUTH_PROVIDER=oidc
LABBY_PUBLIC_URL=https://lab.example.com
LABBY_OIDC_ISSUER_URL=https://login.example.com
LABBY_OIDC_CLIENT_ID=labby
LABBY_AUTH_ADMIN_EMAIL=admin@example.com
LABBY_AUTH_ALLOWED_EMAIL_DOMAINS=example.com
```

Optional auth overrides:

```env
LABBY_AUTH_SQLITE_PATH=/var/lib/labby/auth.db
LABBY_AUTH_KEY_PATH=/var/lib/labby/auth-jwt.pem
LABBY_AUTH_ALLOWED_REDIRECT_URIS=https://callback.example.com/callback/*
LABBY_AUTH_ALLOWED_EMAIL_DOMAINS=example.com,corp.example.com
LABBY_GOOGLE_CALLBACK_PATH=/auth/google/callback
LABBY_GOOGLE_SCOPES=openid,email,profile
LABBY_AUTH_ACCESS_TOKEN_TTL_SECS=3600
LABBY_AUTH_REFRESH_TOKEN_TTL_SECS=2592000
LABBY_AUTH_CODE_TTL_SECS=300
LABBY_AUTH_TOKEN_REQUESTS_PER_MINUTE=120
LABBY_AUTH_CODEX_ISSUER_COMPATIBILITY=false
LABBY_AUTH_MACHINE_CLIENTS_JSON=[{"client_id":"ci-agent","client_secret":"replace-me","resources":["https://lab.example.com/mcp"],"scopes":["lab"]}]
LABBY_AUTH_ENTERPRISE_ISSUERS_JSON=[{"issuer":"https://idp.example.com","jwks_uri":"https://idp.example.com/jwks","allowed_client_ids":["ci-agent"]}]
```

These non-secret overrides can also live in `config.toml` under `[auth]`.

Rules:

- `LABBY_AUTH_MODE` defaults to `bearer`
- bearer mode keeps using `LABBY_MCP_HTTP_TOKEN`
- oauth mode requires `LABBY_PUBLIC_URL`, `LABBY_AUTH_ADMIN_EMAIL`, and exactly one complete provider configuration
- Authelia support is open beta and pinned in CI to 4.39.10. Register only the exact `/auth/oidc/callback`, `client_secret_basic`, authorization code flow, and PKCE S256 with `openid email profile`; do not grant `offline_access`.
- `LABBY_AUTH_ADMIN_EMAIL` is the provider-neutral administrator email, or a comma-separated list of them (for example `owner@example.com,second-admin@example.com`); startup fails closed if it is empty under oauth mode so no identity can authenticate without explicit permission. Only browser sessions whose verified email is in this list receive the configured static-token scopes (default `lab:read lab:admin`). The list is also editable in the web UI under **Settings → Authentication → Administrators** (`setup` action `settings.env.update`); only the operator — a listed administrator's browser session, a loopback caller, or an operator transport credential — may save it; an empty or malformed list is refused on every setup write path (`settings.env.update`, `draft.set`, `draft.commit`); and the change applies after restart. Because the process environment takes precedence over `.env`, a variable the service manager sets cannot be changed from Settings: `settings.state` reports the effective value with `overridden_by_env`, the UI shows it read-only, and `settings.env.update` refuses the write.
- The SQLite-backed allowlist admits additional users. It is admission, not an administrative grant: other allowlisted browser sessions receive the static-token scopes with each `<prefix>:admin` lowered to `<prefix>` (default `lab:read lab`). Grant administrative reach with `access.platform_admin.grant`; see [Browser session scopes](./OAUTH.md#browser-session-scopes-and-domain-admission).
- `LABBY_AUTH_ALLOWED_EMAIL_DOMAINS` admits verified identities in the configured domains, but the match differs by provider and by surface. At the login callback, Google matches the provider-asserted `hd` (hosted domain) claim; Authelia and `oidc` match the domain of the verified email claim. After login, the per-request browser-session re-check honors the domain list only for Authelia and `oidc`, and project-bound MCP team auto-provision matches the email address suffix for all three. This inconsistency is an open issue; see the [per-surface table](./OAUTH.md#domain-allowlist-behavior-by-provider-and-surface). Empty (the default) disables domain-based access.
- `LABBY_GOOGLE_CALLBACK_URL` optionally sends the browser callback to a webapp host that differs from the stable OAuth issuer in `LABBY_PUBLIC_URL`
- `LABBY_AUTH_CODEX_ISSUER_COMPATIBILITY=true` is an explicit temporary workaround for [openai/codex#34684](https://github.com/openai/codex/issues/34684); it disables RFC 9207 response-issuer advertisement and emission and should be removed after affected Codex clients are fixed
- the old external issuer variables (`LABBY_OAUTH_ISSUER`, `LABBY_OAUTH_AUDIENCE`, `LABBY_OAUTH_CLIENT_ID`) are no longer used
- `LABBY_PUBLIC_URL` also feeds RFC 9728 metadata, JWT issuer/audience, and HTTP allowed-host derivation

## Remote Gateway CLI Usage

`LABBY_SERVER_URL` selects the remote authority for gateway CLI and direct
stdio MCP proxy discovery. Authenticate with `LABBY_MCP_HTTP_TOKEN` or a saved
operator session from `labby auth login --server <url>`; an
explicit target fails closed instead of falling back to local configuration.
It does not configure the daemon listener. This client-side selector is outside
the generated per-service environment inventory.

Server mutations (`labby server add/set/remove/enable/disable` and
`labby gateway reload`) and
related server authentication, route, discovery, import, and Code Mode
workflows prefer the live `labby serve` daemon's HTTP API over their own local
`config.toml` mutation --
see `docs/services/GATEWAY.md` for why that split exists. To reach a daemon
running on a different host (not just the one the CLI happens to run on),
the invoking machine should configure an explicit client target and the
daemon's bearer token:

```env
LABBY_MCP_HTTP_TOKEN=same-token-as-the-daemon
LABBY_SERVER_URL=https://labby.example.com
```

- When using static bearer authentication, `LABBY_MCP_HTTP_TOKEN` must be the *same* token the daemon itself uses for
  bearer auth. It takes precedence over a saved operator OAuth session.
  Without either credential, protected operations fail with `auth_required`
  or `auth_failed`, as applicable.
- `CLAUDE_PLUGIN_OPTION_SERVER_URL` is the invocation-scoped target supplied by
  the Labby Claude plugin. It takes precedence over `LABBY_SERVER_URL` and is
  authenticated only with its paired `CLAUDE_PLUGIN_OPTION_API_TOKEN`; it
  never inherits `LABBY_MCP_HTTP_TOKEN`.
- `LABBY_SERVER_URL` is the ordinary CLI/stdio client target. Both explicit
  targets fail closed: invalid, unreachable, unauthorized, incompatible, or
  post-detection failures are returned and never read or execute against a
  local `config.toml`.
- Without either explicit target, detection remains opportunistic: local bind,
  then `LABBY_MCP_GATEWAY_URL`, then `LABBY_PUBLIC_URL`. Bounded exhaustion may
  fall back to standalone local state for bootstrap compatibility.
- A terminal `/mcp` is normalized to the daemon base while a reverse-proxy path
  prefix is preserved. Remote targets require HTTPS; loopback HTTP is allowed.
  Redirects, URL credentials, query strings, and fragments are rejected.
- `LABBY_SERVER_URL` and `LABBY_MCP_HTTP_TOKEN` form one trusted operator
  authority domain. The invocation-scoped plugin target and
  `CLAUDE_PLUGIN_OPTION_API_TOKEN` form a separate paired authority domain.
  Do not point either target at a server you do not administer.

On CLI commands supporting remote selection, global `--server` or `--context`
takes precedence over those environment variables. A selected saved context
also supplies the target when neither environment variable is set. These
argument/context targets use destination-bound saved OAuth credentials and
never borrow `LABBY_MCP_HTTP_TOKEN`; they also fail closed. Opportunistic
detection applies only when none of these selectors supplies a target.

Verified from a temporary bare client home with no `config.toml` or local
database: the upstream get operation (now `labby server get`) reached the configured live daemon through both
explicit target variables with their paired credentials, without creating
local state. The local
`GatewayManager` is built lazily only when opportunistic detection returns no
daemon; explicit failures and successful remote dispatches never create it.

## Remote MCP Stdio Usage

`labby serve --transport stdio` (a.k.a. `labby mcp`) applies the same
principle at the protocol level, not just for gateway-management actions:
before building anything local, it probes for a live daemon exactly like the
CLI does above. If one is reachable, the stdio process runs as a pure
bridge -- every `tools/`, `resources/`, and `prompts/` request coming in over
stdio is forwarded to the live daemon's own MCP endpoint and the response
piped straight back, with no local `GatewayManager`, upstream pool, or OAuth
state of its own. This is what keeps a locally spawned stdio MCP client
(e.g. an editor or agent configured to run `labby mcp` instead of connecting
to the daemon directly over HTTP) from becoming a second, silently-diverging
gateway instance. Explicit targets use bounded MCP initialization and fail
closed; standalone fallback applies only after opportunistic discovery returns
no daemon.

## Service Environment Variables

### Code Mode runner isolation

Code Mode uses the direct process backend by default. Linux/KVM deployments may
opt into Microsandbox runner isolation with all three variables:

```env
LABBY_CODE_MODE_RUNNER_BACKEND=microsandbox
LABBY_CODE_MODE_MICROSANDBOX_EXE=/absolute/root-or-service-owned/path/to/msb
LABBY_CODE_MODE_MICROSANDBOX_IMAGE=debian@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
LABBY_CODE_MODE_MICROSANDBOX_MAX_RUNNERS=4
LABBY_CODE_MODE_MICROSANDBOX_HELPER_TIMEOUT_MS=5000
```

- `LABBY_CODE_MODE_RUNNER_BACKEND` accepts `process` (default) or
  `microsandbox` (Linux only).
- `LABBY_CODE_MODE_MICROSANDBOX_EXE` is required for `microsandbox` and must be
  an absolute executable path owned by root or the service user and not writable
  by group/other.
- `LABBY_CODE_MODE_MICROSANDBOX_IMAGE` is required for `microsandbox`, must be
  an immutable OCI digest reference (`name@sha256:<64 hex>`), and must already
  be cached. URLs, userinfo, queries, and tag-only references are rejected.
  Runtime pulls are disabled with `--pull never`. Before `labby host service
  install` or `labby host service restart` stops the healthy service, Labby preflights
  this setting. A legacy mutable alias or short pinned reference is migrated only
  when its exact digest can be proven from the `labby` service user's existing
  Microsandbox cache: Labby registers the canonical registry+digest reference,
  atomically rewrites the persistent `.env` or systemd drop-in, reloads systemd
  when needed, and verifies the effective value. Missing cache state, an unsafe
  alias, or an untraceable persistent source fails the preflight before restart.
- `LABBY_CODE_MODE_MICROSANDBOX_MAX_RUNNERS` optionally bounds concurrent
  microVMs process-wide (default `4`, hard maximum `16`) independently of the
  generic runner-pool size and overflow settings.
- `LABBY_CODE_MODE_MICROSANDBOX_HELPER_TIMEOUT_MS` optionally raises the
  wall-clock bound on one `msb` helper invocation (create, list, remove;
  default `5000`, read once at startup). The bound is wall-clock, so on a
  saturated host a helper that would have finished can be killed and reported
  as `cleanup_timeout`. Raise it on busy hosts; the cost is slower detection of
  a genuinely hung helper.

The host must separately provide working KVM access plus compatible `msb` and
`libkrunfw` installations. See [CODE_MODE.md](../dev/CODE_MODE.md#microsandbox-runner-isolation-opt-in).

### Code Mode capacity and callbacks

| Variable | Default and use |
| --- | --- |
| `LABBY_CODE_MODE_POOL_SIZE` | 2 reusable process runners. |
| `LABBY_CODE_MODE_POOL_MAX_OVERFLOW` | Up to 8 additional process runners during bursts. |
| `LABBY_CODE_MODE_POOL_RECYCLE_AFTER` | Recycle a runner after 100 uses. |
| `LABBY_CODE_MODE_RUNNER_EXE` | The current Labby executable starts the runner. Set an override to the absolute path of a runner from the same Labby build. The host and runner use a build-specific wire protocol and do not negotiate a version. |
| `LABBY_CODE_MODE_GIT_EXE` | Workspace Git uses `/usr/bin/git` on Unix and `git.exe` on Windows. Use an absolute override for other installations. |
| `LABBY_CODE_MODE_SANDBOX_PROFILE_JSON` | Operator-supplied execution profile for sandbox workloads. Required when those workloads run. |
| `LABBY_CODE_MODE_AUTO_ARTIFACT_THRESHOLD_BYTES` | Preserve eligible responses above 24 KiB as artifacts. Zero disables automatic preservation. |
| `LABBY_CODE_MODE_ARTIFACT_MAX_MIB` | 8 MiB per artifact by default. |
| `LABBY_CODE_MODE_ARTIFACT_MAX_STORE_MIB` | 4,096 MiB for retained payloads. Zero disables byte pruning. |
| `LABBY_CODE_MODE_ARTIFACT_RETENTION_RUNS` | 200 run directories per owner. Zero disables count pruning. |
| `LABBY_CODE_MODE_MAX_CALLS_PER_RUN` | 512 calls per run by default, with a ceiling of 2,048. |
| `LABBY_CODE_MODE_CALLTOOL_RESULT_MAX_MIB` | 8 MiB per returned call result by default. |
| `LABBY_CODE_MODE_WIDGET_CALLBACKS` | Disabled by default. Enabling this permits known upstream tools to be called by name while Code Mode hides them from discovery. |

Artifact quota accounting uses filesystem notifications on local ext4, XFS,
Btrfs and tmpfs stores on Linux. A change made outside Labby updates the next
admission. A lost notification triggers a full inventory. Other filesystems or
an exhausted watch limit use file metadata checks on admission.

For values with a `[code_mode]` configuration setting, the environment
overrides the configured value.

### Agent execution provider

Product Agents and Agent Tasks execute through one OpenAI-compatible provider
configured in Labby's private environment file:

```env
LABBY_AGENT_PROVIDER_PROTOCOL=openai
LABBY_PHOENIX_OPENAI_BASE_URL=http://127.0.0.1:43871/v1
# LABBY_PHOENIX_OPENAI_API_KEY=<labby_phoenix_openai_api_key>
```

- `LABBY_AGENT_PROVIDER_PROTOCOL` selects `openai` for standard `/models` and
  `/chat/completions`, or `phoenix` for the provider's session extensions.
  An omitted value retains legacy `phoenix` behavior. Settings supplies both
  valid choices. This controls built-in Agents, not the Assistant lifecycle.
- `LABBY_PHOENIX_OPENAI_BASE_URL` must be an absolute `http(s)` URL reachable
  from the Labby process, with no embedded credentials, query, or fragment. The
  immutable Agent harness digest is derived from it, so changing the provider
  changes which revisions may run.
- `LABBY_PHOENIX_OPENAI_API_KEY` is optional and secret; it is sent as bearer
  authentication and never logged.

These variables are listed under the `agents` service in the generated
reference and in the settings environment schema. See
[AGENT_TASKS.md](../services/AGENT_TASKS.md).

Supported environment variables are generated from current product metadata.
Gateway upstream secrets are referenced indirectly by environment-variable name;
for example, a persisted upstream may point at
`LABBY_GW_GITHUB_AUTH_HEADER` without storing its value in TOML.

Use [../generated/env-reference.md](../generated/env-reference.md) for the current
required/optional environment-variable matrix, secret flags, and examples.

### Access-store migration approval

Opening an existing access schema older than the binary's schema (currently
v9, fingerprint `labby-access-v9-20260918`) is denied unless the operator supplies an
approval document bound to an independent rollback checkpoint, the exact
source and target, and an explicit activation. Supply it to the offline
`labby state access migrate` command with the daemon stopped:

```env
LABBY_ACCESS_MIGRATION_EVIDENCE=/run/labby/access-migration-v9.json
```

The JSON document uses schema `labby.access-migration-approval/v1` and contains
`operation_id`, `source_version`, `target_version`, `target_fingerprint`,
`checkpoint_path`, `checkpoint_sha256`, and `activate: true`. For the current
binary, `target_version` is `9` and `target_fingerprint` is
`labby-access-v9-20260918`; `source_version` must match the actual store,
including `8` for either recognized v8 shape. The checkpoint
must be a separate consolidated SQLite copy of the quiesced source (`VACUUM
INTO` or the online backup API) whose streamed file digest matches
`checkpoint_sha256`; the live store is verified against it logically (schema
manifest plus per-table content), so a WAL-mode source does not have to match
byte-for-byte. An optional legacy `source_sha256` field is accepted and must
equal `checkpoint_sha256`. Set this only after completing and retaining the
rehearsal evidence described in the multi-user migration runbook. Missing,
stale, mismatched, or replayed evidence leaves the access runtime unavailable
without changing the database. With the daemon stopped, run
`labby state access migrate` to activate the approved migration under the
installation lifecycle lock; it does not bootstrap an owner or issue credentials.

### Managed Depot authority secrets

A `labby_managed` Depot pair resolves two secrets from environment variables
whose *names* are configurable in the Depot preferences; the values are never
persisted or projected:

| Variable | Default for | Secret |
| --- | --- | --- |
| `LABBY_DEPOT_AUTHORITY_TOKEN` | `authority_bearer_token_env` (bearer presented to Depot's authority inbox) | yes |
| `LABBY_DEPOT_AUTHORITY_SIGNING_KEY` | `authority_signing_key_env` (base64url, no padding, 32-byte Ed25519 seed for projection envelopes and delegated assertions) | yes |

Configured names must stay in the `LABBY_DEPOT_*` namespace and end in
`_TOKEN` or `_KEY`. Overlapping key rotation registers up to seven additional
`(key_id, signing_key_env)` pairs under `authority_overlap_signing_keys`; the
active key stays `authority_key_id` / `authority_signing_key_env`. The seed
material is zeroized after the key is derived, and a malformed seed fails
startup fast.

## Provisioning Environment

`labby setup --provision` and `scripts/incus-bootstrap.sh` also honor:

```env
TS_AUTHKEY=tskey-auth-...
```

When set, provisioning installs Tailscale and joins the host/container to the
tailnet using `tailscale up --auth-key=file:/run/labby-ts-authkey`. The key is
written only to a root-owned runtime file for the join, then removed. Leave it
unset to skip Tailscale join.
