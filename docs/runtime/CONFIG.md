---
title: "Runtime Configuration"
created: "2026-07-30"
updated: "2026-10-21"
---

# Runtime Configuration

Labby separates non-secret preferences from secrets and endpoint credentials.

## Files And Precedence

With an explicit `LABBY_HOME`, Labby reads exactly one TOML file:

1. `$LABBY_HOME/config.toml`

It does not inspect `./config.toml`, current-directory `.env`, or user-home
fallbacks. This makes the selected installation root authoritative for TOML,
dotenv credentials, and durable state. Without `LABBY_HOME`, the one canonical
root is `~/.labby`, including `~/.labby/config.toml`.

`LABBY_HOME` must be an absolute path. The access-control store is always
`$LABBY_HOME/access.db`; without an override it is `~/.labby/access.db`.
Relative or insecure state roots fail closed. Keep the database and its
`-wal`/`-shm` sidecars together under a service-owned directory; there is no
separate access-database path override.

Runtime precedence is:

1. CLI flags
2. Environment variables, including `~/.labby/.env`
3. `config.toml`
4. Built-in defaults

Existing process values win over dotenv files. With an explicit root, Labby
loads only `$LABBY_HOME/.env`; otherwise it loads only `~/.labby/.env`. Any
selected dotenv read or parse error fails visibly. Development commands that
need different state should set an absolute `LABBY_HOME` instead of relying on
the shell's current directory. Proxy CLI overrides are applied after the TOML
model loads.

Keep secrets, tokens, passwords, OAuth client secrets, and upstream credential
values in `$LABBY_HOME/.env` (normally `~/.labby/.env`). Gateway credential
mutations write beside the selected `config.toml`; they never independently
fall back to another home. Keep product preferences in TOML. The annotated
example in [../../.config/config.example.toml](../../.config/config.example.toml)
is the canonical hand-written configuration sample. Generated environment
metadata lives in [../generated/env-reference.md](../generated/env-reference.md).
The code-owned proxy key inventory lives in
[../generated/proxy-config-reference.md](../generated/proxy-config-reference.md).

Persisted TOML uses `config_version = 1`. Legacy files without the key migrate
to version 1 on their next supported mutation; a future/unsupported version
fails closed. Unknown keys inside most Labby-owned sections are errors with the
offending field path. Sections that tolerate them, such as `[gateway]` and
`[[upstream]]`, log one warning per ignored key at startup and on every gateway
reload. A top-level setting such as `upstream_request_timeout_ms` written below a
`[table]` header belongs to that table, so its warning says to move it above the
first header. Unknown top-level scalar keys (for example `mcpp = 1` or
`config_verzion = 1`) are also errors. Foreign extensions must be explicitly
namespaced as TOML tables (for example `[vendor.example]`); those sections
remain accepted and are preserved by supported gateway/settings mutations.
`labby config check` lists the same ignored keys under `warnings`, and
`setup check` and Doctor report each one as a non-fatal `config_key_ignored`
problem.

A value of the wrong type, a missing required field or an unknown enum value
fails with the dotted key, its line and column, and the expected type, for
example ``key `mcp.port` (line 2, column 8): wrong type, expected u16``.
`labby config check` never repeats the rejected value, because `config.toml`
can hold secrets. Range checks, such as `upstream_request_timeout_ms` in
`1..=300000` and `upstream_relay_timeout_ms` in `1..=1800000`, run at startup
and on every gateway reload. A bad value stops most commands. A reload that
finds one, from `gateway.reload` or `SIGUSR1`, fails with the key and the file,
and the running gateway keeps its previous configuration.

`labby serve` and `labby mcp` copy `config.toml` to `config.toml.last-good`,
with the same private permissions, each time it loads cleanly: at startup and
after every successful reload, whether a file save, `SIGUSR1`, `gateway.reload`
or a gateway mutation started it. If `config.toml` is invalid when either one starts, it
starts on that copy instead, prints a warning to stderr and logs one with the
error. `config.toml` is left as it is until you fix it. Other commands, such as
`labby doctor` and `labby config check`, still report the broken file.

Gateway bearer-token mutations commit the selected `.env` key with their
configuration transaction and restore that key on failure, preserving unrelated
entries. They reconnect upstreams referencing the changed key. A manual
`gateway.reload` also reconnects bearer upstreams and observes changed
file-managed credentials. Sending the daemon `SIGUSR1` runs the same reload.
A key supplied by the external process environment
before startup dotenv loading remains authoritative until process restart;
gateway mutations do not overwrite that environment authority.

Supported settings mutations create a mode-`0600` recovery copy beside
`config.toml` before replacing it. Labby retains at most 10 copies, 30 days,
and 64 MiB, while always preserving the newest recovery point. A successful
mutation can therefore return `maintenance_warning` when the new configuration
was durably committed but backup pruning or directory synchronization failed;
do not retry the mutation as though it were unapplied. Verify the active file,
run `labby doctor system --json`, preserve the newest
`config.toml.bak.*`, then correct directory permissions/capacity and remove only
older verified copies. Restore by stopping Labby, copying the selected backup
over `config.toml` with mode `0600`, and restarting before running doctor again.

