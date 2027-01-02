---
title: "Runtime Configuration"
created: "2026-07-30"
updated: "2026-12-28"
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

The root may live wherever the host keeps persistent data, including `/root`,
`/var/lib`, `/opt`, `/srv`, `/data`, `/config`, and `/mnt`. It must belong to
the user that runs Labby and must not be writable by group or others, and the
root itself must not be a symbolic link. System directories (`/etc`, `/usr`,
`/bin`, `/sbin`, `/lib`, `/lib64`, `/boot`, `/dev`, `/proc`, `/sys`, `/run`)
are refused after links are resolved. So are `/`, `/home`, `/var/home`, `/var`, `/opt`, `/srv`,
`/mnt`, and `/media` themselves, and `/var/lib`, `/var/cache`, `/var/log`, and
`/var/spool`, because the whole system shares them; use a private directory below. `labby serve` then exits with an error that names the
path and the reason, and `labby setup check` reports the same reason under
`lab_home`. This choice applies only to Labby's own state. Artifact exports
still refuse the shared roots above as destinations.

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

Tracing starts before dotenv loading, so set `LABBY_LOG`, `LABBY_LOG_FORMAT` and
`LABBY_LOG_COLOR` in the process environment or use `[log]` in `config.toml`.
`LABBY_LOG_DIR` also works from the selected `.env`. A blank `LABBY_LOG_DIR`
counts as not set.

Keep secrets, tokens, passwords, OAuth client secrets, and upstream credential
values in `$LABBY_HOME/.env` (normally `~/.labby/.env`). Gateway credential
mutations write beside the selected `config.toml`; they never independently
fall back to another home. Keep product preferences in TOML. The annotated
example in [../../.config/config.example.toml](../../.config/config.example.toml)
is the canonical hand-written configuration sample. Generated environment
metadata lives in [../generated/env-reference.md](../generated/env-reference.md).
The code-owned proxy key inventory lives in
[../generated/proxy-config-reference.md](../generated/proxy-config-reference.md).

`config.toml` and `.env` must be files, not symbolic links: Labby replaces them
when it saves, and refuses a linked `config.toml`. `labby serve` and `labby mcp`
then start on the last good copy, if there is one. Have a dotfile manager copy
the files instead of linking them.

Persisted TOML uses `config_version = 1`. Legacy files without the key migrate
to version 1 on their next supported mutation. A future/unsupported version
fails closed at startup, on every gateway reload and on every gateway change,
with an error that names it. Unknown keys inside most Labby-owned sections are
errors with the offending field path. Sections that tolerate them, such as
`[gateway]` and `[[upstream]]`, log one warning per ignored key at startup and on every gateway
reload. A top-level setting such as `upstream_request_timeout_ms` written below a
`[table]` header belongs to that table, so its warning says to move it above the
first header. Unknown top-level scalar keys (for example `mcpp = 1` or
`config_verzion = 1`) are also errors. Foreign extensions must be explicitly
namespaced as TOML tables (for example `[vendor.example]`); those sections
remain accepted and are preserved by supported gateway/settings mutations.
`labby config check` lists the same ignored keys under `warnings`, and
`setup check` and Doctor report each one as a non-fatal `config_key_ignored`
problem.

