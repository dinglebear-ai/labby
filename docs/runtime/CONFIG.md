---
title: "Change Labby's settings"
created: "2026-07-30"
updated: "2027-01-02"
---

# Change Labby's settings

Labby reads its settings from two files in its own folder, normally `~/.labby`:

- `config.toml` for everything that isn't secret
- `.env` for tokens, passwords and other keys

You can change most settings in the web console under **Settings**, or with `labby` commands. This page explains the files themselves: where they are, which value wins, what applies at once, and what each section does.

Start from the [example with comments](../../.config/config.example.toml). [Environment variables](./ENV.md) has a page of its own, and the generated lists are the [environment reference](../generated/env-reference.md) and the [proxy keys](../generated/proxy-config-reference.md).

## Files and which value wins

Labby looks for each setting in this order, and the first one it finds wins:

1. what you type after the command
2. environment variables, and the ones in `~/.labby/.env`
3. `config.toml`
4. the built-in default

A variable that was already set when Labby started wins over the same one in `.env`. If Labby can't read `.env`, it says so and stops.

**Labby's folder.** It is `~/.labby`, or the folder in `LABBY_HOME`. Labby reads `config.toml` and `.env` there and nowhere else. It doesn't look in the folder you are in, or in your home folder when `LABBY_HOME` is set. To try something with separate settings and data, set `LABBY_HOME` to another folder.

- `LABBY_HOME` must be a full path. The folder must belong to the user that runs Labby, nobody else may be able to write to it, and it must not be a link.
- The list of people and permissions is always `$LABBY_HOME/access.db`. Keep it together with its `-wal` and `-shm` files. You can't move it on its own.
- The folder can be below `/root`, `/var/lib`, `/opt`, `/srv`, `/data`, `/config`, `/mnt`, or wherever your computer keeps data. Labby refuses system folders (`/etc`, `/usr`, `/bin`, `/sbin`, `/lib`, `/lib64`, `/boot`, `/dev`, `/proc`, `/sys`, `/run`), also through a link. It refuses `/`, `/home`, `/var/home`, `/var`, `/opt`, `/srv`, `/mnt`, `/media`, `/var/lib`, `/var/cache`, `/var/log` and `/var/spool` themselves too, because everything on the computer shares them. Make a private folder inside one.
- If the folder isn't right, `labby serve` stops and says which path and why. `labby setup check` shows the same under `lab_home`. This is only about Labby's own folder. Exporting artifacts still refuses the shared folders above.

**Secrets** belong in `.env`: tokens, passwords, OAuth client secrets and keys for your servers. When you save a key through Labby, it goes into the `.env` next to the `config.toml` in use, and never anywhere else.

**The log** starts before Labby reads `.env`. So set `LABBY_LOG`, `LABBY_LOG_FORMAT` and `LABBY_LOG_COLOR` in the environment, or use `[log]` in `config.toml`. `LABBY_LOG_DIR` works in `.env` too. If it's blank, it counts as not set.

**No links.** `config.toml` and `.env` must be real files, because Labby replaces them when it saves. It refuses a `config.toml` that is a link, and `labby serve` and `labby mcp` then start on the last good copy if there is one. If a tool manages your settings files, let it copy them and not link them.

### When something in `config.toml` isn't right

Labby never shows the wrong value or the text around it, in no command, log line or answer, because the file can hold secrets.

| What is wrong | What Labby does |
| --- | --- |
| A wrong type, a missing required field, or a word that isn't one of the choices | Refuses the file and names the key, the line, the column and what it expected, for example ``key `mcp.port` (line 2, column 8): wrong type, expected u16`` |
| A line in `.env` that can't be read | Refuses it, with the file, line and key |
| An unknown key in most of Labby's sections | Refuses the file and names the key |
| An unknown key in sections that allow it, such as `[gateway]` and `[[upstream]]` | Goes on, and logs one warning for each at startup and on every reload |
| An unknown key at the top, such as `mcpp = 1` or `config_verzion = 1` | Refuses the file |
| A section of another program, such as `[vendor.example]` | Leaves it alone, also when it saves. Such extras must be a section of their own |
| A number outside its range, such as `upstream_request_timeout_ms` (`1..=300000`) or `upstream_relay_timeout_ms` (`1..=1800000`) | Most commands stop. A reload through `gateway.reload` or `SIGUSR1` fails with the key and the file, and the running Labby keeps its old settings |
| A file from a newer Labby | Refuses it at startup, on reload and on every change, with `config_version 2 was written by a newer Labby; this version reads 1`. Use that newer Labby, or bring back a `config.toml` that this one wrote |