## Live reload

`labby serve` and `labby mcp` watch `config.toml` and the `.env` beside it.
Saving either one reloads the running daemon after a short quiet period, so
editors that write in several steps are applied once. A save that leaves both
files unchanged does nothing. `SIGUSR1` (`systemctl reload labby` for the host
service), `labby gateway reload` and `gateway.reload` remain available; set
`LABBY_CONFIG_WATCH=0` to turn the watcher off.

A file-save reload first validates the whole file exactly as startup does. If
any section is invalid, nothing is applied, the running configuration stays in
force, and the warning names the key and line without its value. A valid file
then reconciles the gateway, reconnecting only the upstreams whose settings or
resolved credentials changed.

| Applies on reload | Needs a restart |
| --- | --- |
| `[[upstream]]`, pending and tombstoned imports | `[mcp]`, `[api]`, `[web]`, `[auth]`, `[admin]`, `[oauth]` |
| `upstream_request_timeout_ms`, `upstream_relay_timeout_ms` | `[public_urls]`, `[proxy]`, `[workspace]`, `[phoenix]` |
| `[code_mode]`, `[mcp_apps]` | `[log]` other than `filter`, `[local_logs]` |
| `[gateway]`, including `upstream_max_response_bytes`, `upstream_stderr_level` and `upstream_discovery_concurrency` | `[services]` other than `built_in_upstream_apis_enabled` |
| `[[virtual_servers]]`, loadouts and protected routes not bound to a gateway subset | `[[openapi.specs]]`, `[depot]`, `[artifacts]`, `[tailcat]`, `gateway_import_mode` |
| `[log].filter`, unless `LABBY_LOG` or `--log` set the filter | Gateway-subset protected routes and the loadouts they mount |
| `[services].built_in_upstream_apis_enabled` | Credentials overridden by the external process environment |

When a save changes a section that needs a restart, the daemon logs one warning
naming those sections, and repeats it only when that set changes. Stdio
upstreams pick up a new `upstream_stderr_level` when the reload restarts them.
Bearer, header and stdio `secret_env` credentials saved in `.env` reconnect
the upstreams that use them; a stdio child restarts with the new value. That includes the host service, whose unit also loads `.env` through
`EnvironmentFile=`: a key whose inherited value matches the file at startup
counts as file-managed. A key set to a different value in the process
environment is an external override and stays authoritative until restart.

## Supported Sections

- `[output]`: CLI rendering defaults.
- `[cli]`: non-secret named server/Team contexts and the selected context.
- `[log]` and `[local_logs]`: tracing and local server-log storage.
- `[mcp]`: default transport (`stdio`, `http`, or `unix_socket`), HTTP/TCP bind
  host/port, Unix-socket path/mode/ownership and optional Linux peer-credential
  allowlists, and allowed hosts.
- `[proxy]`: foreground direct stdio-proxy exposure, auth, endpoint path,
  external port selection, bearer secret key name, OAuth scopes, explicit
  child-environment inheritance, and shutdown preference.
- `[api]`: CORS preferences and the explicit trusted-forwarded-authority opt-in.
- `[web]`: exported asset location and development-only auth bypass.
- `[workspace]`: root for the optional filesystem browser. Default:
  `~/.labby/workspace`.
- `[gateway]`: upstream recovery, stdio spawn guard, and extra allowed commands.
- `[code_mode]`: sandbox execution and result-envelope limits, plus
  `task_promotion` (default `true`) and `task_after_ms` (default `2000`) for
  returning long runs to Tasks-capable clients as MCP Tasks, and
  `input_wait_ms` (default `1800000`, 30 minutes; `1000..=7200000`) for how
  long a run waits for the caller to answer one forwarded upstream prompt.
  That wait does not count against `timeout_ms`.
- `[[openapi.specs]]`: allowlisted local Code Mode OpenAPI providers. Each spec
  may use a process-global static `OPENAPI_<LABEL>_TOKEN`/`_API_KEY`, or
  `oauth_upstream = "<gateway-upstream>"` for caller-subject-scoped OAuth.
  These auth modes are mutually exclusive; subject-scoped tokens are resolved
  only at dispatch and are never stored in the OpenAPI registry.
- `[oauth]`: callback relay targets.
- `[auth]`: bearer/OAuth mode and auth-store preferences.
- `[admin]`: runtime opt-in for `lab_admin`.
- `[setup]`: provisioning preferences.
- `[services]`: supported per-service preference overrides.
- `[[upstream]]`: proxied MCP upstreams.
- `[[protected_mcp_routes]]`: route-scoped OAuth resource servers.
- `[[virtual_servers]]`: virtual servers backed by registered Labby services.
- `[public_urls]`: canonical external URLs.
- `[[artifacts.sources]]`: server-owned exact Artifact acquisition
  connections used by durable Skill Library imports.