The same warnings report retired sections left in an upgraded config:
`[dev_containers]`, `[phoenix]`, `[tailcat]`, `[workspace]`,
`[[virtual_servers]]`, and `[[quarantined_virtual_servers]]`. Labby leaves them
in the file. An empty `virtual_servers = []` or
`quarantined_virtual_servers = []`, which older releases wrote by themselves,
is not reported. A `[[virtual_servers]]` entry that hid a built-in service is an
error, not a warning; see [Supported Sections](#supported-sections).

A `config_version` above the one this Labby reads fails with
`config_version 2 was written by a newer Labby; this version reads 1`, ahead of
any error about settings that newer version added. Run that newer Labby, or
restore a `config.toml` this version wrote.

A value of the wrong type, a missing required field or an unknown enum value
fails with the dotted key, its line and column, and the expected type, for
example ``key `mcp.port` (line 2, column 8): wrong type, expected u16``.
No command, log line or API answer repeats the rejected value or the text around
it, because `config.toml` can hold secrets. A `.env` line that does not parse is
reported the same way, by file, line and key. Range checks, such as `upstream_request_timeout_ms` in
`1..=300000` and `upstream_relay_timeout_ms` in `1..=1800000`, run at startup
and on every gateway reload. A bad value stops most commands. A reload that
finds one, from `gateway.reload` or `SIGUSR1`, fails with the key and the file,
and the running gateway keeps its previous configuration.

`labby serve` and `labby mcp` copy `config.toml` to `config.toml.last-good`,
with the same private permissions, once they accepted it: at startup after the
gateway validated it, and after every successful reload, whether a file save,
`SIGUSR1`, `gateway.reload` or a gateway mutation started it. A start that fails
leaves the copy alone. If `config.toml` is invalid when either one starts, it
starts on that copy instead, prints a warning to stderr and logs one with the
error. That includes a file that loads but that the gateway refuses, such as an
upstream command outside the allowed list. `config.toml` is left as it is until
you fix it. Other commands, such as `labby doctor` and `labby config check`,
still report the broken file.

A blank `config.toml` beside a `config.toml.last-good` with content counts as a
failed save, for example on a full disk. It is invalid like any broken file: the
running gateway keeps its servers, no command writes over it, and the copy stays.
To start from defaults on purpose, delete `config.toml` or leave a comment line
in it.

An enabled protected route or a Loadout that still lists a built-in service an
earlier release removed (`acp`, `acp_registry`, `agents`, `artifact_publish`,
`bundles`, `depot_publish`, `deploy`, `dev_containers`, `device`, `fs`, `jobs`,
`logs`, `marketplace`, `mcpregistry`, `projects`, `sources`, `tasks`,
`uploads`) keeps working for the rest of what it lists. The name matches nothing; serve logs a
warning at startup, and `config check`, `setup check` and Doctor report it. Any
other unknown service in an enabled route is still an error.

Gateway bearer-token mutations commit the selected `.env` key with their
configuration transaction and restore that key on failure, preserving unrelated
entries. They reconnect upstreams referencing the changed key. A manual
`gateway.reload` also reconnects bearer upstreams and observes changed
file-managed credentials. Sending the daemon `SIGUSR1` runs the same reload.
A key supplied by the external process environment
before startup dotenv loading remains authoritative until process restart;
gateway mutations do not overwrite that environment authority.

Settings mutations and gateway edits (adding, updating or removing a server,
Loadout, protected route or Code Mode setting) create a mode-`0600` recovery
copy, `config.toml.bak.<nanos>.<pid>.<counter>`, beside `config.toml` before
replacing it. Both share one retention: at most 10 copies, 30 days, and 64 MiB,
while always preserving the newest recovery point. An edit that starts from the
same text as the newest copy reuses that copy. Keep a hand-written original
that must outlive ten edits under another name, outside `config.toml.bak.*`. A
single `config.toml.bak` left by an earlier release is no longer written or
pruned.

A gateway edit writes only the values it changes. The file header (the leading
comments up to their last blank line), other comments, unset defaults and
unknown keys stay as written. A removed entry takes the comments that touch it,
above or below, with it; comments between blank lines stay. If a changed
section is spelled in a way Labby cannot edit in place, such as
`upstream = [{ ... }]`, or its entries change order, that section alone is
rewritten without its comments and unknown keys. If the running gateway cannot
apply an edit, Labby puts the previous text back, or, when something else saved
the file in the meantime, the previous gateway values only.

A removed server's settings stay in the numbered copies until retention drops
them. Delete those copies yourself if they hold a secret that must go at once.

A successful settings mutation can return `maintenance_warning` when the new
configuration was durably committed but backup pruning or directory synchronization failed;
do not retry the mutation as though it were unapplied. Verify the active file,
run `labby doctor system --json`, preserve the newest
`config.toml.bak.*`, then correct directory permissions/capacity and remove only
older verified copies. Restore by stopping Labby, copying the selected backup
over `config.toml` with mode `0600`, and restarting before running doctor again.

A Settings page in the web UI can hold both `config.toml` and `.env` settings.
Each editable field says which file it saves to. **Save changes** writes one
file at a time: with edits for both, it writes nothing and names the edits that
belong to each file. Put the edits for one file back, or press **Reset**, save,
and then change the others.

### Temporary files

Labby writes `config.toml`, its last-good and recovery copies, `.env` and the
gateway runtime state to a temporary file named `.labby-tmp-XXXXXX` beside the
target, then renames it into place. A process killed in between leaves that
file behind, with mode `0600`. The next `labby serve` or standalone `labby mcp`
that starts on the same `LABBY_HOME` removes it and logs how many it removed.

On Linux and macOS a writer holds a lock on its temporary file, so a write that
another Labby process has in progress is never touched. Where no lock can show
that the writer has ended, the file is kept until it is 24 hours old: on
Windows, for an empty file, and for leftovers of the signing key, the restore
journal, `codemode-catalog.json` and `execution-loadouts.json`. The cleanup
looks only at regular files directly in `LABBY_HOME` that belong to its owner,
and never follows a link.

Earlier versions named these files `.tmpXXXXXX`, which other programs use too.
Labby cannot tell whose they are, so it keeps them and logs a warning with
their number at startup. They can hold an old copy of `config.toml` or `.env`:
list them with `ls -la "$LABBY_HOME"/.tmp*` and delete the ones you do not need
while no older Labby version is running.

## Live reload

`labby serve` and `labby mcp` watch `config.toml` and the `.env` beside it.
Saving either one reloads the running daemon after a short quiet period, so
editors that write in several steps are applied once. A save that leaves both
files unchanged does nothing. `SIGUSR1` (`systemctl reload labby` for the host
service), `labby gateway reload` and `gateway.reload` remain available; set
`LABBY_CONFIG_WATCH=0` to turn the watcher off.
A `SIGUSR1` that arrives while `labby serve` is still starting does not stop
it; the reload runs once the listener is ready.

A file-save reload first validates the whole file exactly as startup does. If
any section is invalid, nothing is applied, the running configuration stays in
force, and the warning names the key and line without its value. A valid file
then reconciles the gateway, reconnecting only the upstreams whose settings or
resolved credentials changed. Every reload, `SIGUSR1` and `gateway.reload`
included, also refuses a `.env` that does not parse, so that one missing quote
cannot drop the servers whose credentials follow it. Without a `config.toml`, a
saved `.env` still reloads. Deleting the file while Labby runs applies nothing, so its servers stay.

| Applies on reload | Needs a restart |
| --- | --- |
| `[[upstream]]`, pending and tombstoned imports | `[mcp]` other than `[mcp.extensions]`, `[api]`, `[web]`, `[auth]`, `[admin]`, `[oauth]` |
| `upstream_request_timeout_ms`, `upstream_relay_timeout_ms` | `[public_urls]`, `[proxy]` |
| `[code_mode]`, `[mcp_apps]`; `[mcp.extensions]` when the file watcher reloads | `[log]` other than `filter` |
| `[gateway]`, including  `upstream_max_response_bytes`, `upstream_max_tools`, `upstream_stderr_level` and `upstream_discovery_concurrency` | Credentials overridden by the external process environment |
| Loadouts and protected routes not bound to a gateway subset | `[[openapi.specs]]`, `[artifacts]`, `gateway_import_mode` |
| `[log].filter`, unless `LABBY_LOG` or `--log` set the filter | Gateway-subset protected routes and the loadouts they mount |
| Upstream credentials in `.env` | `.env`: `LABBY_MCP_HTTP_*` (with `LABBY_MCP_HTTP_TOKEN`), `LABBY_PUBLIC_URL`, `LABBY_MCP_GATEWAY_URL`, `LABBY_MCP_TRANSPORT`, `LABBY_MCP_UNIX_*`, `LABBY_MCP_ALLOWED_HOSTS`, `LABBY_CORS_ORIGINS`, `LABBY_HOST_VALIDATION_DISABLED`, `LABBY_WEB_*`, `LABBY_MCP_NO_BUNDLED_SKILLS` |
| | `.env`: `LABBY_AUTH_*`, `LABBY_AUTHELIA_*`, `LABBY_GOOGLE_*`, `LABBY_OIDC_*`, `LABBY_MCP_TEAM_*`, `LABBY_LINEAR_CLIENT_ID`, `LABBY_LINEAR_WORKSPACE_ID`, `LABBY_LINEAR_MCP_UPSTREAM`, `LABBY_LINEAR_MCP_URL`, `LABBY_TOKEN_ENCRYPTION_KEY`, `LABBY_OAUTH_ENCRYPTION_KEY`, `LABBY_ADMIN_ENABLED` |
| | `.env`: `LABBY_LOG`, `LABBY_LOG_*`, `LABBY_CODE_MODE_*`, `LABBY_CONFIG_WATCH`, `LABBY_GATEWAY_USAGE_DISABLED`, `LABBY_GATEWAY_MCP_LIST_WARM_TIMEOUT_MS`, `LABBY_GW_UPSTREAM_MAX_IN_FLIGHT`, `LABBY_GW_UPSTREAM_STDERR`, `LABBY_MCP_CATALOG_*`, `LABBY_PROTECTED_MCP_CONNECT_TIMEOUT_SECS`, `LABBY_STDIO_OAUTH_CALLBACK_PORT`, `LABBY_STDIO_SANDBOX_*`, `LABBY_UPSTREAM_DISCOVERY_CONCURRENCY`, `LABBY_UPSTREAM_MAX_RESPONSE_BYTES`, `LABBY_UPSTREAM_MAX_TOOLS` |

### Large upstream tool catalogs

`[gateway].upstream_max_tools` defaults to 2048 tools per upstream,
with accepted values from 1 to 4096 for configured external upstreams.
Labby’s compiled-in service peers retain their default limit of 2048. Set it in `config.toml`:

```toml
[gateway]
upstream_max_tools = 3072
# Optional and independent: larger catalogs may also need a larger byte budget.
upstream_max_response_bytes = 20971520
```

`LABBY_UPSTREAM_MAX_TOOLS` takes precedence when set in the process
environment and is read once per process; an invalid value logs an error and
fails closed at one tool. Invalid TOML values are rejected on startup/reload.
Changing the TOML limit triggers the normal gateway pool rebuild. Discovery
still enforces its independent serialized-byte, per-page item, page count and
request deadline bounds. The default byte limit remains 10 MiB; increasing
the tool count alone cannot bypass it. The bounded routed fleet projection
has a separate maximum of 8192 tools, so the per-upstream limit is not applied
globally.

Labby can do that restart itself and takes the old values back if nobody gets in
with the new ones: see [Restart for changed settings](../design/SETTINGS_RESTART.md).

When a save changes a section that needs a restart, the daemon logs one warning
naming those sections, and repeats it only when that set changes. It does the
same for the `.env` settings above, by name and without their values: until the
restart the earlier value stays in force, so a replaced `LABBY_MCP_HTTP_TOKEN`
is still accepted and the new one is not. Stdio
upstreams pick up a new `upstream_stderr_level` when the reload restarts them.
Bearer, header and stdio `secret_env` credentials saved in `.env` reconnect
the upstreams that use them; a stdio child restarts with the new value. That includes the host service, whose unit also loads `.env` through
`EnvironmentFile=`: a key whose inherited value matches the file at startup
counts as file-managed, for credentials and for Settings alike. A key set to a different value in the process
environment is an external override and stays authoritative until restart.

## Supported Sections

- `[output]`: CLI rendering defaults.
- `[cli]`: non-secret named server/Team contexts and the selected context.
- `[log]`: tracing.
- Retired, accepted so that existing files load, and read by nothing:
  `[output].format`, `[local_logs]`, `[services]` and `[deploy]`. They are not in
  Settings. Remove them from the file when convenient.
- `[mcp]`: default transport (`stdio`, `http`, or `unix_socket`), HTTP/TCP bind
  host/port, Unix-socket path/mode/ownership and optional Linux peer-credential
  allowlists, allowed hosts, and the
  [files extension](../surfaces/MCP.md#files-extension-sep-3635) relay
  (`[mcp.files]`). `[mcp.extensions.<name>] enabled` turns an
  [optional extension](../surfaces/MCP.md#optional-extensions) on or off.
  **Settings → Surfaces → Allowed hosts** in the web UI edits
  `allowed_hosts`, one host per line or separated by commas.
- `[mcp.extensions.dpop]`: `enabled = true` turns on the experimental
  [tokens tied to the client](./OAUTH.md#tokens-tied-to-the-client-dpop) for
  clients that sign in to Labby, and
  [for Labby at connected servers](../services/UPSTREAM.md#tokens-tied-to-labby-dpop).
  Off by default.
- `[mcp.extensions.interceptors]` (experimental, off by default): connected
  servers that check, change or record calls. Applies without a restart. See
  [Interceptors](../services/INTERCEPTORS.md).
- `[mcp.extensions.labels]`: [tool and data labels](../surfaces/MCP.md#tool-and-data-labels-experimental).
  `enabled` (default `false`), and `irreversible`, `reversible` and `sensitive`,
  lists of `server::tool` with `*` for anything. An entry that names no server
  fails validation.
- `[proxy]`: foreground direct stdio-proxy exposure, auth, endpoint path,
  external port selection, bearer secret key name, OAuth scopes, explicit
  child-environment inheritance, and shutdown preference.
- `[api]`: CORS preferences and the explicit trusted-forwarded-authority opt-in.
  **Settings → Surfaces → CORS origins** edits `cors_origins` the same way.
  List each origin; `*` is ignored with a warning.
- `[web]`: exported asset location and development-only auth bypass.
- `[gateway]`: upstream recovery, stdio spawn guard, and extra allowed commands.
- `[code_mode]`: sandbox execution and result-envelope limits, plus
  `task_promotion` (default `true`) and `task_after_ms` (default `2000`,
  a nonnegative signed 64-bit integer in the stored configuration) for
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
- `[public_urls]`: canonical external URLs.
- `[[artifacts.sources]]`: server-owned exact Artifact acquisition
  connections used by durable Skill Library imports.
- `[[skills.sources]]`: git repositories whose skills Labby serves and keeps
  in sync. See [Git skill sources](#git-skill-sources).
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
- `[agent_host]` `name`: what your other Labbys call this one over the
  [relay](../services/AGENT_HOST.md#share-accounts-with-your-other-machines).
  Left out, it is the host's name. Read at start.
- A Labby that joined another one can take some of these settings from it. The
  other one's values are then written here, and changes to them here do not last:
  see [Share accounts with your other machines](../services/AGENT_HOST.md#share-accounts-with-your-other-machines).
- `[agent_host]` `acp_v2` (`true` by default): offer the agents above the
  draft ACP v2, and go on with version 1 for those that do not speak it (see
  [ACP v2](../services/AGENT_HOST.md#acp-v2)). Read at the same time. AHP clients
  can change it while Labby runs, which writes it here.
- `[agent_host]` `claude_skills` and `codex_skills` (`"search"` by default): how
  the chats that Labby starts [find its skills](../services/AGENT_HOST.md#how-chats-find-skills).
  `"search"` lists none and tells the agent to search them through Code Mode
  first, `"list"` has the agent list each one itself, and `"off"` does neither.
  Read at start.
- `[agent_host.<name>.sign_in]`: what clients sign in to for an added agent (see
  [Sign-in through a client](../services/AGENT_HOST.md#sign-in-through-a-client)).
  `resource` is the resource a token is for, and `env` the environment variable
  the agent reads the token from. Optional are `name`, `authorization_servers`,
  `scopes` and `required` (`true` by default). It holds no secret.
- `[agent_host]` `semantic_chat_search` (false by default): opt in to the
  Phoenix Web thread picker's topic search. Reuses
  `[code_mode.semantic_search]` `tei_url`. The browser must explicitly approve
  the disclosed embedding endpoint for each search. Applies after restart.
  See [Topic search](../services/AGENT_HOST.md#topic-search).
- `[agent_host]` `machine_login_owners` (empty by default): the owner ids that
  may run agents on the Claude and Codex logins of the user Labby runs as (see
  [This machine's own login](../services/AGENT_HOST.md#this-machines-own-login)).
  Read when accounts are first used, so a change needs a restart.
- `[agent_host]` `max_running_sessions` (100 by default),
  `max_new_sessions_per_minute` (60) and `idle_stop_minutes` (30): how many
  agents run at once, how many sessions may be created in a minute, and how long
  after its last activity an agent with no running turn and no client is stopped
  (see [Files and limits](../services/AGENT_HOST.md#files-and-limits)). Whole
  numbers from 1 up, for the whole host and not for each owner. The agents run
  inside Labby's service and share its `MemoryMax` and `TasksMax`, 4 GiB and
  1,000 in the stock unit. A Claude session takes about 200 to 350 MB, so 4 GiB
  fills up at about 10 of them, while Codex sessions with the same account and
  options share a process. Raise the unit's limits or lower
  `max_running_sessions` to fit the machine: when memory runs out, Linux
  stops a large program of an agent or a terminal before Labby. Read at the same time.

Top-level gateway timeouts, import mode, tombstones, and pending imports are
serialized alongside those sections.

Labby no longer has virtual servers. Leftover `[[virtual_servers]]` and
`[[quarantined_virtual_servers]]` entries are ignored and stay in the file. The
one exception is a `[[virtual_servers]]` entry that hid a built-in service, or
some of its surfaces or actions: Labby refuses to load the file until you delete
the entry, because ignoring it would expose what it hid.

## Git skill sources

Labby can serve skills straight from git repositories and keep them current:

```toml
[[skills.sources]]
name = "team"                                   # lowercase letters, digits, '-'
url = "https://github.com/acme/agent-skills.git"
ref = "main"          # optional; default: the remote's default branch
root = "plugins/kit"  # optional; use only this folder of the repository
path = "skills"       # optional; default: every folder that commonly holds skills
interval_secs = 300   # optional; default 300, minimum 30
expose_skills = ["review-*"]       # optional; default: every skill
expose_agents = ["review-kit:*"]   # optional; default: no subagent
disabled_skills = ["old-notes"]    # optional; skill folders that are turned off
only_skills = ["review-pr"]        # optional; use these and nothing else; default: every skill
```

`root` is for one plugin of a repository that holds many. Everything is looked
for inside it, and `path` starts there. Labby keeps up to 128 sources.

`expose_skills` picks the skills that clients list, and `expose_agents` the
[subagents](../services/SKILL_SOURCES.md#subagents) that chats started by Labby
get. An entry is a name, or `plugin:name`, in which `*` stands for any text. An
empty list picks nothing. Skills that are not picked are
[found through Code Mode](../services/SKILL_SOURCES.md#listed-or-found) and take
no name or room from one that is.

The daemon fetches each source with the host's `git` (shallow, no tags, no
submodules) into `$LABBY_HOME/skill-sources/<name>/` and serves its skills with
the same loader, limits, and publication as `$LABBY_HOME/skills`. With a `path`,
those are the directories directly under it that hold a `SKILL.md`. Without one,
Labby checks [every known place](../services/SKILL_SOURCES.md#where-skills-are-found)
and serves each skill it finds once. When a commit does not have the
configured `root` or `path`, the sync fails with that reason and the source stays
on its previous commit. A new commit is published without a
restart and reaches clients as `notifications/resources/list_changed`; skills
removed upstream disappear. Skills from git sources share the `skill://labby/`
namespace: a skill in `$LABBY_HOME/skills` wins a name collision, then
sources in the order they are listed. Folders found besides a repository's
`skills/` come after the main folders of every source.

The limits are shared and spent in the same order, so list the sources that
matter most first. A source that breaks a limit is refused whole, with the
reason in its status; it takes nothing from `$LABBY_HOME/skills`, active
Artifact Skills, or the sources listed before it. A folder found besides
`skills/` that breaks one is left out by itself. See
[Limits](../services/SKILL_SOURCES.md#limits).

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
`skill_sources.add`, `skill_sources.expose` and `skill_sources.remove` edit
`config.toml` in place.

## Phoenix Assistant

Phoenix runs on the [agent host](../services/AGENT_HOST.md) and has no
configuration section of its own. `[phoenix]` configured the retired Codex App
Server and OpenAI-compatible backends; a config file that still has the table
loads, and Labby ignores it with a [warning](#files-and-precedence).

## Artifact Sources

`[[artifacts.sources]]` names the exact-revision repositories that
`artifacts.import` may read. Requests select a source by `id`; they never supply
an endpoint, address, or credential.

```toml
[[artifacts.sources]]
id = "team-repo"
kind = "repository"
endpoint = "https://repo.internal/api/artifacts/exact"
pinned_addresses = ["10.0.0.5"]
bearer_token_env = "TEAM_REPO_TOKEN"

[artifacts.private_hosts]
"repo.internal" = ["10.0.0.5"]
```

`kind` is `repository`. `endpoint` is an HTTPS URL that accepts the
exact-acquisition request. `pinned_addresses` is required: Labby connects only
to those addresses, so list every address the endpoint currently resolves to.
`bearer_token_env` is optional and names a variable in `$LABBY_HOME/.env` or the
process environment; the secret itself never belongs in TOML. Source changes
apply after a restart.

Public addresses need no further policy. A private pin needs an exact grant in
`[artifacts.private_hosts]`, which maps an endpoint host name to its allowed
private IP addresses, with at most 16 hosts and 32 addresses per host. A grant
cannot permit loopback, link-local, cloud metadata, or IPv4-mapped IPv6
addresses. TLS hostname verification still applies.

Each source is checked once at startup. A source with an invalid or duplicate
`id`, an unsupported `kind`, an invalid endpoint, an unauthorized address, or a
missing credential is disabled and logged once with the reason; other sources
and the local library keep working. An invalid `private_hosts` table stops
startup. `labby setup check` reports rejected sources and an invalid table.

### Upgrading from a built-in Depot client

Labby has no built-in Depot client. Configuration written for one still loads:

- A leftover `[depot]` table is ignored, except that `[depot.private_hosts]`
  still grants private addresses to repository sources when
  `[artifacts.private_hosts]` is absent. An empty new table grants nothing. Move
  any grants still needed before deleting the old table. The retired
  `public_enabled`, `public_read_binding`, `publish` and `read_project_id` settings
  no longer control access. Back up the file before removing retired settings
  and run `labby config check` after editing.
- An `[[artifacts.sources]]` entry with `kind = "depot"` is disabled with a
  warning at startup and in `labby config check` on builds with Skills. Labby
  ignores `control_plane_url`. To keep using that Depot,
  add its `/mcp` URL as an ordinary [`[[upstream]]`](#gateway-upstreams) and
  remove the entry.
- The Code Mode search sources `team_depot` and `public_depot`, and the
  `[code_mode.search.depot_skill_upstreams]` table, are dropped on load. A
  source list that named only those falls back to `personal_labby`.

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

For the opt-in [Verified team MCP login](OAUTH.md#verified-team-mcp-login), `[auth]` accepts
`provider = "mcp_team"`, `mcp_team_upstream` (the name of a configured
dedicated HTTP user OAuth upstream using authorization-code PKCE and dynamic registration), and `mcp_team_issuer_url` (the exact trusted worker
HTTPS issuer on the same origin as the MCP resource, with no trailing slash on non-root issuer paths). The environment equivalents are `LABBY_AUTH_PROVIDER`,
`LABBY_MCP_TEAM_UPSTREAM` and `LABBY_MCP_TEAM_ISSUER_URL`. The MCP URL
is resolved from the named upstream, not from an environment override. This
provider requires explicit Labby email admission; external team identity and workspace
roles do not grant Labby Team membership, roles or administrator scope. It is never inferred from credentials. For
existing installations, use the documented login migration before switching.

Optional host-only onboarding for new individually allowlisted ordinary members:

```toml
[auth.mcp_team_onboarding]
team_id = "exact-local-team-id"
role = "member"
```

Omit the table to keep existing admission behavior. Review the chosen active Team
and its assigned Projects before enabling it; an active admin or owner Project
assignment blocks automatic onboarding. This applies only with the effective
`mcp_team` provider, and does not add anyone to the allowlist, change existing
accounts, or grant a direct default Project or platform administration.
Configured or allowlist administrators use the existing admission path.
A new member receives only this Team membership and its configured Project
access. Removing the email from the allowlist revokes that automatic Member
grant and, as for everyone else, any Initial Team membership, default-Project
membership, and platform administrator grant. Other Teams and manually changed
Team roles are preserved.
Disabling or retargeting the table does not migrate prior members. The existing
Team management actions remain the way to change their memberships.


For any other OpenID Connect login, `[auth]` accepts `provider = "oidc"`,
`oidc_issuer_url` and `oidc_client_id`, or `LABBY_AUTH_PROVIDER`,
`LABBY_OIDC_ISSUER_URL` and `LABBY_OIDC_CLIENT_ID` in the environment. See
[OpenID Connect login](OAUTH.md#openid-connect-login) for who gets in, and
[changing the login](OAUTH.md#changing-the-login) before switching a gateway
that people already use.

## Durable Artifact Imports

Local Artifact persistence flushes file contents before atomic publication.
On Unix it also synchronizes the containing directories. Windows validates
those directories and rejects reparse points, but this path does not provide
the equivalent Unix directory-entry crash-durability guarantee. Transaction
journals and recovery checks remain active on both platforms.

`proxy_skills` is live MCP catalog federation; it does not install anything.
To make a remote Skill survive a source outage or Labby restart, configure an
[artifact source](#artifact-sources) and call `artifacts.import`, followed by the
separate `artifacts.activate` mutation.

The source `id` must exactly match the repository identity in the Artifact's
provenance. The connection rejects redirects, addresses outside the pin,
cross-origin component URLs, digest mismatches, and oversized responses.

With a Labby OAuth or configured static bearer identity, call `artifacts.list`
to obtain its current `library_version`. Then submit the immutable Artifact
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
`TEAM_REPO_TOKEN`; the latter remains server-held and is used only to
acquire from the source. A project product credential is bound to its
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
      "kind": "repository",
      "connection_id": "team-repo",
      "artifact_id": "art_skill_team_example",
      "revision_id": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    },
    "expected_library_version": 0,
    "idempotency_key": "import-art_skill_team_example-v1"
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

A protected subset pins the IDs of its upstreams, including those selected by
a named loadout. Change **Display name** to rename a server in the console.
To change an ID, first update the route or loadout and restart Labby. A staged
change leaves the running route in place. The `protected_upstream_ids` field in
`gateway.protected_route.list_state` includes both running and saved references.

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
to the provider origins you expect. A server with a list may also answer a sign-in
without the `iss` parameter of RFC 9207; any other server whose sign-in page is on
another origin than its issuer is refused.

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

One command at a time uses the sign-in saved for a server. A command that waits
about ten seconds says whether another `labby auth login` or another command
holds it, and its process id. Each sign-in, and each saved sign-in that cannot be
used, is logged with `service = "auth"`, the server's address and the error kind,
never with a token, code or sign-in link.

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

### Prompt menu

`[gateway].prompt_menu` gives chosen skills and snippets an entry of their own
in the prompt menu of MCP apps. Everything else stays one step away under
`use-skill` and `run-snippet`.

```toml
[gateway]
prompt_menu = [
  "skill:making-pages",                  # a skill of this Labby
  "snippet:weekly-report",               # a saved snippet
  "skill://team-server/review/SKILL.md", # a connected server's skill
]
```

The order is the menu's order, and the first 50 entries count. Each caller sees
only the entries they can open. An entry that names nothing is ignored. It is
also in Settings, applies without a restart, and tells connected apps that
support it. See [Labby's own prompts](../surfaces/MCP.md#labbys-own-prompts).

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
`max_live_files_per_principal`, `max_live_files_per_instance`, `min_free_disk_bytes`, `page_size`, `max_query_bytes`,
`max_header_bytes`, `grant_recipients_page_size`, `max_mcp_read_bytes`,
`queue_capacity`, `database_deadline_ms`, upload/download/MCP concurrency
limits, upload and download idle/total deadlines, pending-upload TTL, and janitor batch/backoff/interval
limits. `download_idle_seconds` (default 30, 1 to 30) ends an HTTP download whose
client stops reading, and `download_total_seconds` (default 600, at most 600 and
at least the idle value) ends any download still running. Defaults and accepted
maxima are defined in
[the File Stash service contract](../services/STASH.md). `max_live_files_per_principal`
and `max_live_files_per_instance` are unset by default, which means no limit on the
number of files. Invalid or internally
inconsistent values fail configuration validation; there are no environment
aliases for these settings.

## Removed Configuration

Current Labby does not accept MCP Registry browser settings, ACP providers or
sessions, Marketplace sources, Fleet/node roles, Deploy-product policies, or
the retired Agent Artifact Manager's Stash workspace configuration. The newly
approved File Stash contract has distinct configuration and does not revive that
schema. The [Discover service](../services/DISCOVER.md) reads the public MCP
Registry and plugin marketplaces without any setting, and does not bring the old
ones back. Historical schemas remain in Git history
and must not be reintroduced as compatibility aliases.
