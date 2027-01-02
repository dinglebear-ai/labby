---
title: "How Labby works with the servers behind it"
created: "2026-07-30"
updated: "2027-01-02"
---

# How Labby works with the servers behind it

Labby connects to your other MCP servers and offers their tools, resources and prompts in one place, behind one sign-in. Your apps connect only to Labby.

This page is the full reference: every setting of a connected server, how signing in to one works, and what Labby does when one is slow, full or down. To add your first server, start with [Connect your MCP servers](./GATEWAY.md).

In the settings file, a connected server is an `[[upstream]]` entry. "Upstream" is the usual word for a server behind a gateway, so this page and Labby's messages use it too.

What an app sees depends on one switch:

- With Code Mode on (`[code_mode].enabled = true`), an app gets the `codemode` tool, and scripts find and call the servers' tools through it. See [Save room with Code Mode](./GATEWAY.md#save-room-with-code-mode).
- With Code Mode off, each server's tools are listed next to Labby's own, and an app calls them by name.

You can also give one server an address of its own, with Labby's sign-in in front of it. Labby then passes the whole server on and mixes nothing in. See [Give a server an address of its own](./GATEWAY.md#give-a-server-an-address-of-its-own).

For people who work on the code: the connections live in `crates/labby-gateway/src/upstream/`, and `crates/labby/src/dispatch/upstream.rs` adapts them to Labby. Over HTTP, `/v1/gateway` manages servers and `/v1/palette/execute` makes single, checked calls.

## Receipts from the launcher

`POST /v1/palette/execute` needs a sign-in. Its answer has a receipt with an `executionMode`:

- `exact`: a tool of a connected server, called after its description was checked.
- `labby_action`: one of Labby's own actions.

It says which way the launcher took. It doesn't say how the tool works inside, which model was used or how often something was tried again, and it isn't a lasting record. Use the request ID to match a call with the log, as before. Older versions of Labby may leave the field out.

## Add a server

Use `labby server add` and `labby server set`. They check what you enter and the running Labby picks the change up.

To edit the files yourself while Labby is stopped, find its folder first: `LABBY_HOME` if that is set, otherwise `~/.labby`. Change only the `config.toml` there, put tokens in the `.env` beside it, and start `labby serve` as usual. Labby doesn't read a second settings file from an XDG folder or from the folder you are in.

Then this happens:

1. Labby reads the names of your enabled servers at startup, without connecting to them.
2. It connects to a server the first time something needs it: a Code Mode search or call, a direct tool call, or a test you start.
3. From then on that server's tools are in Labby's list.
4. Your apps get the whole list, however they connect to Labby.

A server that each person signs in to is different. Labby asks it for its tools only for a known person with a stored sign-in, so that nobody sees a list made for somebody else.

Your apps connect to Labby in one of two ways, and never to the servers themselves:

- `labby mcp` for apps that start a program, such as Claude Desktop
- `labby serve` for apps that connect to an address, over the network or through a Unix socket

Labby checks now and then whether a connected server still answers. A check that gets no answer doesn't stop a call that is running. Labby waits until that server's calls are finished before it connects again, and lets no new call start meanwhile, so none lands on the connection being replaced. The failed check stays visible, and calls to other servers don't hold anything up. Changes you make yourself follow their own rules.

## Configuration

Each server is one `[[upstream]]` entry in `config.toml`.

### A server with an address

```toml
[[upstream]]
name = "remote-lab"
url = "https://lab2.example.com/mcp"
bearer_token_env = "LABBY_UPSTREAM_TOKEN"
proxy_resources = true
expose_tools = ["search_repos", "github_*"]
```

### Unix-Socket Upstream

A server on the same computer can listen on a Unix socket, which is a file and not a network port. It speaks the same protocol as a server with an address. `socket_path` says where to connect. `url` gives the path of each request and the host name to send with it.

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

Socket files work on Linux and macOS. Linux can also use a name without a file, written with `@`, such as `socket_path = "@cortex-mcp"`. Labby and the server must see the same socket, directly or through a shared folder. A socket works only inside one computer. To reach another one, over Tailscale too, use an address.

Only the connection differs from a server with an address. The socket carries plain HTTP, even when `url` says `https`. The host in `url` becomes the `Host` header, and only the path and query are sent: `http://cortex.local/mcp?tenant=infra` becomes `POST /mcp?tenant=infra`.

The same limits apply as over the network: the size of answers and events, the time for a request and for a first connection, one try with the older `initialize` when `server/discover` isn't known, tokens or a sign-in, your own headers, passed-on notifications, and cancelling. Labby doesn't follow a redirect over a socket.

If a socket fails, only that server is affected. Labby marks it as not working, keeps a `last_error` without secrets, and goes on with the others. With `[gateway].auto_reconnect = true` it tries again on the same schedule as for other servers without a personal sign-in. Log lines say `transport = "unix_socket"`, the `kind` of failure and how long it took, and leave out the path of the socket.

### Stdio Upstream

Labby can also start a server itself, as a program on its own computer, and talk to it through its input and output. That is called stdio.

```toml
[[upstream]]
name = "local-server"
command = "my-mcp-server"
args = ["--port", "5000"]
proxy_resources = false
```

