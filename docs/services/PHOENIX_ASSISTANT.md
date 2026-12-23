---
title: Phoenix Assistant UI and App Server Event Contract
created: "2026-09-16"
updated: 2026-12-23
---

# Phoenix Assistant UI and App Server Event Contract

Phoenix is the conversational surface inside Labby's web UI. When the caller
can open Labby's agent host (`/v1/agent-host`, see [Agent host](AGENT_HOST.md)),
Phoenix is an AHP client of it: it starts sessions of Claude, Codex or any
other configured agent there,
mirrors their state with the protocol's own reducers, and shows each tool
approval for the operator to answer, since the host never approves by itself. An
agent's question can only be declined there so far. A link that the agent asks to
have opened shows its whole address and site, and the operator opens it and says
so, or declines. Phoenix does not open one that is no web address or that has a
name or password in it. Reviews, diagnostics and MCP App display stay with the Codex
App Server provider. Sessions start in the working folder
on the host that the operator sets in Phoenix settings, and Phoenix stops
watching a session when it leaves it, so the host can stop idle adapters.
Phoenix uses the agent host only when it answers within 4 seconds and the
caller has an account for at least one of its agents. Otherwise (unreachable,
refused, slow, or no account) Phoenix falls back to that provider without
showing the reason. When that provider is not available either, a reachable
host with a configured agent that brings its own login is used. A dropped connection is reopened with a new client id and
fresh snapshots, not AHP reconnect replay, and a turn being sent when it drops
fails.

One button in the composer names the agent and its model, and opens every
setting that agent offers: account, model, effort, mode and any option of its
own. The names and choices are the agent's; Phoenix lists none itself.

- **Before a chat**, the choices come from `resolveSessionConfig`. An agent
  tells the host its settings only when a session starts, so until its first
  chat there is only the account to choose. A setting left on "Agent's default"
  is not sent. Phoenix keeps the picks for each agent until the page is closed.
- **During a chat**, a pick changes the running session. The account can't change
  there. When the agent refuses a change, the setting goes back to its old value and
  Phoenix shows the agent's reason. Picking another agent starts a new chat with
  the next message.

The rest of this document describes the Codex App Server provider, where App
Server is the event authority.
The alternative OpenAI-compatible provider currently accepts text-only messages
and does not support active-turn steering, Codex reviews, or Codex diagnostics;
the status response reports provider-specific capabilities. The UI must preserve
the selected provider's event chronology instead of grouping tool activity into
a synthetic block before or after the response.

Official protocol reference: https://developers.openai.com/codex/app-server.md

## Conversation invariants

- The composer remains editable while a turn is running.
- If App Server exposes turn steering, submitting during an active turn steers that turn.
- User guidance sent while a turn is active is persisted into the visible transcript.
- Attachment-only turns are valid.
- Pasting files into the composer adds them to the attachment tray.
- Assistant text, reasoning, tools, hooks, Skills, subagents, web searches, file changes, commands, usage/status events, and other safely parseable App Server items appear at the point in the timeline where the server emitted them.
- Consecutive calls of the same activity key collapse into one graph node. Details stay collapsed by default.
- Tool/event nodes are icon-only at rest; labels/details are available through accessible labels, title/hover affordances, and expansion.
- Reasoning is available as the server emits it, but collapsed by default. Labby does not fabricate hidden model reasoning.

## Event ordering

The backend stamps every retained event with a monotonic `sequence` and `received_at_ms`. The frontend merges those events with timestamped user/assistant messages. App Server `item/agentMessage/delta` notifications become assistant-text chunks so a tool invoked between two chunks is visibly between those chunks.

The turn collector must prefer the complete chronological delta stream when App Server returns multiple `agentMessage` items. Treating the last completed `agentMessage` item as the whole answer truncates earlier text and is a regression.

## App Server item taxonomy

Phoenix recognizes the documented item families, including:

- `agentMessage`
- `plan`
- `reasoning`
- `commandExecution`
- `fileChange`
- `mcpToolCall`
- `dynamicToolCall`
- `collabToolCall` (subagents)
- `webSearch`
- `imageView`
- `contextCompaction`

It also preserves supported hook/model/status events. Unknown started/completed item types are shown as a generic icon node instead of being silently discarded.

## Attachments

Codex App Server's official turn inputs are text, image URL, and local image. The browser cannot safely hand arbitrary local paths to a remote container, so Labby transports:

- PNG/JPEG/WebP images as data URLs, up to 5 MiB each.
- supported audio as a compatibility input for deployed App Server builds that advertise audio.
- UTF-8 text/code files up to 512 KiB by decoding them server-side and converting them into a documented text input containing the filename and content.

Unsupported binary files are rejected with a user-visible explanation rather than silently dropped. A turn requires text or at least one valid attachment. Maximum attachment count remains four.

## Context meter

Use App Server's aggregate `tokenUsage.total.totalTokens` when present. Only fall back to summing the latest input/output counters when the aggregate total is unavailable. Using only the last-turn counters makes the context bar appear to move backward or report a false low value.

## Verification oracles

The focused suite covers:

- multi-item assistant responses cannot lose their first chunk;
- chronological `text -> tool -> text` rendering;
- reasoning remains collapsed in its chronological slot;
- consecutive identical MCP calls group into one icon-only node;
- hooks and subagents get distinct timeline semantics;
- aggregate context usage parsing;
- attachment-only and text-file input conversion;
- status capabilities truthfully report supported inputs/events.

Browser regression coverage should additionally exercise paste, steering while streaming, expansion/collapse, keyboard focus, and screenshot comparison against the approved Phoenix mock.

## Provider and account controls

The authenticated Phoenix HTTP surface supports caller-scoped provider overrides
through `phoenix.provider.configure` and `phoenix.provider.reset`. Standard
OpenAI-compatible providers use their models and chat-completions endpoints;
they do not need Labby's legacy session-gateway routes. Overrides and API keys
are held server-side until restart, never returned in status, and apply to new
sessions. Existing sessions retain their backend. Codex executable/home/workspace
paths remain operator configuration, never browser parameters.

`phoenix.account.login.start`, `.read`, and `.cancel` implement Codex device-code
sign-in. The UI must explicitly identify this as the **shared instance Codex
account**, not a personal per-caller account. Only the caller who started a flow
can inspect/cancel it. There is at most one pending flow; it expires after fifteen
minutes. Verification URLs are restricted to HTTPS on `auth.openai.com`.

## Revision and settings controls

`phoenix.session.configure` changes subsequent-turn model/effort. Query
`phoenix.models.list` with `session_id` to use that conversation's provider even
after the caller changes their default. Legacy session gateways expose reasoning
profiles through model IDs; incompatible effort changes are rejected. Standard
providers receive `reasoning_effort` when selected.

`phoenix.turn.revise` requires the user-message index and `expected_revision` from
`phoenix.session.read`. It replaces that message and subsequent history. Codex
uses `thread/read` and `thread/rollback`; standard providers rebuild the retained
message history. Legacy gateways do not expose revision support. Attachment-bearing
and steering messages cannot independently be revised. The UI must bind revision
state to the session ID and honor both session/message `can_revise` values.

## Interactive questions and runtime policy

Codex `item/tool/requestUserInput` requests become
`phoenix/userInputRequested` events. Submit one answer per question using
`phoenix.input.respond`; successful responses produce `phoenix/userInputResolved`.
Questions are bounded, caller/session scoped, and retire when the turn completes.
The UI must only enable questions for `active_turn_id`. Responses are not copied
into retained event payloads, including secret answers.

The existing read-only sandbox and never-approval policy remain in force.
Permission elevation, arbitrary dynamic tool execution, and MCP elicitation are
explicitly declined; the audit event must remain visible. This adapter does not
claim to support unrestricted App Server operations or realtime voice.