A setting for the top of the file, such as `upstream_request_timeout_ms`, belongs to a `[section]` if you write it below that section's line. The warning then tells you to move it above the first section. `labby config check` lists ignored keys under `warnings`. `setup check` and Doctor show each as `config_key_ignored`, which doesn't stop anything.

The file says `config_version = 1`. An older file without that line gets it the next time Labby saves.

**Old sections.** `[dev_containers]`, `[phoenix]`, `[tailcat]`, `[workspace]`, `[[virtual_servers]]` and `[[quarantined_virtual_servers]]` have no use any more. Labby leaves them in the file and warns. It doesn't mention an empty `virtual_servers = []` or `quarantined_virtual_servers = []`, which older versions wrote by themselves. A `[[virtual_servers]]` entry that hid one of Labby's own services is an error: see [Supported sections](#supported-sections).

**Old services.** An address of Labby's or a Loadout can still list a service that is gone (`acp`, `acp_registry`, `agents`, `artifact_publish`, `bundles`, `depot_publish`, `deploy`, `dev_containers`, `device`, `fs`, `jobs`, `logs`, `marketplace`, `mcpregistry`, `projects`, `sources`, `tasks`, `uploads`). The rest of the list keeps working. The name does nothing, and Labby warns at startup, in `config check`, in `setup check` and in Doctor. Any other unknown service in an address that is turned on is an error.

### The last good copy

Each time Labby accepts `config.toml`, at startup or after a reload, `labby serve` and `labby mcp` save a private copy as `config.toml.last-good`. A start that fails doesn't touch it.

If `config.toml` is broken the next time one of them starts, it uses that copy, and says so on the screen and in the log. That also covers a file that can be read but that Labby refuses, for example because of a command that isn't allowed. Your `config.toml` stays as it is until you fix it. Other commands, such as `labby doctor` and `labby config check`, still tell you about the broken file.

An empty `config.toml` next to a last good copy with something in it counts as a failed save, for example because the disk was full. The running Labby keeps its servers, no command writes over the file, and the copy stays. If you really want to start from the defaults, delete `config.toml` or put a comment line in it.

### When Labby saves settings

- **Backups.** Before a change in Settings or to a server, Loadout, address or Code Mode, Labby saves the old file as `config.toml.bak.<nanos>.<pid>.<counter>`, readable only by you (`0600`). It keeps at most 10 of them, for 30 days and up to 64 MiB together, and always the newest. If nothing changed since the newest one, it makes no new one. To keep a file of your own for longer, give it a name that doesn't start with `config.toml.bak.`. A plain `config.toml.bak` from an older version is left alone.
- **Secrets in backups.** The settings of a server you removed stay in these copies until they are cleaned up. If a copy holds a secret that must go now, delete it yourself.
- **Your comments stay.** Labby only changes the values you changed. Comments, the text at the top and unknown keys stay. If you remove an entry, the comments that touch it go too. Comments with blank lines around them stay. If a section is written in a way Labby can't change in place, such as `upstream = [{ ... }]`, or its entries change order, Labby writes that one section again without its comments and unknown keys.
- **If a change can't be applied,** Labby puts the old text back. If something else saved the file meanwhile, it puts back only its own values.
- **Keys.** A new token and the setting that uses it are saved together. If that fails, Labby puts the old token back and leaves the rest of `.env` alone. It then reconnects the servers that use the token. `gateway.reload` and the signal `SIGUSR1` do so too, and also notice changes you made in the file. A token that came from the environment when Labby started counts until you restart it, and Labby never changes it.
- **`maintenance_warning`.** This means: your change **was** saved, but cleaning up old backups failed. Don't make the change again. Check `config.toml`, run `labby doctor system --json`, keep the newest `config.toml.bak.*`, fix the folder's permissions or free some space, and then delete only older copies you have looked at.
- **To go back to a backup,** stop Labby, copy the backup over `config.toml` with mode `0600`, start Labby and run Doctor again.
- **On the Settings page,** each field says which file it goes to. **Save changes** writes one file at a time. If you changed fields for both, it saves nothing and tells you which belong together. Undo one group, or press **Reset**, save, and then change the others.

### Temporary files

Labby writes a file first under a temporary name, `.labby-tmp-XXXXXX`, and then renames it. If Labby is killed in between, that file stays. The next `labby serve` or `labby mcp` with the same folder removes it and logs how many there were.

It never touches a file that another Labby is writing. On Linux and macOS a lock shows that. Where it can't be sure, Labby waits until the file is 24 hours old: on Windows, for empty files, and for leftovers of the signing key, the restore journal, `codemode-catalog.json` and `execution-loadouts.json`. It only looks at normal files directly in its folder that belong to the folder's owner, and never follows a link.

Older versions used the name `.tmpXXXXXX`, as other programs do. Labby can't tell whose they are, so it keeps them and logs how many there are. They can hold an old copy of `config.toml` or `.env`. Look at them with `ls -la "$LABBY_HOME"/.tmp*` and delete the ones you don't need, while no older Labby is running.

## What applies at once, and what needs a restart

`labby serve` and `labby mcp` notice when you save `config.toml` or the `.env` next to it, and apply the change a moment later. Saving without a change does nothing. You can also reload by hand with `labby gateway reload`, `gateway.reload`, or `SIGUSR1` (`systemctl reload labby` for the host service). A signal that comes while `labby serve` is still starting waits until it is ready. Set `LABBY_CONFIG_WATCH=0` to stop Labby from watching the files.

Labby checks the whole file first, as it does at startup. If anything in it isn't right, nothing changes, and the warning names the key and line. If it's fine, Labby reconnects only the servers whose settings or keys changed. A reload also refuses a `.env` it can't read, so that one missing quote can't take away the servers whose keys come after it. Saving `.env` works without a `config.toml` too. If you delete `config.toml` while Labby runs, nothing happens and your servers stay.

| Applies on reload | Needs a restart |
| --- | --- |
| `[[upstream]]`, pending and tombstoned imports | `[mcp]` other than `[mcp.extensions]`, `[api]`, `[web]`, `[auth]`, `[admin]`, `[oauth]` |
| `upstream_request_timeout_ms`, `upstream_relay_timeout_ms` | `[public_urls]`, `[proxy]` |
| `[code_mode]`, `[mcp_apps]`; `[mcp.extensions]` when the file watcher reloads | `[log]` other than `filter` |
| `[gateway]`, including `upstream_max_response_bytes`, `upstream_max_tools`, `upstream_stderr_level` and `upstream_discovery_concurrency` | Credentials overridden by the external process environment |
| Loadouts and protected routes not bound to a gateway subset | `[[openapi.specs]]`, `[artifacts]`, `gateway_import_mode` |
| `[log].filter`, unless `LABBY_LOG` or `--log` set the filter | Gateway-subset protected routes and the loadouts they mount |
| Upstream credentials in `.env` | `.env`: `LABBY_MCP_HTTP_*` (with `LABBY_MCP_HTTP_TOKEN`), `LABBY_PUBLIC_URL`, `LABBY_MCP_GATEWAY_URL`, `LABBY_MCP_TRANSPORT`, `LABBY_MCP_UNIX_*`, `LABBY_MCP_ALLOWED_HOSTS`, `LABBY_CORS_ORIGINS`, `LABBY_HOST_VALIDATION_DISABLED`, `LABBY_WEB_*`, `LABBY_MCP_NO_BUNDLED_SKILLS` |
| | `.env`: `LABBY_AUTH_*`, `LABBY_AUTHELIA_*`, `LABBY_GOOGLE_*`, `LABBY_OIDC_*`, `LABBY_MCP_TEAM_*`, `LABBY_LINEAR_CLIENT_ID`, `LABBY_LINEAR_WORKSPACE_ID`, `LABBY_LINEAR_MCP_UPSTREAM`, `LABBY_LINEAR_MCP_URL`, `LABBY_TOKEN_ENCRYPTION_KEY`, `LABBY_OAUTH_ENCRYPTION_KEY`, `LABBY_ADMIN_ENABLED` |
| | `.env`: `LABBY_LOG`, `LABBY_LOG_*`, `LABBY_CODE_MODE_*`, `LABBY_CONFIG_WATCH`, `LABBY_GATEWAY_USAGE_DISABLED`, `LABBY_GATEWAY_MCP_LIST_WARM_TIMEOUT_MS`, `LABBY_GW_UPSTREAM_MAX_IN_FLIGHT`, `LABBY_GW_UPSTREAM_STDERR`, `LABBY_MCP_CATALOG_*`, `LABBY_PROTECTED_MCP_CONNECT_TIMEOUT_SECS`, `LABBY_STDIO_OAUTH_CALLBACK_PORT`, `LABBY_STDIO_SANDBOX_*`, `LABBY_UPSTREAM_DISCOVERY_CONCURRENCY`, `LABBY_UPSTREAM_MAX_RESPONSE_BYTES`, `LABBY_UPSTREAM_MAX_TOOLS` |

### Servers with very many tools

Labby reads up to 2048 tools from each server. If one of yours has more, raise the limit in `config.toml`. You can set any number from 1 to 4096:

```toml
[gateway]
upstream_max_tools = 3072
# Optional and independent: larger catalogs may also need a larger byte budget.
upstream_max_response_bytes = 20971520
```

- `LABBY_UPSTREAM_MAX_TOOLS` in the process environment wins over the file. Labby reads it once, at startup. If its value isn't a valid number, Labby logs an error and reads only 1 tool from each server, to be safe.
- A wrong value in `config.toml` is refused at startup or reload. After you change it there, Labby connects to your servers again by itself.
- The limits on size (10 MiB unless you change it), on tools per page, on pages and on time still hold. So for a very large list you may have to raise `upstream_max_response_bytes` too.
- All servers together can have at most 8192 tools.
- Labby's own built-in services keep the limit of 2048.

## Supported sections

- `[output]`: how commands print.
- `[cli]`: other Labbys and Teams you gave a name, and the one in use. No keys.
- `[log]`: the log.
- No longer used, but allowed so that older files load:
  `[output].format`, `[local_logs]`, `[services]` and `[deploy]`. They are not in
  Settings. Remove them from the file when convenient.
- `[mcp]`: how apps connect (`stdio`, `http`, or `unix_socket`), the address and port,
  the path, permissions and owner of a Unix socket and on Linux who may use it, the allowed host names, and the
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
- `[proxy]`: for [one stdio server on an address](#put-one-stdio-server-on-an-address): who can reach it, sign-in, path, port,
  the name of its token, permissions, which variables the program gets, and how it stops.
- `[api]`: which web pages may call Labby (CORS), and whether to [believe a proxy's headers](#behind-a-proxy-that-changes-the-host-name).
  **Settings → Surfaces → CORS origins** edits `cors_origins` the same way.
  List each origin; `*` is ignored with a warning.
- `[web]`: where the web console's files are, and turning off its sign-in while you develop.
- `[gateway]`: reconnecting to servers, the check of commands, and extra commands to allow.
- `[code_mode]`: limits for scripts and their answers, plus
  `task_promotion` (default `true`) and `task_after_ms` (default `2000`,
  0 or more) for
  handing long runs to apps that know MCP Tasks, and
  `input_wait_ms` (default `1800000`, 30 minutes; `1000..=7200000`) for how
  long a run waits for the person to answer one question of a server.
  That wait does not count against `timeout_ms`.
- `[[openapi.specs]]`: HTTP APIs that Code Mode may call, each with its OpenAPI file. Each one
  can use a fixed `OPENAPI_<LABEL>_TOKEN`/`_API_KEY`, or
  `oauth_upstream = "<gateway-upstream>"` for the sign-in of the person who calls.
  You can't use both. A person's token is looked up for each call and never stored with the API.
- `[oauth]`: where the [callback relay](./CALLBACK_RELAY.md) sends sign-ins.
- `[auth]`: [how people sign in](#how-people-sign-in-to-labby), and where sign-ins are stored.
- `[admin]`: turns on `lab_admin`.
- `[setup]`: choices for setting up.
- `[[upstream]]`: [your MCP servers](#your-mcp-servers).
- `[[protected_mcp_routes]]`: [addresses of their own](../services/GATEWAY.md#give-a-server-an-address-of-its-own) for a server or a choice of servers.
- `[public_urls]`: the addresses others use to reach Labby.
- `[[artifacts.sources]]`: [where artifacts may be fetched from](#where-artifacts-may-be-fetched-from).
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
- [Topic search](../services/AGENT_HOST.md#topic-search) works locally without
  configuration on Unix hosts. Native Linux and macOS server setup installs
  a local model unless `LABBY_SKIP_TOPIC_MODEL=1`. Setting `[code_mode.semantic_search]` `tei_url`
  also offers optional remote ranking. The user must approve sending
  excerpts to the displayed endpoint for each page.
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

Time limits for servers, how servers are imported, and the lists of removed and waiting imports are single keys at the top of the file.

Labby no longer has virtual servers. Leftover `[[virtual_servers]]` and
`[[quarantined_virtual_servers]]` entries are ignored and stay in the file. The
one exception is a `[[virtual_servers]]` entry that hid a built-in service, or
some of its surfaces or actions: Labby refuses to load the file until you delete
the entry, because ignoring it would show what it hid.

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
[found through Code Mode](../services/SKILL_SOURCES.md#show-a-skill-in-every-chat-or-let-agents-find-it) and take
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
removed from the repository disappear. Skills from git sources share the `skill://labby/`
namespace: a skill in `$LABBY_HOME/skills` wins a name collision, then
sources in the order they are listed. Folders found besides a repository's
`skills/` come after the main folders of every source.

The limits are shared and spent in the same order, so list the sources that
matter most first. A source that breaks a limit is refused whole, with the
reason in its status; it takes nothing from `$LABBY_HOME/skills`, active
Artifact Skills, or the sources listed before it. A folder found besides
`skills/` that breaks one is left out by itself. See
[Limits](../services/SKILL_SOURCES.md#limits).

For a private repository, Labby uses the computer's own git setup, such as a credential helper or SSH
agent. Never put a token in `url`. Git never prompts, runs no hooks, and may not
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

## The chat panel (Phoenix)

Phoenix uses the [agent host](../services/AGENT_HOST.md) and has no section of its own. `[phoenix]` was for older ways to connect it. A file that still has it works, and Labby ignores it with a [warning](#files-and-which-value-wins).

## Where artifacts may be fetched from

`[[artifacts.sources]]` lists the places `artifacts.import` may read from. A request picks one by its `id`, and can never give an address or a key of its own.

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

- `kind` is always `repository`.
- `endpoint` is an HTTPS address that answers requests for one exact version.
- `pinned_addresses` is required. Labby connects only to these IP addresses, so list every one that the name has now.
- `bearer_token_env` is optional, and names a variable in `$LABBY_HOME/.env` or the environment. Never put the token itself here.

Changes here need a restart.

Public addresses need nothing more. A private address must also be in `[artifacts.private_hosts]`, which lists the allowed private addresses for each name: at most 16 names, with 32 addresses each. Addresses of this computer itself (loopback), link-local ones, those that cloud providers use for machine data, and IPv4 addresses written as IPv6 are never allowed. The TLS certificate must still fit the name.

Labby checks each source once at startup. If its `id` isn't allowed or is used twice, or the `kind`, `endpoint`, address or key isn't right, Labby turns that source off and logs why. The others, and your own library, keep working. A mistake in `private_hosts` stops Labby from starting. `labby setup check` shows both.

### If your settings still mention Depot

Labby no longer has its own Depot client. Settings for one still load:

- Labby ignores an old `[depot]` table. One part still counts: `[depot.private_hosts]` allows private addresses for your sources when there is no `[artifacts.private_hosts]`. An empty new table allows none. Move the addresses you still need before you delete the old table. `public_enabled`, `public_read_binding`, `publish` and `read_project_id` no longer control who gets in. Make a copy of the file first, and run `labby config check` afterwards.
- An `[[artifacts.sources]]` entry with `kind = "depot"` is turned off, with a warning at startup and in `labby config check` (in builds with Skills). Labby ignores `control_plane_url`. To keep using that Depot, add its `/mcp` address as an ordinary [`[[upstream]]`](#your-mcp-servers) and remove the entry.
- The Code Mode search sources `team_depot` and `public_depot`, and `[code_mode.search.depot_skill_upstreams]`, are dropped. A list that had only those becomes `personal_labby`.

## How people sign in to Labby

Labby can let people sign in with Google, Authelia, Linear, your team's MCP server or any OpenID Connect service. [The sign-in guide](./OAUTH.md) has the steps for each. This is what goes in the files.

**Authelia.** `[auth]` can hold the service, its address, the client ID, the one private address to trust and the path of a private certificate, as in `.config/config.example.toml`. Keep `LABBY_AUTHELIA_CLIENT_SECRET` in `.env` or a secret store. If you set the service in the environment, it replaces the one in `config.toml` completely. Every Labby that shares one `auth.db` must use the same service, and you have to restart them together when it changes. Labby refuses sign-ins that began under the old one. See [Authelia](./OAUTH.md#authelia-open-beta) for turning it on, going back, removing people, and what to do after a break-in.

**Linear.** `provider = "linear"`, `linear_client_id`, and `linear_workspace_id`, or in the environment `LABBY_AUTH_PROVIDER`, `LABBY_LINEAR_CLIENT_ID` and `LABBY_LINEAR_WORKSPACE_ID`. See [Linear sign-in](OAUTH.md#linear) for who gets in. This doesn't connect Linear's tools.

**Your team's MCP server** ([guide](OAUTH.md#verified-team-mcp-login)). Off unless you choose it:

- `provider = "mcp_team"`
- `mcp_team_upstream`: the name of a server you connected just for this. It must be HTTP, with a sign-in for each person (authorization code with PKCE) and dynamic registration.
- `mcp_team_issuer_url`: the exact HTTPS address of the trusted sign-in service, at the same host as the server. If it has a path, leave out the last slash.

In the environment: `LABBY_AUTH_PROVIDER`, `LABBY_MCP_TEAM_UPSTREAM` and `LABBY_MCP_TEAM_ISSUER_URL`. Labby takes the server's address from the entry you named, and no variable can change it. People still have to be let into Labby by email. What they are in the other team gives them no Team, role or admin rights here. Labby never picks this by itself because it finds a key. If people already use your Labby, follow [changing the login](OAUTH.md#changing-the-login) first.

You can let new people join one Team by themselves when you add their email:

```toml
[auth.mcp_team_onboarding]
team_id = "exact-local-team-id"
role = "member"
```

- Without this table nothing changes for new people.
- Before you turn it on, look at the Team and its Projects. If the Team is an admin or owner of a Project, nobody is added by themselves.
- It only works with `mcp_team`. It lets nobody in who isn't on the list, changes no one who is already here, and gives nobody the default Project or admin rights. Admins get in the usual way.
- A new person gets this one Team, and with it the Projects of the Team. If you take their email off the list, they lose that, and as everyone else any first Team, the default Project and admin rights. Other Teams, and roles that somebody changed by hand, stay.
- Turning this off, or naming another Team, doesn't move people who already joined. Use the normal Team actions for that.

**Any other OpenID Connect service.** `provider = "oidc"`, `oidc_issuer_url` and `oidc_client_id`, or `LABBY_AUTH_PROVIDER`, `LABBY_OIDC_ISSUER_URL` and `LABBY_OIDC_CLIENT_ID`. See [OpenID Connect login](OAUTH.md#openid-connect-login) for who gets in, and [changing the login](OAUTH.md#changing-the-login) if people already use your Labby.

## Bring in an artifact and keep it

`proxy_skills` shows skills of a connected server while that server is there. It installs nothing. To keep a skill when its source is down or Labby restarts, set up a [source](#where-artifacts-may-be-fetched-from), call `artifacts.import`, and then `artifacts.activate`.

The `id` of the source must be exactly the repository's name in the artifact's own record. Labby refuses redirects, addresses you didn't list, parts from another host, files that don't match their fingerprint, and answers that are too large. It saves the files safely before they become visible. On Unix it also makes sure that the folder's changes are on the disk. Windows checks the folders and refuses links, but can't promise the same after a power cut. Both keep a journal and check it after a crash.

Sign in to Labby or use its token, and call `artifacts.list` to get the current `library_version`. Then send the artifact and its `sha256:` version to `POST /v1/artifacts`, with both headers:

```sh
curl --request POST https://labby.example.invalid/v1/artifacts \
  --header "Authorization: Bearer $LABBY_CLIENT_TOKEN" \
  --header "X-Labby-Project-Id: $LABBY_PROJECT_ID" \
  --header "Content-Type: application/json" \
  --data @import-request.json
```

`LABBY_PROJECT_ID` is a project you may use. The token here is yours for Labby and not `TEAM_REPO_TOKEN`, which stays on the server and is only for the source. A product credential of a project belongs to one of Labby's addresses, so it has to use the `artifacts.import` tool there and can't use `/v1/artifacts`.

That address must offer the skills service through its Loadout:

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

The product credential must be made for exactly this address, `https://labby.example.invalid/mcp/team-skills`. `lab:read` is enough to list and read skills. Importing, activating and other changes need `lab` or `lab:admin`.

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

The answer names the version that was saved. It isn't active yet. Use the library version from the answer as `expected_library_version` in `artifacts.activate`. If you aren't sure whether a request worked, send it again with the **same** idempotency key. Don't make a new one until you know.

### Behind a proxy that changes the host name

Labby looks at the `Host` header to decide which of its addresses a request is for, and ignores `X-Forwarded-Host`. The best way is to have your proxy keep the original `Host`. If it can't, you can set:

```toml
[api]
trust_forwarded_headers = true
```

Labby then believes `X-Forwarded-Host` when it picks the address. For the public WebSocket of the browser extension only, it also believes the first address in `X-Forwarded-For` when it limits how often someone may try to sign in or pair. Everything else stays the same, and it never believes `X-Forwarded-Proto`.

**Turn this on only if nobody can reach Labby except through your proxy, and the proxy replaces these headers.** It must set `X-Forwarded-Host` itself and control the first address in `X-Forwarded-For`. Otherwise anyone can choose which address of Labby's they get by sending the header. The safe default is `false`.

**Tie an address to a project.** An address that offers a choice of your servers can have `target.project_id`, which ties it to one Project. This is about permissions and not a name to show. If you change the address from the command line without `--project-id`, it stays. Only `--clear-project-id` removes it.

**Renaming a server.** Such an address remembers the IDs of its servers, also those from a Loadout. To give a server a new name in the console, change its **Display name**. To change the ID itself, change the address or Loadout first and restart Labby. Until then the running address stays as it is. `protected_upstream_ids` in `gateway.protected_route.list_state` shows both the running and the saved IDs.

## Your MCP servers

Use `labby server add`, `labby server set` and `labby server remove`, and not the file, while Labby runs. `labby gateway reload` reads the file again. [Connect your MCP servers](../services/GATEWAY.md) has the steps, and [the reference](../services/UPSTREAM.md#every-setting) has every key of `[[upstream]]`. In short:

- A server has an address (HTTP or WebSocket), is a program Labby starts (stdio), or listens on a Unix socket.
- The file holds only the names of variables with keys, never the keys.
- Labby checks the command of a program before it starts it, unless you allow more or turn the check off.
- A Unix socket needs `transport = "unix_socket"`, a `socket_path` (a full path, or a name with `@` on Linux) and an HTTP(S) `url` for the path and `Host`. You can't set an `Authorization` header yourself: use `bearer_token_env` or `[upstream.oauth]`.
- If a server needs keys in other headers, `[upstream.headers_env]` names a variable for each: see [headers from the environment](../services/UPSTREAM.md#environment-backed-http-headers).
- If a program needs an API key, use `[upstream.secret_env]`. `labby server add|set --env NAME` reads the value from standard input and keeps it in `$LABBY_HOME/.env`: see [secret stdio environment values](../services/UPSTREAM.md#secret-stdio-environment-values).
- A link to another Labby needs `agent_host_url` if the path of its `url` neither ends in `/mcp` nor is under `/mcp/`, as behind a proxy with its own path: see [Linked Labbys](../services/AGENT_HOST.md#linked-labbys).

**Reconnect by itself.** To have Labby bring back servers that drop out:

```toml
[gateway]
auto_reconnect = true
```

Labby then checks each enabled server without a personal sign-in every 30 seconds, less often after failures, and makes a new connection when it answers again. Until then it shows as not working, with a `last_error`, and the other servers keep their tools. The default is `false`. A connection test never starts these checks.

**Control another Labby from here.** `labby context add production --server https://labby.example.com --use` saves the address of a Labby under `[cli]`. A context can also remember a Team. It holds no key and gives no rights in that Team. `--server` or `--context` on a command wins over the environment, and that over `cli.current_context`. Commands for an address you named use the sign-in saved for it, and never a token that happens to be in the environment. Commands that only work on this computer refuse an address. See [using another Labby](ENV.md#remote-gateway-cli-usage).

### Upstream OAuth (authorization_code + PKCE)

For a server that people sign in to. Labby stores the sign-in encrypted, and shares the one called `gateway` among admins. The server needs an HTTP address, also when your apps use `labby mcp`.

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

Some services use several hosts for signing in. List the extra ones for that server in `additional_endpoint_origins`: HTTPS hosts, or HTTP on this computer while you develop, without path, user name, query or `#`. List only hosts you expect. A server with such a list may also leave out the `iss` value (RFC 9207) when you come back from signing in. Labby refuses any other server whose sign-in page is on a different host than its `issuer`.

**With `labby mcp`,** set `LABBY_OAUTH_ENCRYPTION_KEY` in `~/.labby/.env`. The first request that needs the server opens your browser, and the answer comes back to `127.0.0.1`. Set `LABBY_STDIO_OAUTH_CALLBACK_PORT` only if the service needs a fixed port. The default `0` takes a free one. Never put tokens, codes or client secrets in `config.toml`.

**Signing the command line in to a Labby** (`labby auth login`). The command shows an address. Open it on any computer: the other Labby gets the answer, and your command asks it for up to five minutes. You don't need an SSH tunnel and don't paste anything back. With your own `--client-id` or `--client-metadata-url`, the answer goes where that client is registered.

**With other services,** the command prints the address if it can't open a browser, and waits up to five minutes. If it runs over SSH and your browser is on your own computer, forward the port it shows first. For port `37811`, run `ssh -N -L 37811:127.0.0.1:37811 <ssh-host>` in another window on your own computer, and keep both running until you have signed in. The port is only open on that one computer.

Colors: `--color plain` turns them off, `--color color` turns them on, and `--json` keeps the instructions plain on stderr. Otherwise it depends on whether stderr is a terminal. With `-v` you see what happens while signing in and why a browser didn't open, with `-vv` even more.

Only one command at a time uses the sign-in saved for a Labby. One that has waited about ten seconds says which command holds it and its process ID. Each sign-in, and each saved one that can't be used, is in the log under `service = "auth"` with the address and the kind of error, never with a token, code or link.

### Unattended upstream OAuth

Use this when a server gives access to a program and not to a person (client credentials). No browser opens. Labby still checks who is calling, and nobody can call without signing in to Labby. Keep the client secret in the variable you name.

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

To sign in with a private key (`private_key_jwt`), use this table as the mode:

```toml
[upstream.oauth.mode.client_credentials.authentication.private_key_jwt]
signing_key_env = "EXAMPLE_MCP_SIGNING_KEY"
algorithm = "RS256"
# Optional: use the audience identifier required by your authorization server.
# token_endpoint_audience = "https://idp.example.com/oauth/token"
```

The variable holds the private key as PEM. Give the matching public key to the sign-in service. You can use `RS256`, `RS384`, `RS512`, `ES256` and `ES384`. `client_secret_env` isn't used here.

Labby signs for the `issuer` it found, unless you set `token_endpoint_audience`. That can be any identifier your service wants, such as a URN, but not empty, with spaces at the ends or with control characters. If you change it, Labby gets a new token.

Labby gets a new token the same way when one runs out, even without a refresh token. The service must say how long a token lasts (`expires_in`, more than 0). A token belongs to this server, caller, client, mode and set of permissions. If you change one of them, Labby doesn't use the old token. Deleting a stored token doesn't take the program's access away, because the next call gets a new one. To stop that, turn the server off.

### Enterprise upstream token exchange

Use this only if your company's sign-in service allows it and both services know your clients. Labby trades a token from your company for one that works at the server (ID-JAG). The first token comes from the variable you name. People who use Labby can't put in another.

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

`kind` is `id_token` or `refresh_token`. Keeping that token fresh is up to you. If an ID token fails, Labby doesn't switch to a refresh token. Both services go through the same checks of address, redirects, size and time as every sign-in, also if you listed extra hosts.

The sign-in service's description must include `authorization_endpoint`, even in the modes without a person. Labby's MCP library doesn't support one without it for now.

### Additional upstream permissions

A server can answer `403 insufficient_scope` when a person's sign-in doesn't allow something yet. Labby remembers what was missing for that person, and the status shows `scope_upgrade_required` and `required_scopes`. Start the sign-in again with the usual authorize or start action, say yes, and then repeat what you were doing. Labby doesn't repeat it for you.

Labby asks only for what the server named, what you already had, and what you set for the server. It never asks for more because the service offers more. What it remembers runs out after a while, and there is a limit to how much it keeps. One person's missing permission changes nothing for others.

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

## Put one stdio server on an address

`labby config proxy set` writes the ten `[proxy]` settings to `$LABBY_HOME/config.toml`. The token goes into `$LABBY_HOME/.env`, under the name in `proxy.bearer_token_env`. That is `LABBY_PROXY_BEARER_TOKEN` unless you change it, and not the same as your admin token for Labby.

There are no variables such as `LABBY_PROXY_EXPOSURE` or `LABBY_PROXY_AUTH`, or for the path, port, range, permissions, environment or shutdown. Labby takes these from the command where it has an option, then from `config.toml`, then the default. The [stdio MCP proxy guide](../guides/STDIO_MCP_PROXY.md) has the full table.

## Signing in with a token or an account

`LABBY_AUTH_MODE` chooses between one fixed token and real sign-ins (OAuth). For sign-ins you also need a public address, one complete sign-in service, the email of the admin, and the keys in [the sign-in guide](./OAUTH.md) and the generated environment reference.

Turning off the web console's sign-in is only for development. Never do it on a computer that others can reach, or in place of a sign-in at your proxy.

## Stash

On Linux, `[file_stash]` is for [Stash](../services/STASH.md), where people and agents keep files.

`root` is where they are stored, `$LABBY_HOME/file-stash` by default. Leave it below `LABBY_HOME` and `labby state export` includes your files. It can be somewhere else, but then `labby state export` refuses to run, so that you don't end up with a backup that misses them.

The other keys are limits: `max_file_bytes`, `principal_quota_bytes`, `instance_quota_bytes`, `max_live_files_per_principal`, `max_live_files_per_instance`, `min_free_disk_bytes`, `page_size`, `max_query_bytes`, `max_header_bytes`, `grant_recipients_page_size`, `max_mcp_read_bytes`, `queue_capacity`, `database_deadline_ms`, how many uploads, downloads and MCP reads run at once, how long an upload or download may take or stand still, how long an unfinished upload is kept, and how often and how much is cleaned up.

- `download_idle_seconds` (default 30, 1 to 30) ends a download whose app stops reading.
- `download_total_seconds` (default 600, at most 600 and at least the idle value) ends any download that is still running.
- `max_live_files_per_principal` and `max_live_files_per_instance` aren't set by default, so there is no limit on the number of files.

[Stash](../services/STASH.md#limits) has the defaults and the highest values. Labby refuses values that aren't allowed or don't fit together. There are no environment variables for these.

## Settings that are gone

Labby no longer takes settings for browsing the MCP Registry, ACP providers or sessions, Marketplace sources, Fleet or node roles, Deploy policies, or the workspaces of the old Agent Artifact Manager. Today's Stash has settings of its own and doesn't bring those back. [Discover](../services/DISCOVER.md) reads the public MCP Registry and plugin marketplaces without any setting. The old forms are in Git history, and must not come back as other names for new settings.