The program runs on the computer where Labby runs. To add or test one you have to be an admin, and the command has to pass Labby's check of what it may start. That doesn't count as destructive, because a program that can be started again loses nothing. Apps must go by the flags in the generated action list. See [Run a server on this computer](./GATEWAY.md#run-a-server-on-this-computer).

**What the program can read**

When Labby runs as the host service on Linux, every such program is locked in. It gets a temporary folder of its own, and can only read the system's files, its own program and the safe full paths among its arguments. It can't read Labby's folder, your keys and settings, `/proc`, or another server's temporary folder. Of `/dev` it only gets `/dev/null`. On other systems, Labby refuses to start the program when this lock is required.

Only the host service requires the lock. Started any other way, on Linux or elsewhere, Labby starts the program without it, and **the program can read whatever the account that runs Labby can, also `LABBY_HOME` and the secrets file in it**. Run only servers you trust there. [Doctor](./DOCTOR.md) reports this as `stdio:file-isolation`.

The lock uses Landlock, which is part of Linux. If your system doesn't have it, you can set `LABBY_STDIO_SANDBOX_BACKEND=bubblewrap` for the service. That needs `/usr/bin/bwrap` and user namespaces without root. Bubblewrap gives the program the same files and no more, keeps it apart from other programs, and leaves the network open so that it can reach its service. It starts in a folder that was allowed, or in `/`. If the lock you chose is missing or fails, the connection stops. Labby never switches to the other one by itself. See also [what Bubblewrap needs from the service](#bubblewrap-service-permissions).

**Allow more folders**

Name extra folders in the server's `env` table:

```toml
[[upstream]]
name = "filesystem"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/srv/data"]

[upstream.env]
UPSTREAM_STATE_DIR = "/var/lib/labby-upstreams/filesystem"
UPSTREAM_READ_ONLY_PATHS = "/srv/data"
```

- `UPSTREAM_STATE_DIR` is one folder the program may read and change. It must exist, be a full path, and not be inside `LABBY_HOME` or the home folder of the service's user. If a package runner needs a place for its downloads, point its own setting (such as `npm_config_cache`) at the same folder.
- `UPSTREAM_READ_ONLY_PATHS` is a list of full paths that it may only read, written like `PATH` on your system. They must exist too.

Labby refuses your home folder, its own folder, and folders with keys such as `.ssh`, `.aws`, `.gnupg`, `.config` and `.labby`. The same goes for full paths among the arguments. Allow only the folder the server needs, and think about it as carefully as about the command itself: each one gives the program more to read or change.

For SSH, keep the key and the known-hosts file outside those folders, in files that belong to the service, name them in the command, and turn off reading `~/.ssh/config`. Put the remote command in one argument together with its options, so that its path isn't taken for a local one. See the [SSH examples](./GATEWAY.md#run-a-server-on-this-computer).

**When Labby stops**

Labby also stops the programs it started, both as `labby serve` and as `labby mcp` on its own. It first closes the program's input, then sends `SIGTERM` and then `SIGKILL` to it and everything it started. This takes about 11 seconds at most, also when a tool is still running. If Labby itself is killed with `SIGKILL`, it can't do this.

### Every setting

Each goes inside the `[[upstream]]` entry.

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | string | yes | The server's fixed name. Code Mode, skills, stored sign-ins and addresses all use it. Use it only once, with plain letters, digits, `-`, `_`, `.`. With `proxy_skills`, only lowercase letters, digits, and hyphens inside the name. |
| `display_name` | string | no | The name people see in the web console. It changes nothing else: calls, tool names and permissions go by `name`. 1-80 characters, one line. |
| `lifecycle` | string | no | How Labby says hello. `auto` (default) tries `server/discover`, and then the older `initialize` if the server shows that it doesn't know the first, for example with the code `-32601` (method not found). If it answers `initialize` with that code too, Labby says that it knows neither. `initialize` always starts with the older way, for servers that quit when they get a request they don't know. |
| `transport` | string | Unix socket only | `http`, `websocket`, `stdio`, or `unix_socket`. If you leave it out, Labby tells the first three apart by `url` and `command`. |
| `url` | string | HTTP/WebSocket/Unix | The server's address. For `unix_socket`, the path of the requests and the `Host` to send. |
| `agent_host_url` | string | no | HTTP only. Where the agents of a linked Labby are, if the path of its `url` neither ends in `/mcp` nor is under `/mcp/`. See [Linked Labbys](./AGENT_HOST.md#linked-labbys). |
| `socket_path` | string | Unix socket | The socket file, or a name with `@` on Linux. |
| `headers_env` | table | no | HTTP and Unix socket: header names, each with the name of an environment variable. If a value is missing, empty or not allowed, Labby doesn't connect. `Authorization` isn't allowed. See [headers from the environment](#environment-backed-http-headers). |
| `headers` | table | no | Your own headers for HTTP and Unix sockets. `Authorization` isn't allowed: use `bearer_token_env` or a sign-in. |
| `command` | string | stdio | The program to start. |
| `args` | string[] | no | Its arguments. |
| `env` | table | no | Environment variables for the program. |
| `secret_env` | table | no | Stdio only. Secret environment variables for the program, each with the name under which Labby stores the value in `.env`. Nobody can read the values back. See [secret stdio environment values](#secret-stdio-environment-values). |
| `bearer_token_env` | string | no | The name of the variable with the token, not the token itself. If you set it, the variable must have a value. |
| `proxy_resources` | bool | no | Pass on this server's resources. Default: `true`. When `false`, reading `lab://upstream/<name>/...` says that the resource is unknown. |
| `proxy_prompts` | bool | no | Pass on this server's prompts. Default: `true`. When `false`, they are neither listed nor readable, on any of Labby's addresses. |
| `proxy_skills` | bool | no | Pass on this server's [skills](#skills-from-your-servers). Default: **`false`**, unlike the other `proxy_*` settings. |
| `proxy_apps` | bool | no | Show this server's widgets (`ui://`) and A2UI pages (`a2ui://`) in your apps. For a server you add now: **`false`**. An older entry without this key keeps its widgets (`true`). Labby always writes the key. Requires `proxy_resources`. See [MCP App trust](../surfaces/MCP.md#upstream-mcp-app-trust). |
| `share_with_members` | bool | no | Let people who aren't admins use a server that runs with your access. Default: `false`. Refused on a server where each person signs in on their own. See [Who may use an upstream](#who-may-use-an-upstream). |
| `expose_tools` | string[] | no | The tools to show, as exact names or patterns with `*`. An empty list shows nothing. Leave the key out to show all. See [Exposure Filtering](#exposure-filtering). |
| `expose_resources` | string[] | no | The same for resources, by the server's own addresses. |
| `expose_prompts` | string[] | no | The same for prompts, as `name` or `{upstream}/{name}`. |
| `expose_skills` | string[] | no | The same for skills. |

### Who may use an upstream

Some servers act with the access of the person who set Labby up, whoever makes the call:

- a local command (stdio) or a Unix socket;
- an HTTP or WebSocket upstream with `bearer_token_env`, `headers`,
  `headers_env`, or a `url` with a user name or a query in it;
- an upstream with an unattended OAuth grant, or one that uses the central Google
  sign-in (`oauth.credential.source = "google_provider"`), which is one account
  for everybody.

Only admins (`lab:admin`) can use these, until you share one with everyone who may sign in to Labby, with `share_with_members = true`:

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
- Local use without sign-in: the CLI, stdio, and an open loopback listener. Your own token has `lab:admin`, so nothing changes if you are the only one who uses Labby.

An agent that an administrator starts on the [agent host](./AGENT_HOST.md) uses
what the administrator does. An MCP client keeps the scopes it was granted: an
administrator's client that holds `lab` without `lab:admin` has to sign in again
and ask for `lab:admin` to use upstreams that are not shared.

If you leave `transport` out, Labby goes by `url` or `command`. For a Unix socket you always have to write `unix_socket`, with both `socket_path` and an HTTP(S) `url`, and without `command`.

### Where the settings live

Labby looks for each value in this order: the environment it was started with, the `.env` in its folder, the `config.toml` there, and then the built-in default. The folder is `LABBY_HOME`, or `~/.labby` if that isn't set.

A token that was already in the environment when Labby started counts until Labby stops. Tokens from the `.env` file are read when Labby connects. If you change one through Labby, it reconnects the servers that use it. If you edited the file yourself, `gateway.reload` reconnects them. Neither replaces a value from the environment. If saving a token or setting fails, Labby puts back only that one key in `.env`.

A typical setup, in `$LABBY_HOME/config.toml` (normally `~/.labby/config.toml`):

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

And in `$LABBY_HOME/.env` (normally `~/.labby/.env`):

```bash
LABBY_UPSTREAM_TOKEN=replace-me
LABBY_MCP_HTTP_TOKEN=replace-this-too
```

### What Labby refuses

Labby checks each entry before it connects. At startup it skips one that isn't right and logs a warning. When you add or change a server through Labby, it refuses the change and writes nothing.

| What is wrong | What happens |
|-----------|--------|
| The name is empty | Skipped |
| The name is used twice | At startup the first one counts, with a warning. A change through Labby is refused |
| The name contains `/`, `?`, or `#` | Skipped |
| The address doesn't fit the chosen `transport` | Skipped |
| The address means "every network card" (`0.0.0.0`, `::`) | Skipped |
| `socket_path` without `transport = "unix_socket"` | Skipped |
| A Unix socket without `socket_path` or an HTTP(S) `url` | Skipped |
| A socket name with `@` on a system other than Linux | Skipped |
| A header's name or value isn't allowed, or sets `Authorization` | Skipped |
| Fields that exclude each other, such as `url` and `command` | Skipped |
| `share_with_members` on a server where each person signs in on their own | Skipped |
| Labby can't tell how to connect | Skipped |

### Bearer token

`bearer_token_env` is the **name** of an environment variable, not the token. When Labby connects, it reads the variable and sends the token to the server. A program that Labby starts gets the variable itself, and otherwise only a short list of harmless ones.

If you name a variable, it has to hold something. Otherwise Labby stops with `upstream_credential_missing` before it connects or starts a program. The same goes for servers with an address of their own and for cancelling a call. Labby never tries without the token instead. Put the token back and reload the server. Don't take the name out to get past the error: without it Labby connects with no token at all. Servers with a sign-in keep their own way, and stdio servers can't use a sign-in or your own HTTP headers.

The environment wins over the `.env` file. If a variable there is empty or unreadable, Labby doesn't fall back to an older value in the file. Errors name the variable, never the token or the path of the file.

A token that you save through Labby (`bearer_token_value`) gets a variable that no other server uses. If the name is taken, it gets a number, such as `ACME_TOKEN_2`, and `bearer_token_env` shows it. A server that already has a variable keeps it, unless an older Labby gave the same one to two servers.

When you change a token in `.env`, Labby notices and reconnects the servers that use it. That works in the host service too: if systemd loaded the same value through `EnvironmentFile=`, the token still counts as coming from the file. If the environment holds a different value, the change has no effect until you restart Labby. `gateway.reload` reads every token again when you ask.

### Older servers, and answers that aren't right

With `lifecycle = "auto"`, Labby first asks in the newest way (`server/discover`) and tries the older `initialize` once if the server turns out not to know it. These count as "doesn't know it":

- Over the network, a plain 400, 404, 405, 415 or 422, and the known errors about how to start.
- An HTTP 400 that says the `MCP-Protocol-Version` isn't supported.
- The older codes `-32600` and `-32000`, if the error refuses `2026-07-28` and names `2025-11-25` among the versions it knows.
- For a program, `-32601` to `server/discover`. What it prints to its error output doesn't count.

These don't: HTTP 401, 403, 429 and 5xx, an error that belongs to no request, and text that only vaguely speaks of a protocol. Errors about the newer protocol itself keep their own name.

When a program answers `server/discover` with `-32601`, the log has the note `upstream.lifecycle.fallback`, and then `upstream.protocol.discovered` once both sides agree. If the server only knows `initialize`, `lifecycle = "initialize"` skips the first question at startup. Otherwise leave `auto`, so that Labby notices when the server learns something newer.

If a server answers a request with broken JSON, the call fails at once with a cleaned-up error, and doesn't wait until the time is up. Notifications have no answer anyway. In the code, see the [HTTP transport](../../crates/labby-gateway/src/upstream/http_client.rs) and the [check for older servers](../../crates/labby-gateway/src/upstream/pool/lifecycle_compat.rs).

### Rate limits (HTTP 429)

An HTTP 429 means "slow down". It doesn't mean that the server is broken. Labby keeps the connection and the list of tools, and for a while makes no new connection to that server for that person. This is called a hold.

**What a caller sees.** A call that needs a new connection during a hold fails at once with `<upstream> is rate limiting this gateway (HTTP 429 Too Many Requests); retry after N s`. Code Mode and MCP clients get the kind `rate_limited`, for tools, prompts, resources, extensions and events. A task request that has to connect again gets the message. A request that was held was never sent. One whose connection had already closed counts as held too, unless it may have reached the server: then it keeps its connection error. `gateway.mcp.restart` also fails with `rate_limited` while the connection it would replace is held, and leaves a working one alone. For a server with a personal sign-in, that is the caller's own connection.

**How long it lasts.** As long as the server says in `Retry-After`, in seconds and at most 15 minutes. If it says nothing, 15 seconds, and then twice as long each time up to 5 minutes. More 429s during a hold, for example from many calls at once, are the same limit and don't double it again. If one names a time, that time counts from then on. If not, the hold can only move later. The `N` is rounded up, so waiting that long is enough. A successful connection or a changed setting ends the hold. You can't change these numbers ([`pool/rate_limit.rs`](../../crates/labby-gateway/src/upstream/pool/rate_limit.rs)).

**What counts.** A 429 on any call, list, connection, check, restart, event or extension request starts a hold, also when its text holds a JSON-RPC error. It never counts toward the [circuit breaker](#circuit-breaker).

Three exceptions: the older `resources/subscribe` stops at the first 429, the regular check still sends its `tools/list` during a hold, and an extension request passed on for one client records neither a failure nor a hold.

## Upstream OAuth (authorization_code + PKCE)

Some servers want a sign-in (OAuth) instead of a fixed token. Labby keeps that sign-in for each server and each person:

- Admins (`lab:admin`) and trusted local use share one sign-in, stored under the name `gateway`.
- Everyone else uses their own, and never falls back to the shared one.
- If Labby doesn't know who is asking, it refuses. That also holds for Code Mode.

The settings and examples are in [the settings guide](../runtime/CONFIG.md#upstream-oauth-authorization_code--pkce). How to sign in from the browser is in [Connect your MCP servers](./GATEWAY.md).

### Sign in without a person, with a token from elsewhere

A server can also accept a token (JWT) that another system issues to your computer or job. This is called workload identity federation:

`oauth.mode = { workload_identity_federation = { assertion_env = "WORKLOAD_JWT" } }`

Use a client ID that you registered before, without `client_secret_env`. The sign-in service must say in its public description that it takes the JWT-bearer grant and `none` as the client's authentication. If it doesn't, Labby doesn't start the exchange.

You put a fresh token, made for that service, into the variable you named. Labby sends it once to the sign-in service, together with the server's address and the permissions you set (RFC 7523). If that is refused, Labby doesn't try another way or open a browser, and it follows no redirects. It stores only the access token it gets back, encrypted and tied to the server, the caller and these settings. It doesn't keep your token. The access token must have an end date, and Labby gets a new one the same way when it runs out. Keeping the variable fresh is up to you or the system that issues the token.

### Where signing in works

- Only servers with an HTTP address can have a sign-in.
- **From the web console** and for apps that use `/mcp` over HTTP, the sign-in comes back to Labby's public address. To start one with `POST /v1/gateway/oauth/start` you have to be signed in to Labby.
- **With `labby mcp`**, Labby opens the sign-in page in your default browser the first time it's needed, waits for the answer on `127.0.0.1`, and uses the shared sign-in `gateway`. It needs `LABBY_OAUTH_ENCRYPTION_KEY`. If the sign-in service wants a fixed port, set `LABBY_STDIO_OAUTH_CALLBACK_PORT`. The default `0` picks a free one.
- At startup and after `gateway.reload`, Labby only reads the names of these servers. It asks for their tools later, for a known person. The refresh in the background and `gateway.test` use the shared sign-in. Until someone has signed in, such a server is in the list but shows nothing it can do.

### Sign in with `labby mcp`

1. Add the server with its HTTP `url` and `[upstream.oauth]`. Don't wrap it in `mcp-remote`.
2. Start `labby mcp`. The first connection that needs the server opens its sign-in page in your browser.
3. After you sign in, the page goes back to Labby on your computer. Labby checks that it was the one that asked, gets the tokens, and carries on with the waiting connection.
4. Later calls use the stored sign-in and renew it. If several calls need it at once, they share one sign-in page.

Nobody else on your network can reach the address the page goes back to. It only takes an answer to a sign-in that this run of Labby started, and it never prints the code in it.

### Sign in through a running Labby

1. `POST /v1/gateway/oauth/start { "upstream": "<name>" }` answers with `{ "authorization_url": "..." }`.
2. You open that address and sign in to the server.
3. The page goes back to `/auth/upstream/callback?code=...&state=...` at Labby's `LABBY_PUBLIC_URL`.
4. Labby finds out which server and person the answer belongs to. The shared sign-in needs no Labby cookie. A personal one must come back in the browser of the person who started it. Each answer works once and runs out. Labby then gets the tokens, encrypts them (chacha20poly1305) and stores them for that server and person. Here that is `gateway`.
5. From then on, calls from apps and from the web console use the stored sign-in.

From the command line:

```bash
labby server auth login --no-browser chrome-devtools
labby server auth login chrome-devtools --wait
labby server auth status chrome-devtools
labby server auth logout chrome-devtools
```

### What Labby insists on

- **PKCE with S256 only.** The sign-in service must list `S256` in `code_challenge_methods_supported`. If it lists nothing, or only `plain`, Labby refuses with `oauth_unsupported_method`. It never uses `plain`.
- **The token is for this server (RFC 8707 `resource`).** Labby sends the server's address in one fixed spelling (lowercase scheme and host, one way of percent-encoding, no default port, the last slash as you wrote it) when it asks for the sign-in, when it gets the token, and when it renews it. The spelling is fixed when the setting is checked, so what is stored and what is sent are the same. If the token that comes back is for something else, the error is `oauth_resource_mismatch`. Sending it on renewal needs a change in Labby's copy of rmcp, and tests check all three places.
- **One sign-in service.** Its description must have an `issuer`, and `authorization_endpoint`, `token_endpoint`, `revocation_endpoint`, and where present `registration_endpoint` and `userinfo_endpoint`, must be at the same scheme, host and port (RFC 8414 §3.3). Otherwise the error is `oauth_issuer_mismatch`. If a service really uses several hosts, list them for that server in `oauth.additional_endpoint_origins`. Labby has no built-in exceptions.
- **Google.** Every server normally has its own sign-in for each person. Servers that use Google can share one: the encrypted Google sign-in of the person who calls. Labby shares it only for that person, and never shows its tokens to an app.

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

### One connection for each server and person

Labby keeps one signed-in client for each pair of server and person, in a `DashMap<(upstream_name, subject), AuthClient>`. Two people who use the same server have two clients, and one never sees the other's tokens. What admins do uses the shared sign-in `gateway`, so there is usually one client per server.

Each entry remembers its `client_id`. If you change that and run `gateway.reload`, Labby drops the old client and makes a new one at the next call. Otherwise the old sign-in would stay attached to the new setting.

Asking for tools without a known person (`discover_all`) always skips servers with a sign-in. Startup, reload and test use the shared `gateway`; calls from apps use the person who calls. The circuit breaker and the merged list are for servers with a fixed token. Servers with a sign-in go through the clients described here.

### How a sign-in is renewed

Labby renews one sign-in at a time for each server and person (a `tokio::sync::Mutex` for each pair, kept as long as Labby runs).

- **Before it runs out:** an access token is renewed in its last 30 seconds. Looking at the status renews it in its last 5 minutes. No connection closes: calls that are running finish, and later ones use the new token.
- **After a 401:** Labby renews once without asking, and repeats the request only if it got a different token. A second refusal stays a sign-in error. This goes for MCP POST requests too. A refused sign-in normally means that the tool didn't run, but a lost connection or an unclear answer doesn't prove it. Don't add another automatic repeat on top: look at the side effects before you try again by hand. The one exception is a call that was refused because nobody was signed in. Labby repeats it once after the person [signed in again](#sign-in-links).
- A renewed sign-in is stored only if the one it started from is still there. If you signed out or in again meanwhile, an older answer can't overwrite that.
- Renewing Google while showing the status holds one lock until the result is stored. If you cancel the status request, the renewal still finishes.

If the sign-in service answers `invalid_grant` (the sign-in was taken back, or used twice), the caller gets `oauth_needs_reauth`. The person signs in again, most easily with a [sign-in link](#sign-in-links).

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
| A fixed token or client credential from the settings | Whoever runs this Labby repairs it |

Limits: while a sign-in is gone, a listing leaves that server's tools out. An app
that still knows a tool's name can call it and gets the link, as does a widget's
callback, until Labby restarts. In Code Mode a repeated call starts from the
beginning, so a server that had asked its own question asks it again. Resources, prompts
and extension methods answer with `oauth_needs_reauth` but give no link
themselves. A call that needs a sign-in again right after one is not asked about
twice. A server behind another Labby is signed in to on that Labby, whose question
or error passes through; its `requestState` travels with `signin.up.` in front.

### When you have to sign in again

`oauth_needs_reauth` means one of these:

- Nobody has signed in yet for this server and person.
- The sign-in service refused to renew it (`invalid_grant`).
- Labby can't read the stored sign-in, because `LABBY_OAUTH_ENCRYPTION_KEY` has changed.
- The stored sign-in doesn't say which service issued it, or names another one. Sign-ins from before the update to rmcp 3.16 don't say, so each one that a person made has to be repeated once after that update. The others renew by themselves, see [RMCP.md](../surfaces/RMCP.md#fork-compatibility).

The way out is always the same: start a new sign-in, for example with `POST /v1/gateway/oauth/start`.

### How tokens are stored

Stored tokens are encrypted with chacha20poly1305. Every save uses a new random 12-byte nonce, and a renewal must store the new one and never keep the old one. Labby reads the key once at startup from `LABBY_OAUTH_ENCRYPTION_KEY`. The settings are in [the settings guide](../runtime/CONFIG.md#upstream-oauth-authorization_code--pkce).

### Prior Art

The cache implementation still supports per-`(upstream, subject)` isolation
internally, but the current operator-facing flow defaults to the shared subject
`gateway` for all three surfaces.

## Discovery

Discovery is Labby asking a server what it can do. At startup Labby only reads the names of your enabled servers. It connects to one the first time a search, call or Code Mode run needs it. Refreshing the search list in the background keeps to the same limit on how many servers it asks at once.

With Code Mode off (`[code_mode] enabled = false`), tools are listed by name, so `labby serve` connects to every enabled server without a personal sign-in as soon as it is up, in the background. A call to a server that is still loading waits as long as a listing would. Then it fails with `upstream_connect_error`, which means "try again", and not with `unknown_tool`. Each `tools/list` also asks the connected servers for their tools of the moment. Labby uses answers that come within 250 ms, and announces a later change with `tools/list_changed`.

A connection may take as long as the request timeout, but at least 15 seconds for a server with an address and 60 seconds for a program. With the default of 30 seconds that makes 30 and 60. This counts for every connection, also after a failed check, for `gateway.mcp.restart` and for personal sign-ins. If you change, turn off or remove a server while Labby is still connecting to it, Labby gives up at once, so your change never waits for a server that doesn't answer. A failed server is marked as not working, and the others go on.

After that, every call has its own time limit: tools, prompts, resources and lists. A server that hangs must lead to a logged error and never block the rest.

```text
gateway lazy upstream catalog seeded  upstream_count=3
lazy upstream tools connected         upstream=remote-lab tool_count=12
gateway tool index reprobe failed     upstream=broken-server kind=upstream_reprobe_failed
```

## How Labby picks the server for a call

Your app sees one MCP server. For each tool call, Labby:

1. checks whether the name is one of its own tools
2. if not, looks for the connected server that has that tool
3. sends the call there with the arguments unchanged
4. gives the answer back as it came. If the tool failed, Labby adds a short note about what happened and what to do, and keeps what the server said.

### Confirmation is the upstream's job

Labby doesn't ask "are you sure?" before it calls a server's tool, whichever way the call comes: directly, from Code Mode, from a widget or with a personal sign-in. If the caller is allowed to use it, a tool marked `destructiveHint: true`, or not marked at all, runs right away. Only the [label extension](../surfaces/MCP.md#tool-and-data-labels-experimental), which is off by default, makes Code Mode ask, and only before a call marked as impossible to undo.

A server that wants a person to confirm asks itself, with an `input_required` answer. Labby passes that question to the app unchanged, and the app's reply, with the server's own `requestState` and `inputResponses`, back to the server unchanged. Labby neither adds nor uses up those fields.

### Older servers that ask the app something

An older server (one that said hello with `initialize`, 2025-11-25 or earlier) doesn't know `input_required`. It asks with a request of its own
(`elicitation/create` in form or URL mode, `sampling/createMessage`,
`roots/list`) while its `tools/call`, `prompts/get` or `resources/read` is still running. Labby gets that question to the app that made the call, and how depends on the app:

- **An app on MCP 2026-07-28.** Labby keeps the call open and answers the app with `input_required`. `inputRequests` carry the
  upstream's own requests under Labby keys (`labby-<round>-<n>`);
  `requestState` is a random token of Labby's (`labby.relay-input.v1.` plus 256
  random bits) that stands for the waiting call, kept in memory. The app's next try with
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
- **An older app with an open connection** (`labby mcp`): the question goes to it as it is, and the answer goes back to the server.
- **An app that can't answer**, because it never said it could or because it is an older app over HTTP without a way back: Labby tells the server only about the kinds of question (elicitation, sampling, roots) that the app can answer. A server that asks anyway gets
  `method_not_found` (sampling with tools with `-32602`, see
  [RMCP.md](../surfaces/RMCP.md#fork-compatibility)). `roots/list` is never answered with a made-up empty
  list.

If two calls share a connection when the server asks, Labby can't tell which call the question belongs to, and refuses it.

The connection that everybody shares belongs to no app. There Labby refuses such questions with `method_not_found`, and doesn't offer them at `initialize`.

None of this changes who may do what. The permissions of the address, `expose_tools`, the limit to reading (a caller without `lab` or `lab:admin` may only call tools whose own
annotations declare `readOnlyHint: true` without `destructiveHint: true`), and
Code Mode's `destructive_permitted` check still count a tool without annotations as destructive.

### Servers that keep state

With Code Mode off, Labby gives an app's calls a connection of their own, so that progress, cancellation, and a server's questions reach that app. Over HTTP, and over stdio when a `labby serve` already runs, that
connection lasts for one request: each call starts a stdio server anew, or opens a new session with an HTTP one. A server that keeps state between
calls, such as an open browser or a selected project, starts empty every time.

Set `MCP_UPSTREAM_RELAY_MODE` to `pooled` in the upstream's `env` to keep one
connection for all calls:

```toml
[[upstream]]
name = "browser"
command = "browser-mcp"
env = { MCP_UPSTREAM_RELAY_MODE = "pooled" }
```

Everybody then shares that connection and what the server remembers, and the server can't ask questions (elicitation, sampling, or roots).

## When two tools have the same name

- Labby's own tools and reserved names win. A server's tool with the same name is left out.
- Servers' tools keep their plain names. If several servers have a tool of the same name, the first server in alphabetical order gets the call. Write `<upstream>::<tool>` to pick another one. Code Mode always uses names with the server in them.

## Linked Labbys

A server can be another Labby. With Code Mode on, Code Mode here also finds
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

You can choose which tools, resources and prompts of a server people see, with `expose_tools`, `expose_resources` and `expose_prompts`. All three work the same way:

- Without the setting, everything the server has is shown.
- An entry is an exact name or address, or a pattern with `*`.
- If the list isn't written correctly, the server stays connected but shows nothing of that kind until you fix it.

What the entries are compared with:

| Field | Compared with |
|-------|-----------------|
| `expose_tools` | the tool's name as the server gives it; `<namespace>::<tool>` for what is behind a [linked Labby](#linked-labbys) |
| `expose_resources` | the server's own address for the resource, as `gateway.discovered_resources` shows it, and **not** the `lab://upstream/{name}/…` form |
| `expose_prompts` | the prompt's name as the server gives it, or `{upstream}/{name}` as `gateway.discovered_prompts` shows it |

A hidden item is missing from the lists (`list_tools()`, `resources/list`, `prompts/list`) **and** can't be used by someone who knows its name (`tools/call`, `resources/read`, `prompts/get`, `completion/complete`). Hiding it only from the list would protect nothing. This holds for shared connections, personal sign-ins and calls passed on for one client.

When `expose_resources` is set, an address with a `.` or `..` part, plain or percent-encoded, matches nothing. It is neither listed nor read.

Two things to know:

- `gateway.discovered_resources` and `gateway.discovered_prompts` show everything, **also what is hidden**. The web console needs them so that an admin can change the list.
- Resource *templates* (`resources/templates/list`) aren't filtered, and neither is `completion/complete` for a resource. A template is a pattern, so there is no exact address to compare. Reading any address made from one still goes by `expose_resources`. Completion for a prompt *is* filtered, because a prompt has an exact name.

## Circuit Breaker

Labby counts failures for each server, and stops offering one that keeps failing. This is called a circuit breaker.

| Constant | Value |
|----------|-------|
| `CIRCUIT_BREAKER_THRESHOLD` | 3 failures in a row |
| `REPROBE_INTERVAL` | 30 seconds |

### What each state means

- **Healthy:** no failures. Calls go through.
- **1 or 2 failures in a row:** calls still go through, and its tools stay in the list.
- **3 or more in a row:** its tools leave the list.

### What counts as a failure

- A connection that fails or breaks off
- A prompt, resource or tool request that gets lost on the way
- No answer in time
- An answer that is too large

An HTTP 429 doesn't count: see [Rate limits](#rate-limits-http-429). Neither does a tool that answers `isError: true` or an MCP error, because that proves the server is there, nor a call that the caller canceled. Labby counts tools, prompts and resources apart, so a server whose prompts fail can still show its tools.

### How a server comes back

- One successful call sets the count back to 0.
- With `[gateway].auto_reconnect = true`, Labby checks each enabled server without a personal sign-in every 30 seconds, and less often after failures, up to a limit. This is off by default. A single `gateway.test` never starts such checks.
- If a check fails, Labby drops the old connection and makes a new one. For a program that means starting it again.
- Labby skips the check while all of a server's call slots are in use. The calls themselves show whether it answers.
- Only connecting again makes other callers wait. The check itself doesn't, and neither does reading the prompts and resources afterwards, or after `gateway.mcp.restart`.

## Cancelling a call, and following one

A canceled call is never sent if it hadn't started, and doesn't count as a failure. If it was already running, Labby tells the server. Over HTTP and Unix sockets it uses the same sign-in for that and never sends it without one. Labby waits only a short time for this. It can't prove that the server stopped or undid anything.

To follow a call through several systems, direct calls and Code Mode add a `traceparent` of their own, and keep a valid `tracestate`, `baggage` and everything else the caller sent with the request. In Code Mode, Labby's own run and call numbers replace those of the caller. None of this gives anyone permission for anything. See [MCP trace metadata](../surfaces/MCP.md#trace-metadata) and [Observability](../dev/OBSERVABILITY.md).

## Response Size Cap

Labby limits how large an answer may be, so that one answer can't fill its memory or flood your app.

| Setting | Default |
|---------|---------|
| `LABBY_UPSTREAM_MAX_RESPONSE_BYTES` | 10 MiB (10,485,760 bytes). Files that belong to a skill get 24 MiB, unless you set this yourself |

Labby stops reading at the limit, before it looks at the content. This goes for HTTP answers, WebSocket messages and lines from a program. If a program's answer is too large, only that call fails, and the program goes on.

One connection carries both normal and skill traffic, so the connection itself lets 24 MiB through, even in a build without skills. Labby checks the 10 MiB for everything else after reading. Two separate limits before reading would need a connection just for skills, or a protocol that says what each message is for.

Labby also limits how much it reads from all HTTP servers together. An answer counts with what has arrived so far, not with its largest possible size: a normal one until it has been read, a stream with its largest waiting event until it closes.

| Budget | Total | Share of one server | Kept free in each |
|--------|-------|-----------------------|------------------|
| Calls, reads, and streams | 80 MiB | 56 MiB | 16 MiB |
| Keeping the connection going: `initialize`, `server/discover`, `ping`, notifications, passed-on cancellations, and the lists of `tools`, `resources`, `resources/templates`, `prompts`, and `skills` | 48 MiB | 24 MiB | 8 MiB |

All connections to one server share its part, so large or slow answers from one server can't take everything, and calls can't take what connecting needs. If you allow larger answers, the share grows with them, up to the total. Only one answer at a time may use the part that is kept free. Large answers that arrive together therefore finish one after another. Streams without an end (a GET stream, `subscriptions/listen`, `events/stream`) never use it. An answer that needs more than is free waits up to one second and then fails with `response_budget_exhausted`.

The normal limit counts for `call_tool` and `read_resource`, and the larger one for files that a skill lists. `skills/list` and `skills/get` have limits of their own too. A limit that you set replaces both.

## Resources and prompts

Labby passes on a server's resources and prompts unless you turn that off with `proxy_resources = false` and `proxy_prompts = false`. Skills are the other way around: they are off until you set `proxy_skills = true`.

### Addresses of resources

Labby puts the server's name in front of each resource address, so that two servers can use the same one:

```text
lab://upstream/{name}/{original_uri}
```

If the server `remote-lab` has `lab://gateway/actions`, you see:

```text
lab://upstream/remote-lab/lab://gateway/actions
```

Servers also name resources inside their answers, in the `resource_link` and `resource` blocks of tool results, prompt messages and finished tasks. Labby puts the same text in front there, so `resources/read` and `codemode.readResource` take them as they are. An address stays as the server sent it when:

- nobody could read it through Labby, because `proxy_resources` is off, `expose_resources` hides it, or the server says it has no resources
- it is an address of a page, `ui://` or `a2ui://`, which Labby serves as it is
- the app opens it without Labby: `https://`, `http://` and `data:`

The longer address gives nobody extra permission. Every read still checks what the caller may use, so an address of Labby's that offers no resources refuses these too.

Labby never looks for addresses in text, `structuredContent` or `_meta`.

You can also hand such an address back to a tool of the same server. If an argument, at any depth, is exactly an address that Labby made for one of that server's resources, the server gets its own form of it. Labby doesn't change another server's address, or one inside a longer text. Code Mode checks the arguments before that, so a tool that only accepts the server's own form (a `pattern` such as `^demo://`) refuses the address.

### How the lists stay up to date

- **Lists:** `resources/list` answers from a stored copy for each server. Labby renews it when it connects or connects again, after `gateway.reload`, when the server sends `resources/list_changed`, and when a connected server has no copy yet. If a copy is older than 60 seconds and the server has no open `subscriptions/listen` stream, Labby shows it and renews it in the background. Servers with a personal sign-in have a copy for each person, with the same 60 seconds. Their `resources/list_changed` clears the copies of everybody.
- **Following a resource on an older server:** if a server offers `resources.subscribe`, Labby follows every resource in its stored list over the shared connection, at most 4 requests at a time and within the time limit for lists. Each uses one of the server's call slots. A 429 starts a [hold](#rate-limits-http-429) and stops the rest, and nothing is sent during a hold. Your app can then follow the ones the server accepted, as with a newer server. They belong to the connection: after connecting or listing again, Labby asks only for addresses it doesn't follow yet, and stops following one only when no list has it any more.
- **Changes:** each server has its own worker for `tools/list_changed` and `resources/list_changed`. It waits 250 ms, so that many changes at once lead to one new list. Your app hears about a change only after the new list is there. One slow server never delays the others. `prompts/list_changed` goes through the same worker, which also renews the prompts that Code Mode reads, so the messages of one server stay in order. A change that arrives while the list is being renewed waits for that, at most `catalog_listing_timeout`.
- **Reading:** `read_resource()` takes the server's name off the address and passes the read on only if the caller may use that server at this address of Labby's, a Team's credential is valid where one is needed, and the server is turned on with `proxy_resources = true`. Otherwise the resource is reported as unknown, or as `forbidden` if the Team's credential wasn't valid.
- **Prompts in Code Mode:** they come from the stored list, not from a new request for each run. If there is no list yet, the run waits up to 250 ms for one. If that fails, Labby tries again after a minute. A server whose prompts can't be read is left out here, and the others stay.

If one server can't list its resources, Labby logs a warning and shows the others. The same happens when Labby refuses a list: an address that is used twice or isn't written correctly, an entry over 1 MiB, or more than 8 MiB for all servers together. That server's resources are missing until the next list, the log says so once, and `gateway.status` shows a warning for it.

Two limits still count for all servers together, and going over either takes away **all** published resources: 1,000 addresses, and the size of the whole published list. Published prompts also come all or not at all.

Otherwise, one server that fails must never keep the working ones from answering.

## Extensions of MCP

A server can offer MCP extensions (SEP-2133) and `experimental` features that Labby doesn't know. Labby passes them through as they are. What that means for an app is in [MCP.md](../surfaces/MCP.md#upstream-extensions). Tasks, MCP Apps, Skills and Events are different, because Labby handles those itself.

The rest of this section is for people who work on the code (`upstream/pool/extensions.rs`):

- `upstream_extension_declarations()` reads what servers said when a shared connection was made. It leaves out built-in services and servers with a personal sign-in, so that one person's sign-in never changes what another sees. A server appears there once it is connected.
- `extension_subjects.rs` keeps what each person's own connection said, for each `(upstream, subject)`. It stays when the connection goes idle, and goes with the sign-in or a change of settings. `declared_extensions_of(config, subject)` connects if needed and returns what one server said, including the extensions Labby handles itself. `learn_subject_extensions` does the same when nobody asked for the connection: only with a stored sign-in, never through a browser, and with longer waits after failures. `relay_extension_notices` holds the stream behind an app that listens for extension messages.
- A connection made for one client tells the server the extensions and `experimental` keys of that client. Such connections are told apart by a SHA-256 of the sorted list, so the key has a fixed length and the order doesn't matter.
- `custom_request_pooled` sends an extension request the same way as other requests: one time limit for waiting and calling, cancelling, the size limit, the failure count, usage records, the [429 hold](#rate-limits-http-429) and the server's own errors. `subject_scoped_custom_request` does so on one person's connection. `custom_request_relayed` has the time limit, cancelling, the size limit and the errors, but records neither a failure nor a hold.
- A connection made for one client passes a server's extension message on only if the client said it knows the extension. It adds `_meta["ai.dinglebear.labby/upstream"]` and keeps the server's own `_meta`. A message on a shared `subscriptions/listen` stream is published as `UpstreamNotificationEvent::Extension`.

An older server sends its messages on the shared connection itself. Its `tools/list_changed`, `prompts/list_changed` and `resources/list_changed` go through the same workers, `resources/updated` reaches the apps that follow that resource, and extension messages are published as `UpstreamNotificationEvent::Extension`. Messages that name a request (a `progressToken`, `relatedRequestId` or `requestId` in `_meta` or `params`) are dropped, because they belong to one caller. So are progress and log messages, which have no known caller there. A `list_changed` that arrives while the connection is still being set up is handled right after. On the shared connection, an older server only knows what that connection said in its own `initialize`.

## Skills from your servers

A server can also offer skills: written instructions that an agent loads when it needs them. Labby can pass these on, following [SEP-2640](../contracts/skills-extension.md). That page names the exact version of the standard the code was written for. Read it before you change anything here.

You turn this on for each server with `proxy_skills = true`. It is **off** by default, unlike the other `proxy_*` settings, because an agent acts on what a skill says. Turn it on only for servers you trust to tell your agents what to do.

```toml
[[upstream]]
name = "acme"
command = "acme-mcp-server"
proxy_skills = true
expose_skills = ["refunds"]   # omit to expose all
```

Or from the command line:

```bash
labby server add acme --command acme-mcp-server --proxy-skills true
```

### Names

Each skill gets its server's name in its address, so two servers can both have a skill called `refunds`:

```text
skill://{gateway-origin}/skill/{upstream-origin}/{upstream-path...}
skill://acme/skill/native/refunds/SKILL.md
```

The first part is the name you gave the server. After the fixed `/skill/` comes the server's own address for it, so Labby always knows which skill of which server is meant.

`labby` is **reserved** for Labby's own skills, and no server can use it. Labby never merges skills by name: the same name on two servers means two skills.

Where a skill comes from is in `_meta`, under `ai.dinglebear.labby/skillOrigin`, and never in the `frontmatter`. The server writes the frontmatter, so it could claim anything there.

### Files that changed

A skill lists its files with a fingerprint (sha256) of each. When an app reads one, Labby compares it **before any of it reaches the app**:

- The file doesn't match its fingerprint: `skill_digest_mismatch`, and nothing is sent.
- The file isn't in the list: `skill_manifest_stale`, and nothing is fetched. It means the skill has changed.

Both are marked `validation` / `rediscover` / `same_arguments: never`. An agent has to load the skill's entry again and not repeat the read, because an approval for the old content doesn't count for the new one.

Fingerprints catch changes and damage. They are **not protection against a bad server**, which can send a matching fingerprint for anything. Your decision to trust it is `proxy_skills`.

### How long the list is kept

A server can say how long its list of skills stays good. Labby keeps it between 5 seconds and 1 hour, and 5 minutes if the server doesn't say. Lists that nobody used for 30 minutes can be dropped. Labby keeps at most 512 lists, one for each server and person, so with many active people it asks more often. If a renewal fails, Labby waits longer each time before the next one. Admins can see how old a list is and when Labby tries again.

### When a server doesn't answer

Labby leaves that server's skills out and shows the others. `gateway.skills.list` shows the error for each server. By the standard, an empty or short list never proves that there are no skills: one that isn't listed may still load by its address.

### Labby's own skills

Under the name `labby` you find the skills that come with Labby, and your own from `$LABBY_HOME/skills`. Labby reads each of yours once, together with its fingerprints, and keeps that copy. Otherwise a file could change between the fingerprint and the read, and the app would have to refuse it. When you add, change or remove a skill, Labby notices and makes a new copy, without a restart. See [Skills](SKILLS.md#storage-and-recovery).

Labby skips a skill, and logs why, if it contains a symlink, has no `SKILL.md`, is too large or has too many files, or its folder isn't called the same as the `name` in its frontmatter.

## Where you can use the servers



### MCP

Both ways to connect an app offer your servers' tools: `labby mcp` (stdio) and `/mcp` on `labby serve` (streamable HTTP).

### HTTP API

The HTTP API is for managing Labby, and doesn't forward to any address you like:

- use MCP to work with your servers' tools
- use `/v1/gateway` to manage `[[upstream]]` entries
- use the palette's describe and execute pair, signed in, for a single call to a tool you can see, checked against its description (`/v1/palette/execute`)
- use the rest of `/v1/*` for Labby's own features

## From nothing to a working server



### 1. Add your servers

Use `labby server add` and `labby server set`. With Labby stopped, you can also add `[[upstream]]` entries to `$LABBY_HOME/config.toml` (normally `~/.labby/config.toml`).

### 2. Add their keys

Put the variables you named in `bearer_token_env` into `$LABBY_HOME/.env`, or into the environment Labby starts with.

### 3. Start Labby

For apps on this computer that start a program:

```bash
labby mcp
```

For apps that connect to an address:

```bash
labby serve
```

### 4. Connect your app to Labby, not to the servers

For an app that starts a program, in `.mcp.json`:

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

This needs no address. If `labby serve` is already running, `labby mcp` passes everything on to it. Otherwise it runs a Labby of its own. The [transport guide](../surfaces/TRANSPORT.md#local-bridge-to-the-running-daemon) says how to name a Labby yourself and what happens when it doesn't answer.

For an app that takes an address:

```text
https://lab.example.com/mcp
```

### 5. See if it works

The log at startup shows that Labby read the names and hasn't connected yet:

```text
phase="discovery.lazy" upstream_count=3
```

Now search for a tool or call one. The log then shows only the server you needed, such as `lazy upstream tools connected upstream=remote-lab`.

## Good to know

- Labby keeps the descriptions of tools it has read and uses them in its own list.
- It sends a server the arguments as your app wrote them, and doesn't put them into its own `action` + `params` form.
- A call that got lost and a tool that failed are two different errors. A failed tool keeps what the server said, with [Labby's standard advice](../contracts/agent-error-contract.md) added. In Code Mode it becomes a JavaScript error with the same fields.

## Environment variables

| Variable | Default | What it does |
|----------|---------|-------------|
| `LABBY_UPSTREAM_MAX_RESPONSE_BYTES` | 10485760 | The largest answer Labby takes from a server. If you don't set it here or in `config.toml`, files of a skill may be 24 MiB, which is enough for a 16 MiB binary file (SEP-2640) after base64. A value of your own counts for both |
| `LABBY_UPSTREAM_MAX_TOOLS` | 2048 | How many tools Labby reads from each server, from 1 to 4096. See [Servers with very many tools](../runtime/CONFIG.md#servers-with-very-many-tools) |
| (the name in `bearer_token_env`) | none | The token for that server |

## What the log shows

- Asking a server what it can do: `INFO` when it worked, `WARN` when it failed or took too long.
- The circuit breaker: `WARN` when a server's tools are taken out (3 or more failures), `INFO` when it works again.
- A tool left out because its name was taken: `DEBUG`.

## Related pages

- [Settings](../runtime/CONFIG.md), with the `[[upstream]]` section
- [MCP](../surfaces/MCP.md), with how the tools appear in an app
- [Errors](../dev/ERRORS.md), with the kind `upstream_error`
- [Transport](../surfaces/TRANSPORT.md), for setting up HTTP

### Bubblewrap service permissions

If you chose `LABBY_STDIO_SANDBOX_BACKEND=bubblewrap`, the host service has to let it create user, mount, PID, IPC, UTS and cgroup namespaces and mount folders. With systemd, add a small extra file for this one service with `RestrictNamespaces=user mnt pid ipc uts cgroup` and `SystemCallFilter=@mount`. Keep `LABBY_STDIO_SANDBOX_REQUIRED=1`. Don't turn the lock off, or change the namespace rules for the whole computer, to get one server working.

The program gets `/dev/null` as a device and no other device of the computer. For SSH, files named in its options, such as keys and known hosts, are allowed too. The destination and the remote command aren't taken for local paths. Folders that Labby protects stay forbidden for every local file, also in SSH options.

### Environment-backed HTTP headers

Some servers need a secret in a header of their own, besides the token or in place of it. Write the **names** of environment variables in `headers_env`:

```toml
[[upstream]]
name = "account"
url = "https://account.example.com/mcp"
bearer_token_env = "ACCOUNT_API_TOKEN"

[upstream.headers_env]
CF-Access-Client-Id = "CF_ACCESS_CLIENT_ID"
CF-Access-Client-Secret = "CF_ACCESS_CLIENT_SECRET"
```

- Text in the plain `headers` table stays as you wrote it. Labby doesn't replace `${...}` there.
- A header may appear only once in both tables together, and upper or lower case makes no difference. `Authorization` isn't allowed: use `bearer_token_env` or a sign-in.
- WebSocket and stdio servers refuse both tables.

Set the variables where Labby reads its others. Names use `[A-Za-z_][A-Za-z0-9_]*`. Labby reads the values each time it connects and stores them nowhere else. After you change one, connect the server again, because a running connection keeps the old one. If a value is missing, blank or not allowed in a header, Labby doesn't connect, and the error doesn't show the value. Debug output hides these values too. The rules about where Labby may connect, and about redirects, are the same as for other headers.

Through MCP and HTTP, the table goes into `spec` of `gateway.add` and `patch` of `gateway.update`. If you leave it out of a patch, it stays. `{}` empties it. From the command line:

```bash
labby server set account --headers-env '{"CF-Access-Client-Id":"CF_ACCESS_CLIENT_ID","CF-Access-Client-Secret":"CF_ACCESS_CLIENT_SECRET"}'
labby server set account --clear-headers-env
```

`labby server add` takes `--headers-env` too. These commands only carry the names. The values go into the environment or `.env`.

### Secret stdio environment values

If a program needs an API key in its environment, use `secret_env` and not a plain `env` value. The entry then only holds names:

```toml
[[upstream]]
name = "figma"
command = "npx"
args = ["-y", "figma-developer-mcp", "--stdio"]

[upstream.secret_env]
FIGMA_API_KEY = "LABBY_GW_FIGMA_ENV_FIGMA_API_KEY"
```

Set the values with `--env NAME`, which reads each one from standard input:

```bash
printf '%s\n' "$FIGMA_TOKEN" | labby server add figma --command npx --arg=-y --arg figma-developer-mcp --arg=--stdio --env FIGMA_API_KEY
printf '%s\n%s\n' "$KEY_A" "$KEY_B" | labby server set figma --env FIGMA_API_KEY --env OTHER_TOKEN
```

- **How to write them.** One value on each line, in the order of the `--env` flags, and as many lines as flags. Lines end in LF or CRLF, and the last line break can be missing. Everything else on the line is part of the value, so a value can't contain a line break. Labby never takes a value from the command itself, and refuses to read from a terminal, where the secret would show.
- **Which names work.** They match `^[A-Z][A-Z0-9_]*$`. Labby refuses names it passes on or sets itself (`PATH`, `HOME`, `TMPDIR`, those for TLS and language, and the rest of its list), `UPSTREAM_STATE_DIR` and `UPSTREAM_READ_ONLY_PATHS`, names that change how a program loads its code (`LD_*`, `DYLD_*`, `NODE_OPTIONS`, `PYTHONPATH`, and similar), `LABBY_*`, and the server's own `bearer_token_env`. The name on the right must be `LABBY_GW_<UPSTREAM>_ENV_<NAME>`, or the form with a number below, so that no entry can hand a program one of Labby's other secrets.
- **How large.** A value can't be empty and has at most 16384 bytes. A server has at most 32. If something isn't right, Labby says which variable, never its value, and writes nothing.
- **Where they go.** Into `$LABBY_HOME/.env`, with a backup, and all or nothing, like `bearer_token_value`. If another server already uses the name, as `git-hub` and `git_hub` would, the new one gets a number: `LABBY_GW_<UPSTREAM>_2_ENV_<NAME>`. A later `set` replaces the value under the same name, also after you rename the server, unless an older Labby gave the name to two servers: then this one gets a number. `set` changes only the values you name. A plain `env` entry of the same name becomes secret. If the server can't be updated, the old values come back. `server remove` leaves the values in `.env`, as it does with tokens.
- **When the program starts.** Labby reads the values from the file each time. A value in Labby's real environment wins. The program gets them on top of the short list of safe variables. If one is missing or empty, the program doesn't start, and the error is `upstream_credential_missing`. When you change a value, every server that uses it connects again, and its stored tasks are dropped.
- **Who can see them.** Nobody through Labby. `gateway.get`, `gateway.list` and `labby server get|list` show `secret_env` as a list of names, and the log does too. A dry run shows `[redacted]`, and Code Mode hides `secret_env_values`, `secret_header_values` and `bearer_token_value` in what it records.

Through the API and MCP, pass the values in `secret_env_values` (name to value) with `gateway.add` or `gateway.update`. The same rules apply, and no action gives a value back.

A server with an address may need a secret in a header other than `Authorization`, such as `X-API-Key`. Use `secret_header_values` (header to value) on the same two actions. Labby stores each in `.env` as `LABBY_GW_<NAME>_HEADER_<HEADER>` and keeps only that name, in `headers_env`. It refuses `Authorization` there, which is `bearer_token_value`.
