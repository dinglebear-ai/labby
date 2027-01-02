---
title: "Connect your MCP servers"
created: "2026-07-30"
updated: "2027-01-02"
---

# Connect your MCP servers

The gateway is the heart of Labby. You add your MCP servers once, and all your agents reach them through one address. You decide what each agent sees.

This page is about managing that: adding servers, choosing what agents see, Code Mode, and giving a server an address of its own. How Labby talks to a server, and what it does when one fails, is in [How Labby reaches your servers](./UPSTREAM.md).

You can do all of it in the web page, with `labby` commands, over MCP with the `gateway` tool, and over the web API. All of them need admin access. The [action list](../generated/action-catalog.md) has every action and its fields (also as [JSON](../generated/action-catalog.json)).

## Add, change and remove servers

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

- **Adding or changing a server tests it, so it can run the command you give.** Read a command before you add it.
- `labby server remove` asks first. In a script, or with `--json` or `--no-input`, it changes nothing and says `confirmation_required`, unless you add `--yes`. `--dry-run` shows what it would send. `labby route remove` and `labby loadout remove` don't ask.
- For a public server without a sign-in, leave out `bearer_token_env` and `oauth`. For DeepWiki, use `https://mcp.deepwiki.com/mcp`. The old `/sse` address answers with 410.

Over MCP:

```json
{ "tool": "gateway", "input": { "action": "gateway.list", "params": {} } }
{ "tool": "gateway", "input": { "action": "gateway.add", "params": { "spec": { "name": "remote-lab", "url": "https://lab2.example.com/mcp", "bearer_token_env": "LABBY_UPSTREAM_TOKEN" } } } }
{ "tool": "gateway", "input": { "action": "gateway.add", "params": { "spec": { "name": "deepwiki", "url": "https://mcp.deepwiki.com/mcp" } } } }
{ "tool": "gateway", "input": { "action": "gateway.add", "params": { "spec": { "name": "local-tools", "command": "local-mcp-server" } } } }
{ "tool": "gateway", "input": { "action": "gateway.reload", "params": {} } }
```

Over the web API:

```json
POST /v1/gateway
{ "action": "gateway.list", "params": {} }
```

```json
POST /v1/gateway
{ "action": "gateway.update", "params": { "name": "remote-lab", "patch": { "proxy_resources": true } } }
```

To turn a web server into a local one, or the other way round, set the new field and empty the old one with `null`:

```json
{ "action": "gateway.update", "params": { "name": "remote-lab", "patch": { "command": "local-mcp-server", "args": ["--stdio"], "url": null } } }
{ "action": "gateway.update", "params": { "name": "local-tools", "patch": { "url": "https://lab2.example.com/mcp", "command": null, "args": [] } } }
```

### Where it is saved

Your servers are in `$LABBY_HOME/config.toml` (normally `~/.labby/config.toml`), as `[[upstream]]`. Labby writes only what you changed: comments and settings it doesn't know stay, except in a part that it has to write anew. Before each change it saves a copy, `config.toml.bak.*`. Single settings at the top of the file that Labby doesn't know are refused. See [Settings](../runtime/CONFIG.md).

- **Keys are never in `config.toml` or in an answer**, only the name of the variable that holds them (`bearer_token_env`). The key itself is in `.env`.
- If you change a key in `.env`, Labby connects again with the new one. If the key comes from the environment of the service, change it there and restart Labby.
- Calls that are running finish with the old connections. New ones use the new.
- Apps that asked for it hear that the list of tools has changed.
- If another change is running, yours waits up to two minutes, and then fails with `service_unavailable`. Try again.

### What an address can be

Each server has one way to connect: over HTTP (`http://` or `https://`), a command on this computer (stdio), or a Unix socket (`socket_path` and a web address for the request). Labby can also use WebSocket (`ws://`, `wss://`) from `config.toml`, but `gateway.add` and `gateway.update` refuse it for now. Addresses in your own network are fine. `0.0.0.0` and `::` aren't.

`gateway.oauth.probe`, which looks for a sign-in, is stricter: only HTTPS, without a name and password, `?` or `#`.

