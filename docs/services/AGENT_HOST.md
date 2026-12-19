---
title: "Agent Host"
created: "2026-12-19"
updated: "2026-12-19"
---

# Agent host

The agent host lets AHP clients start, watch and steer coding agents through
Labby. It speaks the [Agent Host Protocol](https://github.com/microsoft/agent-host-protocol)
(AHP) 1.1 to any number of clients over one WebSocket, and drives Claude and
Codex over ACP v1 through their official adapters (`claude-agent-acp`,
`codex-acp`), each under one of the owner's accounts. Every client subscribed
to a session sees the same ordered action stream, and every agent session gets
a Labby MCP endpoint scoped to its owner, so agents get the owner's tools.

Status: in development. The runtime lives in `crates/labby-agent-host`. The
host core serves `GET /v1/agent-host` (a WebSocket, `lab:admin`, same-origin
for browsers), which answers `service_unavailable` until the provider runtime,
store and accounts are wired in. No action or configuration is registered
yet, and the service is absent from the generated catalogs until it is.

## Why this is not the retired ACP service

Labby retired its standalone ACP service in July 2026 because of scope. Two
things are different now:

- **AHP clients exist.** Clients render AHP session state themselves (VML's
  Domino page, phone clients, CLIs), so Labby no longer carries its own chat
  events, SSE stream or browser chat UI.
- **The host is generic.** It knows AHP, ACP and Labby's own accounts and
  access model, nothing product-specific. Products sit on top as AHP clients.

The ported piece is the ACP client runtime. The
retired service names, routes and feature flags stay retired and stay in
[`scripts/check-retired-features.sh`](../../scripts/check-retired-features.sh).

## Ownership

`crates/labby-agent-host` is surface-neutral. The `labby` product crate owns
the WebSocket upgrade route, the admin actions and their ActionSpecs, and the
access-store bindings for accounts.

| Module | Owns | Implements |
| --- | --- | --- |
| `host` | connections, channels, sequence numbers, subscriptions, replay after reconnect | uses `SessionStore`, `ProviderRuntime`, `AccountResolver` |
| `provider` | adapter processes per account, ACP connections, agent-to-client requests | `ProviderRuntime` |
| `store` | the session index in SQLite | `SessionStore` |
| `accounts` | Claude and Codex logins, health, the per-adapter and per-session picker | `AccountResolver` |
| `map` | AHP to ACP and back, steering, elicitation, verbatim passthrough | |
| `mcp_token` | the session-scoped MCP endpoint and its token | |

The shared types and traits live in the crate root. Raw ACP payloads cross the
seams as JSON so that the mapper decides what each one becomes.

## Contract

- **Nothing is dropped.** Any ACP notification, `_meta` field or extension
  method without a typed AHP mapping goes to clients verbatim as
  `session/metaChanged` under `_meta.acp`. Provider events travel on a bounded
  channel that applies backpressure rather than discarding.
- **The host never auto-approves.** Permission requests and elicitations go to
  clients and wait for an answer. Full-access modes are something a client
  asks for.
- **Admin only.** An agent session is a shell on a real machine. The route
  requires Labby authentication with an admin-level scope, and it is never
  reachable through Code Mode or an agent session's own MCP token, so agents
  cannot start agents through Labby.
- **Owner-scoped.** Sessions and accounts belong to one principal and are
  checked on every read and action, not only on listing.
- **Secrets stay sealed.** Account credentials live in Labby's sealed
  credential store, reach the adapter only as process environment, and never
  appear in configuration, logs, the action log or errors.
- **Protocol pins.** AHP is pinned to 1.1.0 and uses only its stable root,
  session, chat and terminal channels. ACP stays on protocol v1.

Pools of lent logins, sharing with linked Labbys, and agents in Dev Containers
are later phases and are not part of this contract yet.