- `[[skills.sources]]`: git repositories whose skills Labby serves and keeps
  in sync. See [Git skill sources](#git-skill-sources).
- `[phoenix]`: enablement, provider selection, and launch preferences for the
  Phoenix assistant.
- `[agent_host.claude]` and `[agent_host.codex]`: the ACP adapter the
  [agent host](../services/AGENT_HOST.md) starts for each provider, as
  `command`, optional `args` and optional `env`. A provider left out runs
  `claude-agent-acp` or `codex-acp` from `PATH`. Any other
  `[agent_host.<name>]` table adds an ACP agent under that name (lowercase
  letters, digits, `-` and `_`), with the same `command`, `args` and `env` plus
  an optional `label` and `description`. AHP clients see it as its own
  provider. It brings its own login, so it takes no Labby account. Read when
  the host starts, on the first agent-host connection, so a change needs a
  restart.
- `[agent_host]` `acp_v2` (`false` by default): offer the agents above the
  draft ACP v2, and go on with version 1 for those that do not speak it (see
  [ACP v2](../services/AGENT_HOST.md#acp-v2)). Read at the same time.

Top-level gateway timeouts, import mode, tombstones, pending imports, and
quarantined virtual servers are serialized alongside those sections.

## Git skill sources

Labby can serve skills straight from git repositories and keep them current:

```toml
[[skills.sources]]
name = "team"                                   # lowercase letters, digits, '-'
url = "https://github.com/acme/agent-skills.git"
ref = "main"          # optional; default: the remote's default branch
path = "skills"       # optional; default: skills/ when present, else the repo root
interval_secs = 300   # optional; default 300, minimum 30
```

The daemon fetches each source with the host's `git` (shallow, no tags, no
submodules) into `$LABBY_HOME/skill-sources/<name>/` and serves every
directory under `path` that holds a `SKILL.md`, with the same loader, limits,
and publication as `$LABBY_HOME/skills`. A new commit is published without a
restart and reaches clients as `notifications/resources/list_changed`; skills
removed upstream disappear. Skills from git sources share the `skill://labby/`
namespace: a skill in `$LABBY_HOME/skills` wins a name collision, then
sources in the order they are listed.

Credentials come from the host's git setup, such as a credential helper or SSH
agent; never put a token in `url`. Git never prompts, runs no hooks, and may not
use the `ext::` remote helper. A failed fetch logs a warning and keeps the last
fetched commit live, and a restart serves the cached commit before the first
fetch, so a git host outage never removes skills. Saved edits to
`[[skills.sources]]` apply without a restart: added sources start syncing and
removed ones stop being served and lose their cache.

Admins can also manage sources through the `skill_sources` service (MCP tool,
`POST /v1/skill_sources`): `skill_sources.list` reports each source's commit,
skills, and last sync result; `skill_sources.sync` fetches now;
`skill_sources.add` and `skill_sources.remove` edit `config.toml` in place.

## Notification settings

Settings → Notifications exposes environment-backed fields for the Depot
failure monitor, local inbox retention, and optional Apprise delivery. There
is no `[notifications]` TOML section. Changes use the shared settings validation
and stale-write checks and are marked restart-required. Secret Apprise keys
are write-only; settings reads return configured/opaque fingerprint markers.
See [Environment](ENV.md#operator-notifications) for the exact fields and
[Operations](../OPERATIONS.md#operator-notifications) for the implemented feed
and its legacy Depot configuration requirement.

## Phoenix Assistant

Phoenix is disabled by default. Its default `provider = "codex_app_server"`
requires absolute `command`, `codex_home`, and `workspace_root` paths when
enabled. Those paths resolve in
the Labby runtime environment and must point to the Codex executable, its
isolated account/configuration directory, and a container-owned workspace.
Phoenix starts Codex through `codex app-server --stdio`, performs the versioned
initialize handshake, and uses `thread/start` followed by
`turn/start`. It forces `approvalPolicy = "never"` and `sandbox = "read-only"`;
App Server requests that need interactive approval are rejected instead of
being forwarded to the browser.

The HTTP surface is `POST /v1/phoenix`. It requires a verified Labby identity,
uses the browser session CSRF token for session and turn mutations, and maps
opaque Phoenix session IDs to Codex thread IDs on the server. Codex paths,
credentials, and thread IDs are never returned to the browser. Each Codex
session owns a persistent App Server child. The opaque browser-to-thread
mapping and session state are process scoped and reset when Labby restarts;
the current adapter does not restore them through `thread/resume`.

Provision the Codex binary and authenticate the isolated `codex_home` inside
the Incus container before setting `enabled = true`. Do not point this section
at a mounted developer home or a remote App Server. The annotated example in
[../../.config/config.example.toml](../../.config/config.example.toml) uses the
Codex binary and home already provisioned by the supported Incus image.

The alternative `provider = "openai_compatible"` uses the operator-configured
`LABBY_PHOENIX_OPENAI_BASE_URL` and optional secret
`LABBY_PHOENIX_OPENAI_API_KEY`. It does not require Codex launch paths.
`model` is an optional bounded identifier shared by the provider selection.
The App Server process and sandbox behavior above applies to the Codex provider.

## Depot Discovery Configuration

`[depot]` defines discovery preferences independently of acquisition sources.
`public_enabled` defaults to `true`; the built-in provider identity is `public`,
its display name is Public Depot, and its fixed endpoint is
`https://depot.dinglebear.ai`. Configuration resolution performs no network I/O.

For authenticated access to a self-hosted catalog while retaining the built-in
`public` identity, configure a trusted read binding and a matching exact acquisition
connection. This is host configuration; the provider API cannot create or edit it.

```toml
[depot]
read_project_id = "catalog-project"
public_enabled = true

[depot.public_read_binding]
endpoint = "http://127.0.0.1:4101/"
bearer_token_env = "LABBY_DEPOT_CATALOG_READ_TOKEN"
deployment_id = "catalog-depot"

[[artifacts.sources]]
id = "public"
kind = "depot"
endpoint = "https://catalog.example/api/artifacts/exact"
control_plane_url = "https://catalog.example"
bearer_token_env = "LABBY_DEPOT_CATALOG_READ_TOKEN"
```

The required project must already exist. Browser discovery and details require a
verified authenticated member with `AssetDiscover`; revocation also invalidates
cached continuations. The internal endpoint accepts only an explicit loopback
HTTP origin, and the protected credential must exist at startup. Invalid bindings
fail closed. There is no anonymous fallback, duplicate catalog entry, or browser
credential exposure. `public_enabled` still controls whether this provider participates.
Without `public_read_binding`, Public Depot retains its existing anonymous behavior.
External Depot anonymous publication policy is unchanged.

The `public` acquisition source must use Depot's exact endpoint and the same
credential reference. Before and after acquisition, Labby checks that its internal
and public HTTPS routes have the configured deployment ID and matching deployment
and authority epochs. A missing connection, mismatched catalog, or changed authority
fails the import. Acquisition retains exact Artifact/revision validation and its
separate `AssetUse` permission; discovery access alone does not grant import or publish.
Protected catalog imports must target the configured `read_project_id`. Labby checks
`AssetUse` in that project before fetching any bytes, after acquisition, and at the
existing import commit boundary. This also applies to every item in a batch; an
unrelated destination project cannot authorize use of the protected catalog bearer.
Binding and credential changes replace discovery runtimes and invalidate old cursors;
restart the gateway to apply host acquisition configuration or credentials.

Named providers use `[[depot.providers]]` with `id`, `name`, `endpoint`,
`enabled`, and `auth_mode` (`anonymous` or `bearer`). Bearer providers reference
a server-held `LABBY_DEPOT_*_TOKEN` key through `bearer_token_env`; secret values
do not belong in TOML. HTTPS endpoints cannot contain credentials, queries, or
fragments. Enabling a provider represents instance-shared read access, not
acquisition or upstream mutation authority.

For a gateway whose Depot services run on the same host, use host-owned local
providers instead of weakening HTTPS or private-address policy:

```toml
[depot]
read_project_id = "team-project"
public_enabled = false

[[depot.local_providers]]
id = "team-local"
name = "Team Library"
endpoint = "http://127.0.0.1:4100/"
bearer_token_env = "LABBY_DEPOT_TEAM_READ_TOKEN"
```

`read_project_id` selects one project for browser catalog reads, including
cached discovery continuations; it is not selected by browser input. Every
active member of that project, including Viewers, may read its catalog. Local
providers require this explicit nonempty project binding and a nonempty,
server-held **read-only** bearer token. Missing credentials or invalid local
bindings prevent server startup. The host operator must provision the token's
read-only authority in Depot; Labby never broadens it.

Local entries accept only `id`, `name`, `endpoint`, and `bearer_token_env`, and
are always enabled while configured. Endpoints must be exactly HTTP with
literal `127.0.0.1` or `[::1]`, an explicit nonzero decimal port, and no path
other than an optional `/`. Hostnames, alternate IP encodings, credentials,
queries and fragments are rejected before URL normalization. This transport
uses direct literal sockets without DNS, proxy discovery, redirects or public
fallback, and retains the ordinary bounded HTTP response parser and deadlines.

Local provider IDs and token references are reserved against browser edits,
probes, replacement and removal. Status reports their actual local endpoints
and `hostManaged: true`; tokens and token-reference names are not exposed.
Changing a local provider's project, endpoint or credential replaces its
immutable runtime and invalidates prior continuations. Configure at most 14
local providers, reserving the Public and possible legacy slots within the
overall limit of 16. Local and browser-editable entries cannot share IDs or
credential references. Other providers still require HTTPS and the existing
SSRF policy.

Browser uploads have a separate, explicit server-owned target:

```toml
[depot.publish]
route_id = "team-publish"
project_id = "team-project"
```

There is no default publish target. The named protected route must be enabled,
bound to that project and its currently assigned loadout, and expose Depot
publishing. The browser cannot choose a different project or route. Every
active project membership (including Viewer) may upload a new artifact through
the narrow `ArtifactPublish` permission. This does not grant Viewer execution,
project management, deletion, or owner-link authority. Existing Google session
admission and the durable membership are revalidated before each upload/ingest
operation. Owner-link approval remains a separate, administrator-only setup
flow; already linked members do not need owner approval to publish.

There are at most 16 provider slots including Public and legacy configuration.
IDs are lowercase ASCII slugs of 1–64 bytes; `public`, `all`, and `legacy` are
reserved. Names contain 1–128 Unicode characters. Invalid entries and every
entry with a duplicate ID are quarantined without preventing healthy siblings
from resolving. Diagnostics expose bounded indices and error kinds, not raw
values. Raw entries and unknown nested fields remain in the disk model for
targeted editing. Malformed TOML remains a whole-file configuration error.
Tombstones permanently reserve removed IDs, with a maximum of 4096 records.

Legacy normalization keeps Public separate. A legacy URL with no explicit
enable flag is enabled, but requires its bearer credential; it never becomes
anonymous because a token is absent. Explicit disable preserves a disabled
entry. A token or enable flag without a URL is invalid. `legacy_migrated` or a
`legacy` tombstone suppresses legacy normalization to prevent resurrection.

The server captures discovery credentials after effective configuration and
environment precedence are resolved. Provider status is local; qualification
is lazy and never gates readiness. Authentication and incompatible-contract
failures require an explicit probe or a configuration change before retry.
Transient failures use a cooldown of at most 30 seconds.

Host administrators may configure `[depot.private_hosts]` with exact hostname
keys and arrays of private IP address strings. Grants are bounded to 16 hosts
and 32 addresses per host and cannot permit loopback, link-local, metadata, or
mapped IPv6 addresses. TLS hostname verification still applies. This policy is
host-file configuration; browser provider edits cannot change it.

Every `[[artifacts.sources]]` entry is admitted once at startup under one
shared rule for both the exact-acquisition path (`artifacts.import`) and the
control-plane path (`artifacts.list`, curated operations, uploads). A source's
`pinned_addresses` must be authorized for its `endpoint` host and, when it
names a `control_plane_url`, for that host too; a private pin needs the exact
`[depot.private_hosts]` grant for each host it is used with. A source other
than `public` may not authenticate with the Public Depot read credential: the
check compares the variable names and, when both variables are set, the
resolved values by digest, so the same token under a second name is refused
too. A source that fails any check is disabled on both paths and logged once
with the reason; credential values are never logged.

## Inbound OAuth configuration

For Authelia inbound OAuth, `[auth]` may contain the non-secret provider,
issuer, client ID, exact private trust origin, and private-CA path shown in
`.config/config.example.toml`. Keep `LABBY_AUTHELIA_CLIENT_SECRET` in the
service-owned `.env` or secret manager. Environment values override TOML as a
complete provider selection. All Labby processes sharing `auth.db` must use the
same effective provider configuration and be restarted together when it
changes; generation fencing rejects stale callback and token work. See
[HTTP Auth Modes](./OAUTH.md#authelia-open-beta) for rollout, rollback,
offboarding, and compromise procedures.


For the Linear inbound OAuth provider, `[auth]` accepts `provider = "linear"`,
`linear_client_id`, and `linear_workspace_id`. If configured by environment, use
`LABBY_AUTH_PROVIDER`, `LABBY_LINEAR_CLIENT_ID` and
`LABBY_LINEAR_WORKSPACE_ID`. See [Linear sign-in](OAUTH.md#linear) for access
requirements and safe rollout. This is separate from upstream tool access.

For any other OpenID Connect login, `[auth]` accepts `provider = "oidc"`,
`oidc_issuer_url` and `oidc_client_id`, or `LABBY_AUTH_PROVIDER`,
`LABBY_OIDC_ISSUER_URL` and `LABBY_OIDC_CLIENT_ID` in the environment. See
[OpenID Connect login](OAUTH.md#openid-connect-login) for who gets in, and
[changing the login](OAUTH.md#changing-the-login) before switching a gateway
that people already use.

## Durable Depot Skill Imports

Local Artifact persistence flushes file contents before atomic publication.
On Unix it also synchronizes the containing directories. Windows validates
those directories and rejects reparse points, but this path does not provide
the equivalent Unix directory-entry crash-durability guarantee. Transaction
journals and recovery checks remain active on both platforms.

`proxy_skills` is live MCP catalog federation; it does not install anything.
To make a Depot Skill survive a Depot outage or Labby restart, configure an
exact acquisition source and call `artifacts.import`, followed by the
separate `artifacts.activate` mutation.

```toml
[[artifacts.sources]]
id = "unraid-team-depot"
kind = "depot"
endpoint = "https://depot.example.invalid/artifacts/acquire"
pinned_addresses = ["203.0.113.10", "2001:db8::10"]
bearer_token_env = "UNRAID_TEAM_DEPOT_TOKEN"
```

The `id` must exactly match Depot's configured Artifact source identity. The
endpoint and IP addresses are operator configuration, not request parameters.
Resolve the deployed hostname immediately before configuration and include its
accepted public A/AAAA addresses; Labby pins the connection to those addresses
and rejects redirects, private peers, DNS rebinding, cross-origin component
URLs, digest mismatches, and oversized responses. Put the bearer value in
`$LABBY_HOME/.env`:

```sh
UNRAID_TEAM_DEPOT_TOKEN=replace-with-the-worker-machine-token
```

With a Labby OAuth or configured static bearer identity, call `artifacts.list`
to obtain its current `library_version`. Then submit the immutable Depot Artifact
and `sha256:` revision through `POST /v1/artifacts`, including both required request
headers:

```sh
curl --request POST https://labby.example.invalid/v1/artifacts \
  --header "Authorization: Bearer $LABBY_CLIENT_TOKEN" \
  --header "X-Labby-Project-Id: $LABBY_PROJECT_ID" \
  --header "Content-Type: application/json" \
  --data @import-request.json
```

`LABBY_PROJECT_ID` must name a project that the inbound caller is authorized to
access. The bearer above is the inbound caller credential, not
`UNRAID_TEAM_DEPOT_TOKEN`; the latter remains server-held and is used only for
Labby-to-Depot acquisition. A project product credential is bound to its
configured protected MCP resource and therefore must invoke the same
`artifacts.import` tool through that protected MCP route, not through the
generic `/v1/artifacts` endpoint.

The ProductCredential route must expose the skills service through its bound
loadout:

```toml
[[loadouts]]
name = "team-skills"
upstreams = []
services = ["skills"]
expose_skills = true

[[protected_mcp_routes]]
name = "team-skills"
enabled = true
public_host = "labby.example.invalid"
public_path = "/mcp/team-skills"
scopes = ["lab"]

[protected_mcp_routes.target]
kind = "gateway_subset"
project_id = "replace-with-project-id"
loadout = "team-skills"
```

The ProductCredential resource and audience must exactly match this route's
public URL (`https://labby.example.invalid/mcp/team-skills`).
The `lab:read` scope is sufficient for listing and reading Skills, but imports,
activation, and other mutations require `lab` or `lab:admin`.

`import-request.json` contains:

```json
{
  "action": "artifacts.import",
  "params": {
    "source": {
      "kind": "depot",
      "connection_id": "unraid-team-depot",
      "artifact_id": "art_skill_team_example",
      "revision_id": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    },
    "expected_library_version": 0,
    "idempotency_key": "depot-import-art_skill_team_example-v1"
  }
}
```

The import receipt identifies the locally persisted revision but leaves it
inactive. Use the returned library version as `expected_library_version` in an
explicit `artifacts.activate` request. Reuse the same idempotency key when
reconciling an uncertain response; do not mint a new key until the prior result
is known.

### Trusted forwarded authority

Protected-route selection uses the request's `Host` header by default and
ignores `X-Forwarded-Host`. A deployment whose reverse proxy cannot preserve
the public `Host` may set:

```toml
[api]
trust_forwarded_headers = true
```

This setting makes `X-Forwarded-Host` authoritative for protected-route and
route-metadata selection. For the public browser WebSocket only, it also makes
the first (left-most) `X-Forwarded-For` address authoritative for per-client pre-auth and
pairing admission buckets; other client-IP attribution is unchanged, and
`X-Forwarded-Proto` is not trusted. Enable it only when direct access to Labby's
listener is blocked and every trusted proxy sanitizes the forwarding headers it
passes to Labby. In particular, the first `X-Forwarded-For` address must be proxy
controlled and `X-Forwarded-Host` must be overwritten rather than preserving
an untrusted inbound value. Otherwise a client can choose the virtual
protected resource by supplying that header. Prefer preserving the original
`Host` and leaving this setting at its secure default of `false`.

Gateway-subset protected routes may set `target.project_id` to bind the route
to one access-control Project. The value is opaque authorization context, not a
display name. CLI updates preserve an existing binding when `--project-id` is
omitted and remove it only when `--clear-project-id` is explicit.

## Gateway Upstreams

For daemon-backed CLI operations, `labby context add production --server
https://labby.example.com --use` saves a non-secret destination under `[cli]`.
Contexts can also retain a Team ID; they do not contain credentials or grant
Team authority. Invocation `--server` or `--context` wins over environment
targets, which win over `cli.current_context`. Explicit arguments and contexts
use their destination-bound saved OAuth session and do not borrow an ambient
static token. Host-local commands reject explicit remote selectors. See
[remote CLI usage](ENV.md#remote-gateway-cli-usage) for environment pairing.

An upstream is HTTP, WebSocket, stdio, or a Unix-domain socket. HTTP credentials reference
environment variable names; secret values never belong in TOML. Stdio commands
pass through the spawn guard unless the operator explicitly extends or disables
it. A Unix-socket upstream requires `transport = "unix_socket"`, a `socket_path`
(absolute, or a Linux abstract `@name`), and an HTTP(S) `url` supplying the
request path and `Host` authority; a custom `Authorization` header is rejected so
credentials stay in `bearer_token_env` or `[upstream.oauth]`. For separate HTTP
service credentials, `[upstream.headers_env]` maps header names to environment
variable names; see [environment-backed headers](../services/UPSTREAM.md#environment-backed-http-headers).
A link to another Labby needs `agent_host_url` when its `url` path neither ends in
`/mcp` nor is under `/mcp/`, as for a protected route behind a proxy prefix; see [Linked Labbys](../services/AGENT_HOST.md#linked-labbys).
Stdio secrets such as API keys use `[upstream.secret_env]`, which maps child
variable names to credential-file keys. `labby server add|set --env NAME` reads
each value from standard input and stores it in `$LABBY_HOME/.env`; see
[secret stdio environment values](../services/UPSTREAM.md#secret-stdio-environment-values).

Use `labby server add`, `labby server set`, `labby server remove`, and
`labby gateway reload` rather than editing active gateway state concurrently
by hand.

To recover disconnected upstream MCP servers automatically, enable the
long-lived reconnect cycle:

```toml
[gateway]
auto_reconnect = true
```

Labby probes each enabled non-OAuth upstream every 30 seconds, backs off after
failures, and replaces stale stdio, HTTP, WebSocket, or Unix-socket transports
when they recover. Failed upstreams remain visible through gateway status as
unhealthy/degraded entries with sanitized `last_error`; they do not remove tools
from healthy peers. The default is `false`; ephemeral connection tests never
start recovery tasks.

### Upstream OAuth (authorization_code + PKCE)

OAuth upstreams use the encrypted credential store and the shared gateway
subject. The upstream remains an HTTP MCP endpoint; Labby's stdio mode is the
downstream transport to the MCP client.

```toml
[[upstream]]
name = "example"
transport = "http"
url = "https://mcp.example.com/mcp"

[upstream.oauth]
mode = "authorization_code_pkce"
# Optional exact endpoint origins when a provider splits OAuth endpoints.
# additional_endpoint_origins = ["https://www.figma.com"]

[upstream.oauth.registration]
strategy = "dynamic"
```

`additional_endpoint_origins` is a per-upstream allowlist for OAuth metadata
endpoints whose origin differs from the authorization-server issuer. Labby
accepts HTTPS origins, plus loopback HTTP origins for local development; paths,
credentials, query strings, and fragments are rejected. Keep this list limited
to the provider origins you expect.

For `labby mcp`, configure `LABBY_OAUTH_ENCRYPTION_KEY` in `~/.labby/.env`.
The first request that needs the upstream opens the browser and completes the
provider callback on a listener bound only to `127.0.0.1`. Set
`LABBY_STDIO_OAUTH_CALLBACK_PORT` only when the provider requires a fixed
loopback port; `0` (the default) uses an ephemeral port. Do not put OAuth
tokens, authorization codes, or client secrets in TOML.

For `labby auth login`, servers advertising Labby's native authorization polling
extension and dynamic client registration receive the browser callback on the
server. The CLI polls that server over HTTPS for up to five minutes, then exchanges
the authorization code using PKCE and stores the resulting grant in its existing
encrypted session store. Open the displayed URL on any workstation; no SSH tunnel
or callback URL paste is needed. Explicit `--client-id` or
`--client-metadata-url` registrations retain their registered callback behavior.

For other providers, native OAuth prints the authorization URL to stderr if the
browser launcher is unavailable or fails, and waits up to five minutes for you to
open it manually. When the CLI runs over SSH and the browser
runs on your workstation, forward the displayed callback port from that
workstation to the CLI host before opening the URL. For example, for callback
port `37811`, run `ssh -N -L 37811:127.0.0.1:37811 <ssh-host>` in another local
terminal. Keep both the SSH tunnel and the login command running until the
callback completes. The callback listener remains bound only to loopback.

`labby auth login` uses the shared CLI colors for the browser notice, link,
and SSH command. Use `--color plain` to disable styling or `--color color` to
force it; `--json` keeps the instructions unstyled on stderr. Automatic styling
follows stderr's terminal state independently of stdout redirection. Native
stdio OAuth uses the same explicit CLI policy. Routine OAuth console events and browser-launch error details are available with `-v`
(`-vv` enables trace diagnostics).

### Unattended upstream OAuth

Use client credentials when the upstream grants access to an application rather
than a person. This mode uses the existing authenticated caller selection and
encrypted credential store. It does not permit anonymous calls or open a browser.
Keep the client secret in the named server environment variable.

```toml
[[upstream]]
name = "automation"
url = "https://mcp.example.com/mcp"

[upstream.oauth]
scopes = ["read"]

[upstream.oauth.mode.client_credentials]
authentication = "client_secret"

[upstream.oauth.registration]
strategy = "preregistered"
client_id = "automation-client"
client_secret_env = "EXAMPLE_MCP_CLIENT_SECRET"
```

For `private_key_jwt`, replace the mode table with:

```toml
[upstream.oauth.mode.client_credentials.authentication.private_key_jwt]
signing_key_env = "EXAMPLE_MCP_SIGNING_KEY"
algorithm = "RS256"
# Optional: use the audience identifier required by your authorization server.
# token_endpoint_audience = "https://idp.example.com/oauth/token"
```

When omitted, the signed assertion audience is the discovered authorization-server
issuer. An explicit
`token_endpoint_audience` can also be an opaque identifier such as a URN. It must
be nonempty and contain no leading/trailing whitespace or control characters.
Changing it invalidates the cached grant binding.

The environment variable holds the PEM private key. Configure the corresponding
public key with the authorization server. Supported algorithms are `RS256`,
`RS384`, `RS512`, `ES256`, and `ES384`. Signed JWT authentication does not use
`client_secret_env`.

Client-credentials tokens renew with another client-credentials grant, even when
no refresh token is issued. Unattended token responses must include a positive
`expires_in`. Credentials remain bound to the upstream, caller,
client registration, mode, and requested scopes. Changing the grant configuration
must not reuse an incompatible stored token.
Clearing a cached token does not revoke the application credentials. The next
authenticated call can request another token. Disable the upstream to stop
automatic grants.

### Enterprise upstream token exchange

Use enterprise exchange only with an approved identity provider and registered
clients at both token endpoints. Labby uses rmcp's ID-JAG exchange to obtain a
resource-bound upstream access token. The subject token comes from the configured
server environment reference; downstream callers cannot supply a replacement.

```toml
[[upstream]]
name = "enterprise"
url = "https://mcp.example.com/mcp"

[upstream.oauth]
scopes = ["read"]

[upstream.oauth.mode.enterprise_managed]
resource_authentication = "client_secret_basic"

[upstream.oauth.mode.enterprise_managed.identity_provider]
issuer = "https://identity.example.com"
token_endpoint = "https://identity.example.com/token"
client_id = "labby-identity-client"
client_secret_env = "EXAMPLE_IDP_CLIENT_SECRET"
authentication = "client_secret_basic"

[upstream.oauth.mode.enterprise_managed.subject_token]
token_env = "EXAMPLE_IDP_SUBJECT_TOKEN"
kind = "id_token"

[upstream.oauth.registration]
strategy = "preregistered"
client_id = "labby-resource-client"
client_secret_env = "EXAMPLE_RESOURCE_CLIENT_SECRET"
```

`kind` accepts `id_token` or `refresh_token`. The operator owns the supplied
subject token's freshness and renewal. An ID-token failure does not silently
switch to a refresh token. Both endpoints use Labby's existing OAuth egress,
redirect, response-size, and timeout checks. Declared endpoint origins do not
bypass those checks.

The pinned SDK currently requires discovered authorization-server metadata to
include `authorization_endpoint`, including for unattended modes. A token-only
metadata document without that field is not supported.

### Additional upstream permissions

For interactive PKCE upstreams, a valid `403 insufficient_scope` challenge can
record the permissions required for that caller. Status returns
`scope_upgrade_required` and `required_scopes`. Use the existing OAuth authorize
or start action to open the consent URL, then retry the original operation after
the callback succeeds. Labby does not replay the failed operation automatically.

Only permissions from the validated challenge, existing grant, and configured
scopes are requested. Authorization-server scope catalogs do not expand the
request. Pending challenges and consent attempts have bounded lifetimes and
counts; one caller's challenge does not change another caller's authorization.

## Direct Stdio Proxy

`labby config proxy set` writes all ten non-secret `[proxy]` keys to
`$LABBY_HOME/config.toml`. Bearer material is stored separately in
`$LABBY_HOME/.env` under the configured `proxy.bearer_token_env` key. The
default key is `LABBY_PROXY_BEARER_TOKEN`; it is separate from the daemon
administrator token.

There are no implicit `LABBY_PROXY_EXPOSURE`, `LABBY_PROXY_AUTH`, path, port,
range, scopes, inheritance, or shutdown environment aliases. Those preferences
come from one-run CLI options where offered, then TOML, then defaults. Proxy
environment controls and the complete table are documented in the
[stdio MCP proxy guide](../guides/STDIO_MCP_PROXY.md).

## Authentication

`LABBY_AUTH_MODE` selects bearer or OAuth behavior. OAuth deployments also
require a canonical public URL, exactly one complete identity
provider configuration, the configured administrator identity, and the
signing/encryption material described in
[OAUTH.md](./OAUTH.md) and the generated environment reference.

The web-auth bypass is development-only. Do not enable it on a publicly reachable
host or use it as a substitute for reverse-proxy authentication.

## File Stash

On Linux, `[file_stash]` configures the principal-scoped File Stash.
`root` defaults to `$LABBY_HOME/file-stash`; keeping it beneath `LABBY_HOME`
allows `labby state export` to include its metadata and blobs. An explicitly
configured external root is supported at runtime but state export rejects it so
an operator cannot accidentally create an incomplete backup.

The remaining keys are bounded resource controls: `max_file_bytes`,
`principal_quota_bytes`, `instance_quota_bytes`,
`max_live_files_per_principal`, `max_live_files_per_instance`, `page_size`, `max_query_bytes`,
`max_header_bytes`, `grant_recipients_page_size`, `max_mcp_read_bytes`,
`queue_capacity`, `database_deadline_ms`, upload/download/MCP concurrency
limits, upload and download idle/total deadlines, pending-upload TTL, and janitor batch/backoff/interval
limits. Defaults and accepted maxima are defined in
[the File Stash service contract](../services/STASH.md). Invalid or internally
inconsistent values fail configuration validation; there are no environment
aliases for these settings.

## Removed Configuration

Current Labby does not accept MCP Registry browser settings, ACP providers or
sessions, Marketplace sources, Fleet/node roles, Deploy-product policies, or
the retired Agent Artifact Manager's Stash workspace configuration. The newly
approved File Stash contract has distinct configuration and does not revive that
schema. Historical schemas are preserved under
[../archive/retired-labby](../archive/retired-labby/) and must not be
reintroduced as compatibility aliases.
