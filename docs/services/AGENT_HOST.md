---
title: "Agent Host"
created: "2026-12-19"
updated: "2026-12-20"
---

# Agent host

The agent host lets AHP clients start, watch and steer coding agents through
Labby. It speaks the [Agent Host Protocol](https://github.com/microsoft/agent-host-protocol)
(AHP) 1.1 to any number of clients over one WebSocket, and drives Claude and
Codex over ACP v1 through their official adapters (`claude-agent-acp`,
`codex-acp`), each under one of the owner's accounts, and any other ACP agent
configured under `[agent_host.<name>]`, which runs with its own login. Every
client subscribed to a session sees the same ordered action stream, and every
agent session gets a Labby MCP endpoint scoped to its owner, so agents get the
owner's tools.

Status: in development. The runtime lives in `crates/labby-agent-host`. The
host core serves `GET /v1/agent-host` (a WebSocket, `lab:admin`, same-origin
for browsers). The first connection starts the installation's host: its
session index in `<root>/agent-host/sessions.sqlite3`, the owner's accounts,
and the adapters `[agent_host]` configures (see
[Configuration](../runtime/CONFIG.md#supported-sections)). An adapter that
speaks ACP can stand in for a provider's official one this way, and any other
ACP agent can join as its own provider under its own name. The service
is absent from the generated catalogs for now.

## Availability

Labby mounts `/v1/agent-host` only when the binary has the `gateway` feature,
API authentication is configured, and Labby is not the integrated trusted
host. Otherwise the route answers 404 and Phoenix falls back to its Codex App
Server provider (see [Phoenix](PHOENIX_ASSISTANT.md)). The host starts once
per process, so a change to `[agent_host]` needs a Labby restart.

`claude-agent-acp` and `codex-acp` must be on the `PATH` of the user that runs
Labby. Every adapter runs as that OS user. When Labby shuts down, it stops each
adapter's process group, so the tools and shells an agent started stop with
it.

A Codex adapter starts in its account's `CODEX_HOME`, because Codex reads
`.codex/config.toml` in its working folder as project config. A launch path
relative to Labby's own folder is made absolute first, so a
`[agent_host.codex]` such as `node adapter.mjs` still finds its script. Only
the command, or an argument that is itself a file or a path such as
`./adapters/codex`, is changed: write a path inside an option, such as
`--import=/opt/labby/hook.mjs`, as an absolute one.

## Accounts

`POST /v1/agent-host` takes the usual `{"action", "params"}` body, needs
`lab:admin`, and acts only on the caller's own accounts:

| Action | Params | Does |
| --- | --- | --- |
| `agent_host.accounts.list` | `provider` (optional: `claude` or `codex`) | lists the caller's accounts, defaults first |
| `agent_host.accounts.add` | `provider`, `label`, `token` (Claude only) | adds an account; a Claude `token` is what `claude setup-token` prints, or an `op://vault/item/field` reference; a Codex account returns the login command |
| `agent_host.accounts.remove` | `account_id` | removes the account, its sealed token and its Codex home (destructive) |
| `agent_host.accounts.set_default` | `account_id` | makes it the default for sessions that name no account |
| `agent_host.accounts.check` | `account_id` | checks whether a session can start under it |
| `agent_host.accounts.login` | `account_id` | returns the `codex login --device-auth` command that signs a Codex account in again, in that account's `CODEX_HOME` |

`help` and `schema` describe these actions. A token is never returned.

## Files and limits

Everything lives under `<root>/agent-host/`:

| Path | Holds |
| --- | --- |
| `sessions.sqlite3` | the session index |
| `accounts.sqlite3` | accounts and the sealed Claude tokens |
| `account-encryption.key` | the key that seals those tokens |
| `codex/<account id>/` | each Codex account's `CODEX_HOME`, including the `auth.json` Codex writes itself |
| `workspaces/<session id in hex>/` | the files of each session with no working directory, until it is disposed; not part of a [state export](../runtime/DISASTER_RECOVERY.md) |

The limits are fixed in code:

| Limit | Value | When it is reached |
| --- | --- | --- |
| Running agents | 20 | `N agents are running, the limit; close a session before starting another` |
| New sessions | 10 a minute | `N sessions were created in the last 60s; wait before creating more` |
| Idle stop | 30 minutes, checked every 5 | an adapter with no running turn and no subscribed client is stopped; its next turn reattaches it. An agent that advertises neither `loadSession` nor `sessionCapabilities.resume` cannot open a session again, so it keeps running, and keeps its slot, until the session is disposed or the agent exits, which ends that conversation |
| `listSessions` page | 100 sessions | the default and largest page |
| WebSocket message | 4 MiB | the largest message or frame the route accepts |
| Client queue | 4,096 messages | a client that falls this far behind is disconnected and must reconnect |
| Active-client grace | 30 seconds | a disconnected client stays among a session's active clients this long |
| Adapter stdout line | 16 MiB | the adapter is stopped, as if it had exited, with a `_labby/provider_output` notice |
| Adapter stderr line | 64 KiB | the rest of the line is dropped |

### Troubleshooting

- **404 on `/v1/agent-host`**: the route is not mounted; see
  [Availability](#availability).
- **`the agent host accepts browser connections only from this host's origin`**:
  a browser's `Origin` host and port must equal the request's `Host` header
  (the scheme is not compared). A reverse proxy that rewrites `Host` must pass
  the original one through.
- **`agent_host_peer_refused` (HTTP 401, 403 or 404)**: the linked Labby has no
  agent host, or the link token lacks `lab:admin` there. The relay sends the
  bearer token from `bearer_token_env` and the link's `headers` and
  `headers_env`; it does not check the link's `enabled` setting.

## Linked Labbys

Labbys link to each other as ordinary MCP upstreams. `GET /v1/agent-host/peers/{name}`
(a WebSocket, `lab:admin`) reaches a linked Labby's agent host through this one: Labby
opens that Labby's `/v1/agent-host` with the link's own bearer token and copies text
frames both ways, unchanged. A link URL ending in `/mcp` keeps what
comes before it, so `https://proxy/labby-a/mcp` relays to
`wss://proxy/labby-a/v1/agent-host`. Any other path is taken as a protected route, so
`https://labby/mcp/team-skills` relays to `wss://labby/v1/agent-host`. The peer checks its own scopes, owners and limits, so the
link token needs `lab:admin` there. The peer sees only the link token, so every caller
relayed through one link is the same owner there: they share that owner's sessions and
accounts on the peer. Only an upstream that named itself `labby` when the
gateway connected, reached over HTTP with `bearer_token_env`, is relayed; an OAuth
link's token is never handed out this way. Clients find linked Labbys in
`gateway.status`, whose `server_name` is `labby` for each.

## Why this is not the retired ACP service

Labby retired its standalone ACP service in July 2026 because of scope. Two
things are different now:

- **AHP clients exist.** Clients render AHP session state themselves (VML's
  Domino page, phone clients, CLIs), so Labby no longer carries its own chat
  events or SSE stream. Labby's own chat, Phoenix, is one of these clients: it
  talks AHP to this host from the browser, through Microsoft's
  `@microsoft/agent-host-protocol` client, and adds no server code.
- **The host is generic.** It knows AHP, ACP and Labby's own accounts and
  access model, nothing product-specific. Products sit on top as AHP clients.

The ported piece is the ACP client runtime. The
retired service names, routes and feature flags stay retired and stay in
[`scripts/check-retired-features.sh`](../../scripts/check-retired-features.sh).

## Ownership

`crates/labby-agent-host` is surface-neutral. The `labby` product crate owns
the WebSocket upgrade route, the admin actions and their ActionSpecs, and the
installation's account file and its sealer.

| Module | Owns | Implements |
| --- | --- | --- |
| `host` | connections, channels, sequence numbers, subscriptions, replay after reconnect | uses `SessionStore`, `ProviderRuntime`, `AccountResolver` |
| `provider` | adapter processes per account, ACP connections, agent-to-client requests | `ProviderRuntime` |
| `store` | the session index in SQLite | `SessionStore` |
| `accounts` | Claude and Codex logins, health, the per-adapter and per-session picker | `AccountResolver` |
| `map` | AHP to ACP and back, steering, elicitation, history replay, verbatim passthrough | `Mapper` (`AcpMapper`) |
| `mcp_token` | when a session's MCP endpoint is minted and revoked; the product crate's `dispatch/agent_host/mcp_tokens.rs` mints and checks it | `McpTokens` |

The shared types and traits live in the crate root. Raw ACP payloads cross the
seams as JSON so that the mapper decides what each one becomes.

## Mapping

`map::AcpMapper` is ported from [hydra-ahp](https://github.com/smagnuso/hydra-ahp)'s
bridge (MIT). Every state change goes through the `ahp` crate's reducers.

| AHP | ACP |
| --- | --- |
| `chat/turnStarted` | `session/prompt`; its answer ends the turn (`chat/turnComplete`, `chat/turnCancelled` or `chat/error`) and its token counts become `chat/usage` |
| `chat/turnCancelled` | `session/cancel`; what the agent still sends for that turn is dropped, and a turn started meanwhile sends its prompt once the cancelled one settles |
| `chat/turnResume` | `session/prompt` again with the turn's message, after the host reattached the agent |
| `chat/pendingMessageSet`, kind `steering` | `_session/steering`; once injected, the running turn completes and a new one carries the message, after any open approval or question is answered and any running tool call finishes; queued messages wait for the prompt to end. With no turn running, the message starts one |
| `chat/toolCallReady` with options, answered by `chat/toolCallConfirmed` | `session/request_permission`, answered with the option the client picked |
| `chat/inputRequested`, answered by `chat/inputCompleted` | `elicitation/create` forms; an answer that misses a required field or a limit is asked again with the drafts kept |
| `chat/responsePart`, `chat/delta`, `chat/reasoning` | `agent_message_chunk`, `agent_thought_chunk` |
| `chat/toolCallStart`, `chat/toolCallReady`, `chat/toolCallContentChanged`, `chat/toolCallComplete` | `tool_call`, `tool_call_update` |
| a synthetic `plan` tool call | `plan`, and `plan_update` item lists and `plan_removed` (markdown plans pass through) |
| `chat/responsePart` `systemNotification`, the update under `_meta.acp.compaction` | `compaction_update`, once per status change |
| `chat/usage` `_meta.context` | `usage_update` |
| `session/titleChanged` | `session_info_update` title |
| the session config: `mode`, and each config option under its id, all `sessionMutable` | the `modes` and `configOptions` of the agent's session result. When an option has the id or the category `mode`, that option sets the mode and `modes` is ignored |
| `session/configChanged` from a client | `session/set_mode` or `session/set_config_option`, one at a time; a value the agent does not list is rejected, and a change it refuses or does not answer in 30 seconds goes back to its value, with the reason under `_meta.acp`. When one change names several settings and one resets another, the reset one is set once more. A message that starts a turn after a change waits for it, and is not sent if any part of the change fails. A steering message for a turn that already runs does not wait |
| `createSession` `config` | the same calls, before the session is ready; each value that did not take is under `_meta.refusedConfig` with why |
| `session/configChanged` from the host | `current_mode_update`, `config_option_update`; the latter lists every option, so it also replaces the config schema and `_meta.acpSession.configOptions` |
| `chat/responsePart` `systemNotification`, severity under `_meta.acp.notice` | `notice` (the host advertises `session.notices`); between turns it shows as a short turn of its own, or in the next turn when the last one can still be resumed |
| `chat/turnsLoaded` | the replay of `session/load`, between the provider's `_labby/history_started` and `_labby/history_loaded` |
| `session/metaChanged` `_meta.acp` | everything else, including URL elicitations and any other agent request, which stays open for a client |

Three newer ACP pieces are left out on purpose. The host does not advertise
`session.cursors`: on ACP v1 a cursor only serves `session/fork`, and the host
offers no AHP forks yet. ACP moved `session/rewind` to v2 on 2026-12-16, so
`chat/truncated` stays refused. The host has no use for `session/status`: it
starts an agent when a session needs one.

## Starting a session

`createSession` takes what a client wants of the agent's ACP session:

| Field | Becomes |
| --- | --- |
| `config.account` | the Labby account the adapter runs under, fixed for the session. The name is reserved: a custom agent's own option with the id `account` cannot be set here, only once the session is ready |
| `workingDirectories` | the agent's working folder (`file:` URIs on the host). With none, the session runs in its own private folder, `agent-host/workspaces/<session id in hex>/` under the installation root, the same on every start and removed when the session is disposed; a new session with that id discards a folder left behind, and one that fails to start removes the folder made for it. Clients get its path under `_meta.acp` (`{"method": "createSession", "workingDirectory", "note"}`). An id over 120 bytes needs a working directory |
| any other `config` key | the agent's mode or config option of that id, set before the session is ready. One that did not take is under `_meta.refusedConfig` with why, and reaches clients under `_meta.acp` as `{"method": "createSession", "configId", "error"}` |
| `_meta.acp.sessionId` | `session/load` (or `session/resume`) of that agent session instead of `session/new`, so a session started outside the host continues in it. One that a host session already runs is refused: as not found for another owner, and as a conflict naming that session for its own owner |
| `_meta.acp.mcpServers` | ACP `McpServer` objects sent after the host's own; stdio always, HTTP and SSE only when the agent advertises them, otherwise the start fails naming the server |
| `_meta.acp.systemPrompt` | ACP `systemPrompt` when the agent advertises `sessionCapabilities.systemPrompt`; otherwise an `append` prompt's text leads the first prompt the host sends in that session, resumed or not and across an idle stop, and the provider's `_labby/instructions_in_prompt` notice says so |

The servers and the system prompt are sent on every reattach. A server's
headers or environment can hold secrets, so they are never in the session
index in the clear: they are kept beside it in `agent_session_extras`, sealed
with the accounts' at-rest key and bound to the session, so a session restored
after Labby restarts gets them again. Whether a prompt has already carried the
instructions is kept with them, so a restored session is not given them twice.
Extras that cannot be read back reach clients under `_meta.acp`
(`{"method": "restore", "error"}`), and the session starts without them, on the
agent's own settings, its mode included. The saved copy is left as it is, so a
Labby restart can read it again; until then, settings changed in that session
apply but are not saved. A copy that no restart can read, for example because its
key is gone, needs a new session.

`resolveSessionConfig` answers before a session starts. Only the account is
known then: `schema.properties.account` lists the owner's accounts for the
provider, and `values.account` is the client's pick when it is one of them,
else the default. The agent's own modes, models and options appear in the
session's config once it is ready; starting values for them go in
`createSession`'s `config` unchanged, so `resolveSessionConfig` echoes them.

## Labby's MCP endpoint for agents

Each start or resume of a session's adapter gives the agent Labby's MCP server
as `labby`, an HTTP MCP server at Labby's MCP URL with a bearer token Labby
signs for the session's owner:

- **Owner's tools, never the agent host.** The token carries the owner's
  scopes without `lab:admin`, which `/v1/agent-host` requires, so an agent
  cannot start agents through Labby, and admin-only actions refuse it. In its
  place the token carries `lab`, the right to run tools that `lab:admin`
  implies.
- **Not an administrator's OAuth connections.** An upstream that an
  administrator connected with OAuth is stored under the shared gateway
  credential, which only `lab:admin` reaches. An agent looks up its owner's
  own connection instead, so without one that upstream's tools are missing or
  ask for sign-in. Upstreams with bearer, stdio, client-credentials or Team
  credentials are not affected.
- **Live only while the adapter runs.** Its client id is `labby-agent-host`,
  and Labby's auth layer accepts such a token only while its session's adapter
  runs, and for at most 7 days. Disposing, an idle stop, an adapter exit or a
  Labby restart ends it, and the next start mints a new one. Removing the
  owner from the allowed users ends it too, and no new one is minted from
  their earlier sign-in.
- **OAuth sign-ins only.** It is minted only for an owner who reached the
  agent host with a Labby OAuth access token, since it stands in for that
  token. An owner who has only used a project credential, static bearer or
  browser session since Labby started gets none, and the reason reaches
  clients under `_meta.acp`
  (`{"method": "createSession", "mcpServer": "labby", "error"}`), as it does
  on a Labby without OAuth.
- **No verified identity.** The token names no identity provider, so routes
  that need a verified identity refuse it.

A restored session's history loads when its next turn reattaches the agent,
not when a client opens it. AHP has no action that sets a config schema, so
the session config lands in the session's state before it is ready and reaches
clients in their snapshot. A client that subscribed before `session/ready` (or,
for a restored session, before its first turn reattached the agent) gets the
schema by subscribing again; the agent's modes and options also reach it at once
under `_meta.acpSession`. A config change on a session whose agent was stopped
starts the agent again to apply it; if the agent cannot start, the reason
reaches `_meta.acp` and the change goes back to the agent's value. When a
message sent right behind the change does start the agent, the change is made
first.

A restarted agent is set back to the settings it had last confirmed, and to
those `createSession` named that it took, before its next message goes out. If
one does not go back, that message is not sent and the turn's error says which
setting changed. When a settings change was what started the agent, the next
message says so, unless that change set the lost setting again. A setting the
agent refused or had stopped offering is forgotten. One it did not answer for
is asked for again on its next start, and forgotten when it gets no answer the
second time in a row, since it may be what stops the agent. All of a start's
settings share one 30 second limit, since Stop waits behind them.

An agent under its own `[agent_host.<name>]` runs with its own login, which
every admin of this Labby shares. Naming an account for one is refused. The
session index is at version 3 since these agents exist, and an older Labby
refuses to open it, and also refuses a configuration with such a table: to go
back, remove the `[agent_host.<name>]` tables and move
`agent-host/sessions.sqlite3` aside, which drops the session list but not the
agents' own history.

## Contract

- **Nothing is dropped from what the agent sends.** Any ACP notification,
  `_meta` field or extension method without a typed AHP mapping goes to clients verbatim as
  `session/metaChanged` under `_meta.acp`. Provider events travel on a bounded
  channel that applies backpressure rather than discarding. Adapter stderr and
  other non-protocol lines are redacted and cut to 2,048 characters. Lines no
  single owner's session may see (written before a session exists, or by a
  Claude or custom adapter that several owners share, or that is opening
  another owner's session) are logged, not forwarded. An agent that gives a new
  session an id one of its open sessions has is refused that session. A
  stdout frame over 16 MiB stops the adapter (see
  [Files and limits](#files-and-limits)).
- **Client actions the agent cannot follow.** `chat/truncated` is refused
  (`this host cannot truncate an agent's history; start a new chat`), because
  ACP v1 cannot remove turns from an agent session. The host offers no
  customizations or MCP servers in AHP state, so `session/customizationToggled`
  and `session/mcpServer*Requested` have no effect. Working-directory actions
  change AHP state only; a running agent is not told.
- **The host never auto-approves.** Permission requests and elicitations go to
  clients and wait for an answer. Full-access modes are something a client
  asks for.
- **Admin only.** An agent session is a shell on a real machine. The route
  requires Labby authentication with `lab:admin`, and it is never
  reachable through Code Mode or an agent session's own MCP token, so agents
  cannot start agents through Labby.
- **Owner-scoped protocol access, not a sandbox.** Sessions and accounts
  belong to one principal, and every AHP read and action checks the owner,
  not only listing. The agents themselves share one trust domain: every
  owner's adapters run as Labby's OS user, Claude sessions with the same
  config folder share one `claude-agent-acp` process, all sessions of a custom
  agent share one process of it, and an agent can read
  any file that user can, including other owners' Codex logins and session
  transcripts. Through the linked-Labby relay, every caller acts on the peer
  as the link token's one identity there. Give `lab:admin` only to principals
  you would trust with a shell as Labby's OS user.
- **Credentials.** A Claude token is sealed in
  `<root>/agent-host/accounts.sqlite3` with `account-encryption.key` from the
  same directory. It is opened only to
  start a session and is sent to the adapter in that session's `session/new`
  request (`_meta.claudeCode.options.env`). A Claude account's `token` may be
  an `op://vault/item/field` reference instead of the token; Labby reads it
  once with the [1Password CLI](../runtime/ENV.md#1password-references) and
  seals the value. Codex keeps its own `auth.json` in each account's
  `CODEX_HOME`, so Labby holds no Codex token. Tokens never appear in configuration, the action log or errors, and
  Labby redacts known secret shapes in adapter output before forwarding or
  logging it.
- **Protocol pins.** AHP is pinned to 1.1.0 and serves only its stable root,
  session and chat channels; terminal, changeset, canvas, annotation and
  automation channels are not served. ACP stays on protocol v1, and the host
  stops an adapter that picks any other version.
- **Capabilities first.** The host calls `session/load`, `session/resume`,
  `session/close` and `session/list` only when the adapter advertised them,
  gives Labby's HTTP MCP endpoint and a client's HTTP and SSE MCP servers
  only to an adapter that accepts them, and sends images, audio or embedded files in a prompt only
  when `promptCapabilities` allow them. It answers `fs/*` and `terminal/*` requests
  (which it never offers) with Method not found, and an elicitation in a mode
  it did not advertise with Invalid params.

## ACP client conformance

The official ACP Test Compatibility Kit (`agentclientprotocol/acp-tck`) tests
agents, and the host is an ACP client, so the host is checked instead against
the client requirements in the ACP Java SDK's protocol-conformance roster.
`crates/labby-agent-host/src/provider/conformance_tests.rs` drives the real
provider runtime against a scripted agent (`mock_acp_agent.py`) that records
every line the host writes, and each test names the roster IDs it checks. The
tests of settings, and one of a whole turn, run a custom agent behind the full
host, with its real store, accounts and mapper, from an AHP client.

`tools/verification/conformance/acp/client-requirements.json` gives every
client and both-role requirement in that roster, pinned by commit and digest,
one status: `tested`, `not_applicable` (a feature the host never uses, such as
`authenticate` or `$/cancel_request`), `client_application` (display and
consent that belong to the AHP client), `permission` (a MAY with nothing to
verify) or `untested`. `scripts/ci/test_acp_client_conformance.py` fails when a
test cites a requirement that is not marked `tested`, or a `tested` entry names
a test that does not cite it. CI runs it in the `docs-check` job whenever the
checker, `client-requirements.json` or the host's Rust sources change.

## AHP shared test cases

The AHP project's own test cases, `types/test-cases` in
`microsoft/agent-host-protocol`, are fetched with git on first use, pinned to
the release commit of the `ahp` crates the host uses (`AHP_RELEASE` in
`host/ahp_fixtures.rs`; bump it with them), and kept in the temp dir. The
tests fail if the download fails. Two tests run them on the host rather than
on the SDK:

- `host::ahp_fixtures` puts each root, session and chat reducer fixture's
  initial state on a channel, applies its actions through the host's commit
  path, and checks that the host accepts each one (an unknown action type is
  refused, which leaves the state alone), adds no action of its own, and ends
  in the expected state.
- `initialize_follows_the_shared_version_negotiation_cases` sends each
  version-negotiation case as `initialize` and checks the chosen version, the
  unsupported-version error or the invalid-params error.

The round-trip cases test the SDK's encoders, which the host uses unchanged,
so the `ahp-types` crate's own tests cover them. Fixtures for the channel
kinds the host does not serve (terminals, changesets, canvases, annotations,
automations) are left out.

Pools of lent logins, sharing with linked Labbys, and agents in Dev Containers
are later phases and are not part of this contract yet.