### Set up a new Labby with many servers

- **Before the first start:** write `$LABBY_HOME/config.toml` with `config_version = 1` and one `[[upstream]]` for each server. Use `enabled = false` for those that should be there but off. See [Settings](../runtime/CONFIG.md#your-mcp-servers). Do this only if there is no `config.toml` yet, because you would replace it.
- **Later:** start `labby mcp` and call `gateway.add` once for each server, with the settings in `params.spec`, `enabled` included. It only adds, and refuses a name that is there. To see what is there first, use `gateway.list`.

`labby server import` is for something else: it takes over the servers that your editors have set up. It can't read a file of yours. A name that it doesn't find is listed under `errors`, and the command fails.

<a id="stdio-gateways"></a>
## Run a server on this computer

A server with a `command` runs on the computer where Labby runs, and not on the one with your browser.

**Only some programs may be started:** `npx`, `uvx`, `docker`, `node`, `bun`, `python`, `python3`, `deno`, `pipx`, `dnx`, `ssh` and `claude`. Labby checks this before it saves. To allow more:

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

**Leave `disable_spawn_guard` off.** With it, any command can run.

### Over SSH

In the web page, the form for a new server lists the computers in `~/.ssh/config` of the user that runs Labby. Choose one and type the command that starts its MCP server. If the list is empty, there is no such file. By hand it looks like this:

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

### Claude Code

`claude mcp serve` makes Claude Code an MCP server. On the same computer:

```bash
claude doctor
command -v claude
labby server add claude-local \
  --command /absolute/path/to/claude \
  --arg=mcp \
  --arg=serve
labby server test claude-local
```

On another computer, go through SSH. Use a key of its own, a known-hosts file of its own, and the full path to Claude, because SSH doesn't load your usual shell settings:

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

You can make the same with `labby server add --command /usr/bin/ssh` and one `--arg` for each part. Then:

1. Try the SSH command by itself as the user that runs Labby.
2. Run `labby server test claude-remote`.
3. Use a harmless tool to check `hostname`, `whoami`, the system and the folder, so that you don't mix up two computers.

**If Labby runs as the Linux service,** these programs are locked into a sandbox, and can't see `~/.ssh`. Put the key and the known-hosts file outside that user's home and outside `LABBY_HOME`, also if they are links. Let the service's user read them, and name both in `UPSTREAM_READ_ONLY_PATHS`. `/dev/null` in the examples means: use no SSH settings. The remote command is one fixed text that begins with `exec`. Never build it from text that someone else gives you. See [what a local server can read](./UPSTREAM.md#configuration).

## Choose what agents see

Turn off what your agents don't need. For each server, you can name the tools, files and prompts that Labby passes on:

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

- **Without a list, agents see everything.** `*` stands for any part of a name.
- **With an empty list, they see nothing.** To go back to everything, remove the list, or send `null`, and not `[]`.
- What is hidden can't be used either, even by someone who knows its name.
- `expose_resources` has the server's own addresses, without `lab://upstream/{name}/`. `expose_prompts` takes the plain name or `{upstream}/{name}`. See [the exact rules](UPSTREAM.md#exposure-filtering).

```json
{ "action": "gateway.update", "params": { "name": "github", "patch": { "expose_tools": ["search_repos", "github_*"] } } }
```

```json
{ "action": "gateway.update", "params": { "name": "github", "patch": { "expose_tools": null } } }
```

To give some agents a smaller set of servers, skills and files, use a loadout. See [Skills and loadouts](../guides/SKILLS_AND_LOADOUTS.md).

To work on the loadouts and addresses of a Team, name the Team: with the header `x-labby-team-id` over the web API, `params.team_id` over MCP, or `--team-id` in a command. See [choosing for whom you act](../access-control/MULTI_USER_AUTHORITY.md#selecting-the-authority-context).

## Save room with Code Mode

With many servers, the list of tools alone can fill an agent's memory. Code Mode gives the agent one tool in place of hundreds. The agent searches for what it needs, and writes a small script that uses it.

| Tool | What it does |
| --- | --- |
| `codemode` | Runs one JavaScript function in a sandbox. In it, the agent searches with `codemode.search()` and `codemode.describe()`, and then calls tools. Needs `lab` or `lab:admin` |
| `codemode_read` | The same, but only for tools that say that they just read and destroy nothing. `lab:read` is enough. On by default |
| `codemode_ui` | The same as `codemode`, and shows what happened on a card in the chat. Off by default (`mcp_ui_enabled`) |

While it is on, agents see these, and not the single tools. What you hide from a server stays hidden here too.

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

The settings, with their defaults:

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

- **`read_tool_enabled = false`** takes away `codemode_read`. That makes sense if you are alone and nobody has a `lab:read` key. Someone who has only that can then not use Code Mode at all. It counts at once.
- **Search** covers all kinds and your whole library by default. An empty list turns that part off. `personal_labby` is the only source: your skills and artifacts, and the skills of your servers. Everyone finds only what they may use. A change counts at the next search.

Over HTTP and MCP:

```json
{ "action": "gateway.code_mode.get", "params": {} }
```

```json
{ "action": "gateway.code_mode.set", "params": { "enabled": true, "trace_params": true, "result_shape_policy": "truncate", "timeout_ms": 5000, "max_log_entries": 100 } }
```

Leave out what shouldn't change. The `gateway` tool stays there at Labby's main address while Code Mode hides the others. A server's own old `code_mode` settings are read once and then dropped, and `gateway.update` refuses them.

This is what an agent sends:

```json
{ "code": "async () => { const matches = await codemode.search(\"github issues\"); const docs = await codemode.describe(matches.results[0].path); return { docs, issues: await codemode.github.search_issues({ q: \"repo:dinglebear-ai/labby gateway\" }) }; }" }
```

A tool's ID is `<upstream-name>::<tool-name>`. An ID that isn't right gives `invalid_code_mode_id`. If a server doesn't say what a tool takes, or that is too large, it shows as `unknown`.

Each script runs in QuickJS, in a process apart from Labby, without Node or Deno, with an empty environment and a temporary folder. It can't reach Labby directly. Each call goes back to the gateway, which checks it like any other. See [Code Mode](../dev/CODE_MODE.md).

### Limits

| Setting | What it can be |
| --- | --- |
| `code_mode.timeout_ms` | `1..=300000`. After that, the script is ended |
| `code_mode.result_shape_policy` | `"off"` or `"truncate"` |
| `code_mode.max_response_bytes` | `1024..=1048576` |
| `code_mode.max_programmatic_response_bytes` | `0` for none, or `1024..=4194304`. See [larger results for programs](../dev/CODE_MODE.md#programmatic-response-budgets) |
| `code_mode.max_response_tokens` | `256..=256000` |
| `code_mode.token_estimate_divisor` | `1..=64` |
| `code_mode.max_log_entries` | `1..=100000` |
| `code_mode.max_log_bytes` | `1..=104857600` |

One script can make 512 calls, or up to 2048 if you change that.

`"truncate"` cuts only the final result, and not what the script itself works with. The full result isn't kept, so save large ones with `writeArtifact()`. **It doesn't remove secrets.**

### Look at what a script did

`codemode_ui` shows its card at `ui://lab/code-mode/codemode`, and the last runs are at `ui://lab/code-mode/history`. Both only show. Each call has its server, tool, result, time, kind of error and the form of the answer, and its inputs without secrets. `code_mode.trace_params = false` leaves the inputs out. The list is in memory only and gone after a restart, so don't use it as a record.

## Labby's cards in a chat

Labby can show cards of its own in apps that can display them (MCP Apps). **They are opt-in:** all of them default to `false`. Code Mode itself is on.

| Card | Setting | What it shows |
| --- | --- | --- |
| App manager, `ui://lab/apps/manage` | `mcp_apps.manager` | Switches for the other cards |
| Skill library | `mcp_apps.skill_library` | Your skills |
| Gateway status, `ui://lab/gateway/status` | `mcp_apps.gateway_status` | Your servers, what they offer and what is wrong (`gateway_status`) |
| Labby's log | `mcp_apps.server_logs` | The log |
| Add a server, `ui://lab/gateway/add-server` | `mcp_apps.add_server` | A form that tests and adds a server (`add_server`) |
| Settings, `ui://lab/settings/editor` | `mcp_apps.settings` | Labby's settings (`settings`) |
| What a script did | `code_mode.mcp_ui_enabled` | See above |

- The tool `mcp_app` is always there at Labby's main address, also without a card, so you can turn things on again. Looking needs `lab`, and changing `lab:admin`. It isn't offered at protected addresses.
- The cards for status, adding a server and settings need `lab:admin`. They do the same as `gateway.list`, `gateway.test`, `gateway.add` and the `setup` service, with the same checks.
- The settings card never shows secrets. If someone else changed a setting meanwhile, yours is refused and doesn't overwrite it. What the environment decides is shown, and can't be changed there.
- **If a card doesn't appear,** connect the app again, because some keep the first list. At a protected address, the `gateway` service and the action it needs have to be allowed. Also check `labby --version`: new code on your disk doesn't change a running Labby.

These switches don't touch the cards of your own servers. Those work when the server really has the page, `proxy_resources` is on and `expose_resources` lets it through. If two tools have the same name, or the page is missing, they are refused.

## Watch your servers

The Servers page (`/gateways/`) shows all your servers, also those that are off. Each button at the top shows the servers it counts:

| Button | Servers |
| --- | --- |
| All | All of them, on or off |
| Connected | Connected, and nothing is wrong. A server that Labby is still reading counts here too |
| Needs attention | Connected, but something needs your attention |
| Offline | On, and not connected |

A server that is off, or that nobody has checked yet, counts only under All. You can filter by name, address, command and how it connects, and `/` jumps to that field. **Reload all** restarts the ones you see that are on.

A server's own page says what to check when something failed: the key, the rights of the account, whether the server runs, or the address. **Technical details** has the whole message. "Could not connect to" means that Labby didn't reach it at all.

If you see one of these, the server's tools still work, but something else is missing:

| Code | What it means |
| --- | --- |
| `prompts_unavailable` | The server failed to list its prompts, or took too long |
| `resources_unavailable` | The same for its files |

A server that has no prompts or files doesn't cause these, so something is really broken. Connect it again to retry.

### Zero, or unknown?

`capability_observation` tells you whether a server really offers nothing, or Labby hasn't seen it yet. Each of `tools`, `resources`, `prompts` and `skills` has a `state`, and how many were found and are offered:

| State | What it means |
| --- | --- |
| `known` | Labby has looked. 0 really is 0 |
| `unknown` | Labby hasn't looked yet |
| `stale` | It is from an earlier connection |
| `failed` | Looking failed. That doesn't mean that there is nothing |

Use this, and not the older plain numbers, which are 0 in all these cases. `gateway.list`, `gateway.server.get`, `gateway.get` and `gateway.mcp.list` show what Labby knows, and `gateway.status` with refresh looks again. For a server that each person signs in to, you see your own numbers (`scope` is `credential`), and never another person's. `server_name`, `server_version` and `protocol_version` are what the server says about itself.

### Restart a server

`gateway.mcp.restart` ends one server's connection and starts it again. It changes no settings. If it takes longer than 20 seconds, you get `{completed: false}`, and it goes on by itself. If a restart is already running, you get `{completed: false, in_flight: true}`.

If the server doesn't come back, the restart still counts as done: the answer has `connected: false` and the reason in `last_error`. Its tools stay in the list, and the next call tries again. The restart itself fails only if the server is unknown or off, the settings changed meanwhile, old programs couldn't be ended, or the server asked Labby to [wait](./UPSTREAM.md#rate-limits-http-429) (`rate_limited`).

### End leftover programs

`gateway.mcp.cleanup` ends programs that Labby started and that are still running. So do a restart, and turning a server off with `cleanup`. **Labby ends only what it can prove it started.** It keeps a note of each program in `config.runtime.json`, and never goes by names or commands, so nothing else is touched.

- `dry_run` shows what it would end.
- `aggressive` also ends programs that those have started and that went their own way.
- Another running Labby that uses the same settings keeps its programs.
- This works only on Linux. Elsewhere, and for programs without a complete note, end them by hand.

### Who is connected to Labby?

```json
{ "action": "gateway.clients.list", "params": {} }
```

This shows the apps that have recently asked Labby what it offers: a tag for the person, the app's name and version, how it connects and when. It isn't a list of who is there right now. **The name and version are what the app says about itself**, so don't trust them. `authorized_client_id` comes from the sign-in and can be trusted.

`network_origin` is the app's address, or `local`. Behind a reverse proxy, you see the proxy's address, unless `api.trust_forwarded_headers = true`. Then it is the first one in `X-Forwarded-For`, which an app can make up. The list has a fixed length, and the oldest entries drop out.

## Give a server an address of its own

With a protected route, a server gets a public address with a sign-in, such as `https://mcp.example.com/syslog`. Labby handles the sign-in, and passes on only what is allowed. Your server itself stays private.

A route leads to one of three things:

- **an address in your network**, such as `http://node.internal.example:3100/mcp`:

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

- **one of your servers in Labby**, by its name:

  ```toml
  [[protected_mcp_routes]]
  name = "axon"
  enabled = true
  public_host = "mcp.example.com"
  public_path = "/axon"
  upstream = "axon"
  scopes = ["mcp:read", "mcp:write"]
  ```

  Labby then uses that server's address, headers and key. If it needs a sign-in, Labby uses the shared one (`gateway`), so sign in to it first. The server has to have a web address. For a local one, use the third way.
- **a [loadout](../guides/SKILLS_AND_LOADOUTS.md#give-a-loadout-an-address)**, or a set of servers (`gateway_subset`). These change only when Labby restarts.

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

Over HTTP and MCP:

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

In the web page, the form for a server has a field for its protected address. It uses your public MCP address (`LABBY_MCP_GATEWAY_URL` or `[public_urls].mcp_gateway`, or else Labby's own), which has to be HTTPS. If another address already has the server's name, change it on the Protected routes page.

You can also send a server and its address in one go: `gateway.add` and `gateway.update` take a `protected_route`, with `{ "operation": "upsert", "route": { ... } }` or `{ "operation": "remove", "name": "route" }`. Either both are saved or neither. This doesn't work for a Team's addresses.

| Field | What it is |
| --- | --- |
| `name` | Your name for it |
| `enabled` | Whether it works. Default `true` |
| `public_host` | The public name, with a port if needed, such as `mcp.example.com` or `mac.example.ts.net:5300`. No `https://` and no path. With a port, only requests to that port count |
| `public_path` | The path, such as `/syslog`. Paths that Labby needs itself, like `/.well-known/*` or `/v1/*`, are refused |
| `upstream` | One of your servers, by name. Not together with `backend_url` |
| `backend_url` | The full address in your network. Without a path, `/mcp` is added. An address on this computer is refused: add that server to Labby and use `upstream` |
| `backend_mcp_path` | Old. Put the path in `backend_url` |
| `scopes` | What a token has to allow. Default `mcp:read` and `mcp:write` |
| `health_path` | A path that the test calls |
| `target.project_id` | For a set of servers: the Project that decides who may use it. When you change the route and leave this out, it stays. `--clear-project-id` removes it |

A token is good for exactly `https://<public_host><public_path>`, and for nothing else.

If a local server can't run twice at the same time, set `MCP_UPSTREAM_RELAY_MODE=pooled` in its `[[upstream]].env`. All apps then share one connection, and the server can't use what a single app offers it.

### Put your proxy in front

The public address has to lead to Labby, and not to your server. Your proxy has to:

- pass on `Host` as it is, and set `X-Forwarded-Proto`
- pass on `Authorization`, `Accept`, `Content-Type`, `Mcp-Protocol-Version` and all other `Mcp-*` headers
- pass data on at once, without collecting or compressing it
- keep connections open for a long time
- leave the path alone

**SWAG or nginx:**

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

The second block matters too. If SWAG already has a place for sign-in information, make sure that it doesn't catch `/.well-known/oauth-protected-resource/syslog`.

**Traefik:** use no compression or buffering here, and long timeouts.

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

**Cloudflare Tunnel, Tailscale Funnel, Pangolin and others:** lead the public name to Labby, and keep the path, `Host` and `X-Forwarded-Proto`. Turn off anything that collects or compresses data, or that ends quiet connections early.

### Check that it works

Before you save, `labby route test` checks the settings and the server behind them (**Test** in the web page). Afterward, this checks the public address from outside (**Smoke**):

```bash
labby doctor proxy --app-url https://lab.example.com --mcp-url https://mcp.example.com --route /syslog
```

To look closer:

```bash
BASE=https://mcp.example.com
ROUTE=/syslog
TOKEN=<lab-oauth-access-token-for-this-resource>
```

**1. The sign-in information is there.**

```bash
curl -i "$BASE/.well-known/oauth-protected-resource$ROUTE"
```

You should see `200`, your address as `resource`, Labby in `authorization_servers`, and your scopes in `scopes_supported`.

**2. Without a token, you are asked to sign in.**

```bash
curl -i -X POST "$BASE$ROUTE" \
  -H 'Content-Type: application/json' \
  -H 'Mcp-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: server/discover' \
  --data '{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"curl","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}'
```

You should see `401` and `WWW-Authenticate: Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/syslog"`.

**3. With a token, it answers.** Get one for exactly this address from the server in step 1.

```bash
curl -i -X POST "$BASE$ROUTE" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'Mcp-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: server/discover' \
  --data '{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"curl","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}'
```

You should see `2026-07-28` and the older versions that Labby understands.

**4. It lists the tools.**

```bash
curl -i -X POST "$BASE$ROUTE" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'Mcp-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: tools/list' \
  --data '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"curl","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}'
```

**5. It tells you about changes.**

```bash
curl -i -N -X POST "$BASE$ROUTE" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: text/event-stream' \
  -H 'Mcp-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: subscriptions/listen' \
  --data '{"jsonrpc":"2.0","id":3,"method":"subscriptions/listen","params":{"notifications":{"toolsListChanged":true,"resourcesListChanged":true,"promptsListChanged":true},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"curl","version":"0"},"io.modelcontextprotocol/clientCapabilities":{}}}}'
```

The stream first confirms what you asked for. Later messages carry the ID of your request. Ending the request ends it.

**6. What is off or unknown gives nothing away.**

```bash
curl -i "$BASE/.well-known/oauth-protected-resource/disabled"
curl -i -X POST "$BASE/disabled" -H 'Content-Type: application/json' --data '{}'
curl -i "$BASE/.well-known/oauth-protected-resource/not-a-route"
curl -i -X POST "$BASE/not-a-route" -H 'Content-Type: application/json' --data '{}'
```

None of these answers may have an `Mcp-Session-Id`, or the address of your server, a private IP or the name of a variable.

### What the errors mean

| Answer | What it means |
| --- | --- |
| `401` | The app's own token is missing, old or for another address |
| `502`, `bad_gateway` | The server behind refused Labby's key. The message says what to fix |
| `502`, `oauth_needs_reauth` | Labby has to sign in to that server again |
| `429`, `rate_limited` | The server asked to wait. `Retry-After` says how long |

Labby's own token (`LABBY_MCP_HTTP_TOKEN`) is for managing Labby. Don't use it in apps for these addresses. The app's token is never passed on to your server.

If connecting to your server takes long, raise `LABBY_PROTECTED_MCP_CONNECT_TIMEOUT_SECS` (`10` seconds by default). Streams that are open aren't cut by it.

### If you still use the old variables

Early versions used `MCP_<SERVICE>_URLS` and `MCP_<SERVICE>_BACKEND`. Replace

```bash
MCP_SYSLOG_URLS=https://mcp.example.com/syslog
MCP_SYSLOG_BACKEND=http://node.internal.example:3100/mcp
```

with

```bash
labby route add syslog \
  --public-host mcp.example.com \
  --public-path /syslog \
  --backend-url http://node.internal.example:3100/mcp
```

The service's name becomes `name`, the public address `public_host` and `public_path`, and the backend `backend_url`.

## Servers that need a sign-in

Some servers want you to sign in with your account there. Set them up with [`[upstream.oauth]`](../runtime/CONFIG.md#upstream-oauth-authorization_code--pkce) ([how it works](./UPSTREAM.md#upstream-oauth-authorization_code--pkce)), and then sign in:

```bash
labby server auth login --no-browser chrome-devtools
labby server auth login chrome-devtools --wait
labby server auth status chrome-devtools
labby server auth logout chrome-devtools
```

```json
{ "tool": "gateway", "input": { "action": "gateway.oauth.start", "params": { "upstream": "chrome-devtools" } } }
{ "tool": "gateway", "input": { "action": "gateway.oauth.status", "params": { "upstream": "chrome-devtools" } } }
{ "tool": "gateway", "input": { "action": "gateway.oauth.clear", "params": { "upstream": "chrome-devtools" } } }
```

This signs in the whole Labby (`gateway`), so the web page, the commands and MCP all mean the same account. An address that leads to such a server works only after this.

With `labby mcp`, a browser opens when the sign-in is first needed. Labby waits for the answer on this computer, on any free port. If the provider needs a fixed one, set `LABBY_STDIO_OAUTH_CALLBACK_PORT`. You also need `LABBY_OAUTH_ENCRYPTION_KEY`.

These are the web routes:

| Method | Path | What it does |
| --- | --- | --- |
| `POST` | `/v1/gateway/oauth/start` | Starts a sign-in for the whole Labby. Send `{ "upstream": "<name>" }` and get `{ "authorization_url": "..." }` |
| `GET` | `/auth/upstream/sign-in/{id}` | Where a [sign-in link](UPSTREAM.md#sign-in-links) leads. Only the person it is for can use it, or an admin for the shared one |
| `GET` | `/auth/upstream/callback` | Where the provider sends the browser back. Ends at `/gateway/oauth/result?upstream=<name>&status=<ok\|fail>` |
| `GET` | `/v1/gateway/oauth/status?upstream=<name>` | `{ "authenticated": bool, "upstream": "<name>", "expires_within_5m": bool }` |
| `POST` | `/v1/gateway/oauth/clear?upstream=<name>` | Signs out. Calls that are running may fail, so check what they did before you repeat them |

There are also `upstreams`, `probe` and `google/revoke` under `/v1/gateway/oauth`. They need `lab:admin` and the right to manage Labby, and from a browser the CSRF token.

What protects the sign-in: the `state` in the answer says which server and person it is for, works once and runs out. A personal sign-in has to come back in the same person's browser. The shared one needs no session.

### What happens to keys and sign-ins

- A key you send with a change is saved together with it, or not at all. Servers that use it connect again.
- `gateway.reload` connects again and reads `.env` anew. It deletes no sign-ins. What came from the environment of the service stays until you restart it.
- Signing out deletes the stored sign-in, and ends its connections. A late answer from the provider can't bring it back.
- Sign-ins that can't be renewed are removed within a minute of running out.

## How it works inside

This part is for people who work on Labby.

### What happens when you change something

1. Labby reads and checks the settings.
2. It writes `config.toml`, first to a temporary file beside it, and then renames that.
3. It builds the new set of connections, without blocking other changes.
4. It swaps the old set for the new one.
5. Code Mode looks at the servers again at the next call.
6. Apps hear about it if what they see has changed.

Labby doesn't connect to every server at once. It does so when a search, a call or a test needs it. Search has no index to rebuild. If it shows old tools while calling works, the list is old, and not the server.

The log says when a change begins, each step (`config_write`, `pool_build`, `swap`, `notify`), and how it ended and how long it took, without secrets.

### Who counts as the owner on this computer

`labby mcp` by itself runs as the user who owns `$LABBY_HOME`, and nobody can reach it over the network. So Labby lets it manage servers, even before accounts are set up. This has limits:

- It holds only for stdio. Over HTTP, also on this computer, you have to sign in, because any program can connect there.
- For a Team, you still need to be a member.
- If a Labby is already running, `labby mcp` passes everything on to it, and that Labby's rules count.

`labby server add`, `enable` and `disable` always need a running Labby. See [which Labby a command works on](../design/REMOTE_GATEWAY_TARGET.md). A program that can't start `labby serve` can use `labby mcp` instead.

### Commands, and the Labby that runs

There should be one Labby that runs all the time, `labby serve`. Commands and `labby mcp` talk to it, so that everyone sees the same:

1. If you named a Labby (`CLAUDE_PLUGIN_OPTION_SERVER_URL`, then `LABBY_SERVER_URL`), they use that one. If it fails, you get the error, and they don't use this computer instead.
2. Otherwise they look for one here, first on this computer's own address and then at `LABBY_MCP_GATEWAY_URL` and `LABBY_PUBLIC_URL`.
3. Only if none answers, they work on the files here.

If you change `config.toml` yourself, the running Labby notices. With `LABBY_CONFIG_WATCH=0` it doesn't, and you have to restart it or send it `SIGUSR1`. From another computer, set `LABBY_SERVER_URL` and `LABBY_MCP_HTTP_TOKEN`. See [the variables](../runtime/ENV.md).

Step 3 is built only when it is needed, so a command that reached a Labby never opens the files here (`LazyGatewayManager`). `labby mcp` uses the same search (`crate::live_gateway::detect()`) and then only passes messages on (`BridgeServerHandler`).

### How Code Mode learns what your servers offer

**In a command that works alone:** from a file, `$LABBY_HOME/cache/codemode-catalog.json`. An entry counts for six hours and only for the same settings. Labby connects to the servers that are missing, a few at a time (`[gateway] upstream_discovery_concurrency`, 3 by default, or `LABBY_UPSTREAM_DISCOVERY_CONCURRENCY`), for at most half of `[code_mode] timeout_ms`. Servers with a sign-in are asked every time and never kept. One that fails or is too slow is left out of this run, with a warning. If none is left, the run fails with `upstream_connect_error`, or with `rate_limited` if all of them asked to wait. An old file changes only what is suggested, and never what a call does.

**In a running Labby:** once any server has tools, a run waits only for servers it is the first to ask, up to [their time limit](UPSTREAM.md#discovery). Known ones are checked for 250 ms, and the rest happens in the background. After three failures, a server is asked again after 30 seconds, and then at most every 60. While no server has any tools, all are tried, and if none works the run fails.

### Restarts and leftover programs

A restart holds only its own server's lock, so it never blocks other changes. Labby's note about a program has its ID, its group, when it started, and which Labby started it. It is ended only if the ID still belongs to the same program, it still leads its group, its Labby is this one or gone, and no other server uses it. The `local_*` fields in the answer are always 0. The code is in [owned processes](../../crates/labby-gateway/src/gateway/runtime/owned_process.rs).

### Other details

- A server that each person signs in to shows each person only their own connection and error.
- A Unix socket that isn't there or is too slow counts as a failed server like any other. The log has `transport = "unix_socket"` and not the path. With `auto_reconnect`, Labby tries again in the usual way.
- The list of templates (`resources/templates/list`) leaves out servers that each person signs in to. Their files are listed. That list counts for 60 seconds, and for another 60 while Labby asks again.
- The first `tools/list` at a protected address looks at the servers it allows, so that it isn't empty. One that fails is logged, and the others show.
- The web page's words for errors are in the [gateway adapter](../../apps/web/lib/server/gateway-adapter.ts). A card on Home shows up to eight lines, and the server's page all of it.
- A save that has begun can't be stopped. The form waits for it, and asks before you lose changes.
- For Code Mode, the log of `list_tools` has `visibility_mode`, `hide_raw_tools`, `manager_code_mode_enabled`, `process_code_mode_enabled`, `suppressed_builtin_tool_count`, `page_tool_count` and `has_next_cursor`. Labby's own services log `in_process.list_tools.start` and `in_process.list_tools.finish` with `tool_count`. Turning it on or off logs `code_mode.process_enablement` with `previous_enabled` and `enabled`.
- "Destructive" in Labby means that data could be lost for good. Signing out, turning a server off and ending a program that can start again aren't that. They still need an admin.
- `/v1/palette/execute` runs a tool for the web page, with all checks. There is no way to call any address you like through Labby.
