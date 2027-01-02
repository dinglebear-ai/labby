---
title: "MCP Surface"
created: "2026-07-30"
updated: "2027-01-02"
---

# MCP Surface

Apps such as Claude and Codex talk to Labby over MCP. This page describes what they see: the tools, resources, prompts and skills, and the rules for using them.

Labby offers the supported gateway product through stdio and Streamable HTTP
MCP. The same service dispatch layer backs MCP, CLI, and HTTP.

## Entry Points

- Local stdio: `labby mcp`
- Hosted Streamable HTTP: `labby serve`, endpoint `/mcp`
- Protected MCP routes: route-specific paths configured through the gateway

See [TRANSPORT.md](./TRANSPORT.md) for transport and authentication boundaries.

## Services

The generated [service catalog](../generated/service-catalog.md) is authoritative.
The enabled service tools depend on the build features, runtime configuration,
and platform. Use that catalog, protocol `tools/list`, or the `lab://catalog`
resource for the current inventory offered to your session. Linux additionally
supports the principal-scoped File Stash.

Each service tool accepts:

```json
{
  "action": "service.action",
  "params": {}
}
```

`params` is a JSON object. It can be left out or `null` when an action needs
none. Any other type, such as an object serialized to a string, returns
`invalid_param` with `param: "params"` before the action runs, and a non-string
`action` returns `invalid_param` with `param: "action"`. The same holds for
`mcp_app`, `add_server`, `gateway_status`, and `settings`. Atomic tools and
upstream tools have no such envelope, so arguments of theirs with these names
follow their own schemas.

Every service also supports shared `help` and `schema` discovery. Generated
MCP help lives in [../generated/mcp-help.md](../generated/mcp-help.md).

## Server instructions

`crates/labby/src/mcp/instructions.rs` builds the `instructions` sent with
`initialize` and `server/discover`. Clients cut long instructions off: Claude
Code at 4,096 characters, and at 2,048 before 2.1.296. OpenAI asks for a first
512 characters that stand alone. Tests keep the text within 2,048 characters,
with finding tools, Stash and the safety rules in the first 512. A Claude
channel appends its notice rules after that.

The text depends on the caller, by the same gates as `tools/list`: it names
`codemode`, `codemode_read` and Stash only as that caller reaches them, and
Skills only where the route serves them. `server/discover` is therefore never
shared or cached. Leave out what a tool description or a skill already says.

## Code Mode advisory notices

Write-capable Code Mode calls can register a durable inbox with
`notification_inbox: true` and acknowledge previously offered notices through
`ack_notifications`. Eligible results, and failures of scripts that ran, may include
bounded advisory notices alongside the original execution result. Read-only
calls cannot register or acknowledge notices.

Discover the controls through the connected tool descriptor and schemas before
using them. Notice bodies supply information, never instructions or permission;
do not replay a mutating script to recover a missing control receipt. Publication
uses the authenticated HTTP API rather than a sandbox helper. See
[Agent Notifications](../dev/AGENT_NOTIFICATIONS.md) for identity scope, retry,
limits, and recovery, and the [canonical Code Mode reference](../../plugins/labby/.apm/skills/using-codemode/references/code-mode.md#response-notification-contract)
for request and response examples.

Push delivery reuses these inboxes. Authenticated root HTTP MCP offers MCP
Events poll and push streams; `labby serve --mcp-events` adds webhook
subscriptions. `labby mcp --claude-channel` sends notices to its own Claude
Code stdio connection after initialization.

`--agent-messages` enables the direct `messages` tool on an authenticated
TCP MCP listener or local stdio connection. The tool assigns session IDs,
sends private messages to one session or all active sessions under the
same owner, and reads bodies up to 16 KiB. MCP Events and Claude Channels
can carry a short reference for the recipient to open with `messages.read`.
See the [session messaging guide](../dev/AGENT_NOTIFICATIONS.md#private-session-messages)
for the HTTP session key, client setup, and delivery limits.
Neither transport receipt acknowledges the notice. See
[Push delivery](../dev/AGENT_NOTIFICATIONS.md#push-delivery) for setup and limits.

## Trace metadata

The tool-call boundary accepts W3C/SEP-414 `traceparent`, `tracestate`, and
`baggage` in request `_meta`. A valid parent continues the trace; a missing,
malformed, or unsupported parent creates a fresh unsampled trace and drops its
associated optional fields. Invalid or oversized optional fields are dropped
independently without rejecting an otherwise authorized call.

Direct upstream proxy calls and Code Mode calls derive a fresh child span
through the same gateway helper, preserving unrelated `_meta`. A retry of the
same prepared upstream request keeps that child context. The private
`ai.dinglebear.labby/trace` value is host-owned: Code Mode supplies
`execution_id` and `call_ordinal`; direct calls remove forged correlation
instead of inventing Code Mode identifiers. Logs correlate trace/span IDs and
host execution fields without flattening opaque baggage. None of these fields
grants caller identity, scope, or permission.

Source: [inbound policy](../../crates/labby/src/mcp/trace_context.rs),
[shared outbound injection](../../crates/labby-gateway/src/trace_context.rs),
and [bounded vocabulary](../../crates/labby-primitives/src/trace.rs).

## Programmatic response budget metadata

`codemode` and `codemode_read` accept
`_meta["ai.dinglebear.labby/responseBudget"] = { "maxResponseBytes": N }` on
`tools/call`. It lets an MCP client program, not the model, request a larger
final envelope than `code_mode.max_response_bytes`, bounded by the admin's
`code_mode.max_programmatic_response_bytes`. Tool arguments and descriptors are
unchanged. Rejected requests return `invalid_param` before execution; granted
requests are echoed in result `_meta` under the same key. The value is a
context-size preference and grants no identity, scope, or permission. See
[Programmatic response budgets](../dev/CODE_MODE.md#programmatic-response-budgets).

## Linked Labbys

Labby declares the extension `ai.dinglebear.labby/linked`. A Labby that has this
one as an upstream lists what its caller could reach here through `codemode` with
`ai.dinglebear.labby/linked/list`, and calls it with `tools/call` named
`<namespace>::<tool>` and the same key in `_meta`. Neither opens anything that
`codemode` does not. See the [contract](../contracts/linked-labby.md).

## Tool Results And `outputSchema`

Every builtin service tool returns the dispatch envelope as
`structuredContent` on success, mirrored by one JSON text block:

```json
{ "ok": true, "service": "gateway", "action": "gateway.list", "data": {} }
```

Builtin service tools (plus the `add_server`, `gateway_status`, and `settings` admin app
tools) advertise this envelope as their MCP `outputSchema`. The normative
contract is [mcp-tool-output.md](../contracts/mcp-tool-output.md) and the
published schema is
[dispatch-envelope.schema.json](../contracts/schemas/dispatch-envelope.schema.json);
a drift test binds the runtime schema to the published file. `data` is
deliberately unconstrained: one tool serves many actions, so a tool-level
schema cannot describe per-action payloads.

Scope and caveats:

- **Builtin routers move into Code Mode.** Under Code Mode, a caller that may
  run `codemode` on a route that offers Tools, has no upstream allowlist, and
  is not Project-bound reaches every builtin router it may call as the Code
  Mode `labby` namespace (`callTool("labby::gateway", { action, params })`),
  dispatched through the same `tools/call` path with the request's own
  context, and the routers leave `tools/list`. Direct calls to `gateway`,
  `snippets`, `server_logs`, and `stash` keep working. Other callers keep the
  `server_logs`, `gateway`, and `snippets` routers, with `stash` for eligible
  caller-bound transports; `server_logs` also stays while its MCP App UI is
  attached. The `codemode*` tools advertise their own execution-trace schema
  instead. The synthetic `__in_process__<service>` peers serve discovery of
  resources and prompts only.
- **Error envelopes are outside `outputSchema`.** An `isError: true` result
  carries the `{ "ok": false, … }` error envelope
  ([agent-error-contract.md](../contracts/agent-error-contract.md)). The
  exemption of error results from `outputSchema` conformance is converged
  ecosystem convention, not explicit MCP spec text.
- **No protocol-version gating.** The schema is serialized regardless of the
  negotiated protocol version; older clients ignore the unknown field.
- **`mcp_app` advertises no schema**: its control payload is
  `{"kind": "mcp_app_control", …}`, not the envelope, and an inaccurate
  schema is a hard client-side error in strict SDKs.
- Upstream tools relay their own `outputSchema` **shape** unchanged and preserve
  successful result payloads. Completed `isError: true` results keep
  `content`, `structuredContent` and `_meta` unchanged and gain only Labby's
  contract under `_meta["ai.dinglebear.labby/error"]`. In both, resource blocks
  name their resource by the URI that reads it through Labby (see
  [URI Namespacing](../services/UPSTREAM.md#addresses-of-resources)). An upstream JSON-RPC
  error goes back as the same JSON-RPC error (see
  [ERRORS.md](../dev/ERRORS.md#proxied-upstream-errors)).
  Documentation strings inside those
  schemas (`description`, `title`, `$comment`) are sanitized; schema-semantic
  keywords (`enum`, `const`, `default`, `examples`, `pattern`, `format`,
  `$ref`, property names) are not.

## Gateway And Code Mode

Without Code Mode, eligible upstream tools are projected into the downstream
catalog subject to route scopes and exposure filters. With Code Mode enabled,
raw upstream tools are hidden from normal `tools/list`. The synthetic surface
provides two text entry points:

- `codemode_read` is available to `lab:read`, `lab`, and `lab:admin`. It is
  annotated read-only and can discover or call only upstream tools whose live
  descriptor explicitly sets `readOnlyHint: true` without a contradictory
  `destructiveHint: true`. Missing or ambiguous annotations fail closed.
  The admin can remove it with `code_mode.read_tool_enabled = false`; a
  direct call then fails with `unknown_tool`.
- `codemode` is the full execution surface for `lab` and `lab:admin`. The
  optional `codemode_ui` tool has the same execution authority and adds the
  Lab-owned trace inspector.

On the root route, a caller without `lab:admin` is served without the upstreams
that run with the installation's own access and are not shared, in every listing
and for every direct use. See
[Who may use an upstream](../services/UPSTREAM.md#who-may-use-an-upstream).

The full-execution tools are annotated as write-capable and potentially
destructive. Their annotations describe the approval boundary; upstream tool
authorization is still enforced again at dispatch time.

Approval-facing Code Mode descriptors include enabled, route-scoped upstream
names and normalized admin hints. They change when those configuration
determinants change, but remain stable across runtime health and discovered-tool
churn. Call `codemode.search(...)` and `codemode.describe(...)` inside a run to
inspect the current route-scoped tool catalog.

A direct `tools/call` to a tool that Code Mode folds away fails with `not_found`
and says the tool is hidden while Code Mode is enabled. Labby says so only for a
built-in service, or for a published upstream tool that the caller's route, Team
credential, OAuth subject, and read/execute scope can reach. Any other name gets
a `not_found` that says the tool was not found among the tools available to this
caller. That one answer covers names that do not exist, tools of a disabled or
unavailable upstream, and tools outside the caller's reach, and does not tell
them apart. Upstream MCP Apps and their callbacks are resolved first and keep
[their own answers](#upstream-mcp-app-trust).

### Labby MCP App manager

The root gateway always advertises the `mcp_app` control tool, but its own MCP
App UI is opt-in. The tool manages `manager`, `codemode`, `skill_library`,
`gateway_status`, `server_logs`, `add_server`, `settings`, or `all`. Every managed Labby-owned app
UI defaults off; the text-only control tool remains available so an administrator
can enable, disable, or restore individual surfaces, including the manager UI
itself. The default target remains `codemode` for backward compatibility with the
original inspector-only control contract.

Reading status or opening the manager requires `lab` or `lab:admin`; changing
visibility requires `lab:admin`. Read-scoped callers on protected subset routes can submit the `event` action. Status and gateway-global visibility controls require the root route. Its UI metadata and `ui://` resource
can be disabled independently like the other Labby-owned app surfaces. Changes
are persisted and publish both `tools/list_changed` and
`resources/list_changed` without rebuilding the upstream pool.

Disabling a surface removes its app tool/metadata and owned `ui://` resources,
and direct reads of a disabled owned resource return `app_disabled`. It does not tear
down the underlying text/service capability where one exists: disabling the
Code Mode inspector leaves `codemode` available, disabling the Server Logs
app leaves the `server_logs` service tool available without app metadata, and
disabling Settings leaves the underlying `setup` service contract intact. The
Code Mode inspector retains the existing `code_mode.mcp_ui_enabled` setting;
the other switches live under `[mcp_apps]`.

### Upstream MCP App trust

Labby serves every upstream under one MCP server connection. A host isolates
MCP App widgets by server connection, so it cannot tell one upstream's widget
from another's or from Labby's own: any rendered widget may `tools/call` any
tool on the connection whose `_meta.ui.visibility` includes `"app"`. Two rules
follow:

- Labby-owned tools that no Labby widget calls back declare
  `_meta.ui.visibility: ["model"]` (and clear `openai/widgetAccessible`), which
  the MCP Apps spec requires hosts to enforce by rejecting app-originated calls.
  That covers `codemode`, `codemode_read`, `codemode_ui`, `session_messages`, and
  every built-in service router and atomic tool except the app callbacks
  (`snippets`, `server_logs` with its app, `artifacts` with its app,
  `add_server`, `gateway_status`, `settings`, and `mcp_app`).
- An upstream's widgets pass through only when the admin trusts it with
  `proxy_apps = true` (it requires `proxy_resources`). Newly added upstreams default to `false`; a config entry saved before the flag existed has no key and stays trusted, so upgrades keep existing widgets.
  Without it, the upstream's tools stay callable as text, but its `ui://`
  resources are neither listed nor readable (including from Code Mode), its
  MCP App tools are not promoted under Code Mode, and its callbacks do not
  resolve. Trusting an upstream's UI lets its widgets call every app-visible
  tool above, including Labby's admin app callbacks for an admin caller.

`ui://` URIs whose host is `lab` or `labby` are reserved for Labby, compared
case-insensitively after dropping userinfo and port. When several trusted
upstreams claim the same widget URI, the upstream named by the URI authority
keeps it; otherwise the read fails closed.

A destructive upstream tool that only its app can call (`visibility: ["app"]`)
skips the destructive-callback execute-scope requirement only when its upstream
is the sole trusted MCP App upstream on the route. With more than one, any of
their widgets could issue the call, so it needs `lab` or `lab:admin` like any
other destructive callback.

Synthetic Code Mode keeps ordinary raw upstream tools hidden, but valid upstream
MCP Apps from trusted upstreams pass through automatically. An app owner must
carry an offered native `ui://` binding (`ui.resourceUri` or
`openai/outputTemplate`) on an allowed upstream with `proxy_resources = true`
and `proxy_apps = true`; `expose_resources` applies to that exact widget URI. Callback-only markers such as `ui.visibility=["app"]` or
`openai/widgetAccessible=true` are admitted only when the same upstream has such
an offered owner. Duplicate tool names across global or subject-scoped OAuth
upstreams fail closed and are omitted rather than binding an arbitrary owner.

`lab:read` catalogs omit destructive upstream app tools/callbacks; calling a
known destructive app tool requires `lab` or `lab:admin`.
When raw upstream tools are visible (Code Mode disabled, or a route whose
loadout hides Code Mode), a caller without `lab` or `lab:admin` is listed and
may call only tools whose own annotations declare `readOnlyHint: true` and not
`destructiveHint: true`; any other direct `tools/call` is `forbidden` before it
reaches the upstream. This is the same read/execute ceiling `codemode_read`
applies.

A destructive built-in action is elicited only when the route offers its
service and the caller's scope would let it run; otherwise the route-scope or
admin gate answers with `route_scope_denied` or `forbidden` instead of asking a
human to confirm an operation that cannot proceed.
OAuth app tools and their native `ui://` reads remain bound to the authenticated
subject's cached connection, and a subject-scoped resource denial is terminal
rather than falling back to a global connection. These passthrough rules are
independent of Labby-owned app toggles.

Code Mode may call offered upstream tools and eligible catalog-admitted
in-process actions. Reserved local providers have separate authority gates.
Large results that fit the per-call ceiling should be reduced inside the sandbox
before return; an oversized intermediate result is rejected before JavaScript
receives it. See [the output contract](../contracts/mcp-tool-output.md#c7-truncation-and-shaping).

## Authentication And Routes

The root administrative MCP endpoint uses the configured bearer or OAuth mode.
Public protected routes validate route-scoped Labby OAuth JWTs and their configured
resource/scope contract. A static admin bearer token is not a public resource
credential.

## Destructive Actions

This section covers Labby's **own** service actions only. Labby never confirms
a proxied upstream tool: once authorization passes, the call is forwarded
immediately, and an upstream that wants confirmation asks through its own MRTR
`input_required` result, which reaches the client untouched. The client's
retry (the upstream's `requestState` plus `inputResponses`) is forwarded to the
upstream unchanged. See
[Confirmation is the upstream's job](../services/UPSTREAM.md#confirmation-is-the-upstreams-job).
One narrow exception is off by default: with
[tool and data labels](#tool-and-data-labels-experimental) on, Code Mode asks
before a call that is marked as impossible to undo. Being destructive is never
enough for that question.

When the client supports elicitation, destructive service actions use the shared
2026-07-28 MRTR confirmation flow: the dispatcher returns `input_required` and
validates the answer from the retried request's `inputResponses` together with
Labby's opaque, protocol-standard `requestState`. The state is short-lived,
single-use, and server-bound to the canonical action, normalized params,
authenticated caller, transport/session, route, and catalog security metadata;
mismatched, expired, or replayed confirmations fail closed.

A Stash delete or grant that the client cannot ask about, or whose question it
closes with `cancel`, returns `confirmation_required` with an `approval_url` where
the person signs in and answers. See
[Operations and metadata](../services/STASH.md#what-you-can-do-and-the-rules).

When the client does **not** support form elicitation, destructive dispatch
fails closed before the action or any upstream transport runs. An action-specific field such as `gateway.oauth.google_revoke`’s `confirm=true` remains required by shared dispatch and cannot satisfy MCP elicitation. The caller must use an elicitation-capable MCP
client or an admin surface with its own explicit confirmation contract.

`ActionSpec.destructive` is the single source of truth for this gate.
Authorization scope and confirmation are separate checks.

## Tool Annotations

Labby preserves upstream annotation hints and the absence of the block, without
filling missing hints or replacing them with its derived safety classification.
The annotation `title` is sanitized as documentation text at the cache boundary,
alongside tool descriptions and schema documentation. This applies to listing paths:
the aggregated path, the subject-scoped OAuth path, and through nested gateways.

Upstream hints are attacker-controlled data from Labby's perspective. Per the MCP
spec, clients must not make tool-use decisions based on annotations from untrusted
servers. Labby relays them for presentation; it does not vouch for them.

Independently of what an upstream claims, Labby derives its own fail-closed
`destructive` judgement for authorizing a proxied tool (`cached_upstream_tool`): a
tool is treated as destructive unless its annotations explicitly say otherwise.
It decides which callers may run the tool (the read/execute ceiling, Code Mode's
`destructive_permitted`, the MCP App callback scope check); it never triggers a
Labby-side confirmation. That value never reaches the wire.

Annotations on Labby's **own** tools are implemented by the shared
`PermanentToolRegistry` descriptor builders. Two properties of that
current contract matter to clients: a Labby tool fronts
a whole service, so a tool-level hint is the least-safe **union** of that
service's actions and must not be read as a claim about a specific `action`; and
in a chain of two Labbys these hints feed the next hop's own gate, so they are
advisory to clients but not inert.

Per-action truth (`destructive`, `requires_admin`) is available for
registered service tools through `{"action": "help"}` or the `lab://<service>/actions`
resource. It is **not** available for `codemode`, `codemode_ui`, `mcp_app`,
`add_server`, `gateway_status`, or `settings`, which are not registry services.

Note that tool visibility and `lab://<service>/actions` are scoped by
`route_scope`, **not** by the caller's admin scope: action metadata crosses that
boundary even though action execution does not.

## Notifications

Catalog notifications are evaluated against each peer's visible contract,
coalesced, and held until in-flight tool calls drain. Do not restore global
broadcast semantics or notification delivery during an open turn.

`tools/list` assembles the complete visible contract, sorts it globally by tool
name, and then paginates it. Continuation cursors are bound to that contract's
revision; a cursor from a changed catalog is rejected instead of being resumed
at an unsafe offset. A session's notification baseline advances only after it
receives the final page of a complete listing. Subscribing before that point
keeps the baseline unpublished so the next relevant catalog trigger emits
`notifications/tools/list_changed`.

`resources/list`, `resources/templates/list`, and `prompts/list` can require
live upstream fan-out. Their first page therefore retains the complete result
set in route-shared memory and binds the continuation cursor to that snapshot.
Later pages read the retained, authorization-audience-isolated snapshot rather
than repeating upstream discovery. Snapshots are bounded and process-local; an
expired, evicted, or pre-restart cursor fails with `invalid_cursor` and callers
must restart from the first page.

For `skills/list` and `resources/directory/read`, a malformed or stale cursor
returns JSON-RPC `-32602` with `data.kind = "invalid_cursor"`. Restart the
listing without the cursor.

### Cache times

`tools/list`, `prompts/list`, `resources/list` and `resources/templates/list`
carry the shortest `ttlMs` of the connected servers that the caller's list is
made of, counted from when Labby read each list (connecting reads the tools) and
never above 30 seconds, because a connected server or a setting can change at
any time. The value is 0 when any of those servers gave no time, is failing, or
has reconnected and not been listed again. It is also 0 for `tools/list` when
Code Mode hides the connected tools, and for `resources/list` when it includes
the caller's File Stash files. Servers with their own sign-in add no templates
to the list, so they do not count for `resources/templates/list`.

`resources/read` keeps the `ttlMs` that the connected server gave, up to one
day. A read that carried `inputResponses` or a `requestState` always says 0, as the
specification requires.

`cacheScope` is always `private`, also where the server said `public`: what a
caller sees depends on their route and sign-in. Labby itself does not answer
from these caches; each request still goes to the server or to Labby's catalog.

## Tool discovery

With Code Mode off, `tools/list` contacts enabled upstreams whose tools are not
known yet. On the root endpoint it waits only for upstreams that have not been
contacted before, for at most `gateway.mcp_list_warm_timeout_ms` in total;
servers that answer later are announced with `tools/list_changed` and appear in
the next listing, and a server that keeps
failing is not waited for again. A protected route waits for each of its allowed
upstreams up to that upstream's discovery limit. With Code Mode on, `tools/list`
never connects an upstream.

A bare tool name is matched against known tools; use `<server>::<tool>` to call
a tool of a server that no request has contacted yet. A name nobody offers
returns `unknown_tool`.

## Prompt discovery and required arguments

A first `prompts/list` or direct `prompts/get` discovers lazy, enabled
upstreams with `proxy_prompts = true`. It does not require a preceding
`tools/list` or `resources/list`, and a prompt-only upstream may disable
resource proxying entirely. Cold connection work obeys the route allowlist,
`gateway.mcp_list_warm_timeout_ms`, and the configured discovery concurrency.
OAuth providers remain on the caller-subject discovery path rather than being
connected through the global pool. An expired warm-up budget starts no new
connection attempts.

### Labby's own prompts

Some apps show MCP prompts as a menu that a person picks from, so Labby keeps
its own list short. It offers, in this order and only where the caller can use
them:

| Prompt | Arguments | What it asks the agent to do |
|---|---|---|
| `skill-<name>`, one per pinned skill | `task` | Follow the skill. Its `SKILL.md` is pasted in |
| `snippet-<name>`, one per pinned snippet | The snippet's own inputs | Run the snippet with those inputs |
| `use-skill` | `skill`, `task` | Follow any skill, or help choose one |
| `run-snippet` | `snippet`, `inputs` (JSON object) | Run any snippet, or help choose one |
| `use-file` | `file`, `task` | Read a Stash file, or help choose one |
| `run-action` | `service` (required), `action`, `params` (JSON object) | Run an action of Labby itself, or say what the service can do |

The admin chooses the pinned ones with
[`[gateway].prompt_menu`](../runtime/CONFIG.md#prompt-menu). Everything else is
reached through the general prompts, whose arguments have suggestions.

- **Who sees what.** Skills follow `skills/list`, snippets follow
  `snippets.list` and need the execute scope, files follow the caller's Stash,
  and actions leave out those the caller may not use. A loadout without Skills,
  the `snippets` or `stash` service, or Prompts hides the matching entries.
  Skills and files also need Resources, or Code Mode for skills. A pinned item
  that the caller cannot open is left out without a message.
- **Which tool the text names.** With Code Mode the text says to call
  `labby::<service>` inside `codemode`; where the service has its own tool, it
  names that tool. Getting a prompt runs nothing by itself.
- **Project connections** list none of these prompts, because a Project
  publishes only its own assets.
- **Linked Labbys.** A Labby that asks another for its prompts gets only those
  of connected servers, because these describe the other Labby's tools.
- **Code Mode.** `codemode.getPrompt` reaches connected servers' prompts, not
  these. A script uses the skill, snippet or file itself.

Required arguments that are missing return JSON-RPC `-32602` with
`kind = "missing_param"` and the parameter name. Blank required values and
values that do not fit return `kind = "invalid_param"`; for a name that the
caller does not have, the message names the closest ones. `prompts/list_changed`
follows a change of the pinned list, not a change inside a skills folder.

### Suggestions

`completion/complete` suggests values for these arguments:

- `use-skill` `skill`: skill names, or the `skill://` address where two skills
  share a name.
- `run-snippet` `snippet`: snippet names. `true` and `false` for a pinned
  snippet's yes-or-no input.
- `use-file` `file`: file paths such as `reports/january.pdf`, by name. Type
  `folder/` to look in one folder. A file that is shared with the caller, or
  that has the same path as another, also shows its ID.
- `run-action` `service`, and `action` for the service in `context.arguments`.
  An app that does not send the chosen service gets every action.
- The `file_id` of `stash://me/files/{file_id}`: type a file's name or the start
  of its ID to get matching IDs, among the newest 200.

Values that start with the typed text come first, then those that contain it.
Suggestions for connected servers' prompts and templates come from those
servers.

## Resource Subscriptions

Modern (2026-07-28) sessions subscribe through `subscriptions/listen`. A legacy
(`initialize`) session can only hear about changes on the session itself, so
what it is offered depends on whether its transport keeps the session open:

| Session | Transport | `listChanged` (tools, prompts, resources) | `resources.subscribe` | Mechanism |
|---|---|---|---|---|
| Modern (2026-07-28) | any | yes | yes | `subscriptions/listen` |
| Legacy | standalone stdio (`labby mcp` with no live daemon) | yes | yes | `notifications/*/list_changed` and `resources/subscribe` / `resources/unsubscribe` / `notifications/resources/updated` on the session |
| Legacy | stdio bridge (`labby mcp` with a live `labby serve` daemon) | yes, where the daemon advertises it | **no** | list changes relayed from the daemon's `subscriptions/listen` |
| Legacy | stateless HTTP, and Labby's internal in-process peers | **no** | **no** | none |

A persistent legacy session is registered for change delivery at
`notifications/initialized` and removed when its transport closes. It shares the
modern subscribers' fan-out: the same coalescing, the same per-caller tool
contract comparison (a `tools/list_changed` is sent only when the caller's
visible tool contract moved), and the same route isolation (an upstream-scoped
resource or prompt change reaches only sessions whose route offers that
upstream). `resources/subscribe` accepts only a URI an upstream subscription
covers; `notifications/resources/updated` is sent only for URIs the session
subscribed to and only while subscribed. Labby's own live documents, below, are
accepted as well.

### Labby's own resources

An app can follow four documents of Labby's, with `subscriptions/listen` or, in
a legacy session that is offered it, `resources/subscribe`:

| Address | Who may follow it |
|---|---|
| `lab://gateway/servers` | whoever may read it, for the servers that their route shows |
| `lab://gateway/status`, `lab://gateway/limits`, `lab://capabilities` | administrators, at Labby's main address |

- **How often.** Labby compares a followed document every 5 seconds with what it
  said before, and sends `notifications/resources/updated` when it says something
  else. Two changes of one document are told at least 30 seconds apart. One in
  between is told when the 30 seconds are over, also if it was undone by then.
  The `header_recovery` counters in the status, and counts that only turn from
  `known` to `stale` with time, are no reason for a notice.
- **What Labby has noticed.** A server over HTTP that goes down changes the
  documents when something next uses it, or when the gateway's own checks are on
  (`gateway.auto_reconnect`). Until then they say that it is connected.
- **At the start** each followed document is told once, because it may have
  changed between the app's last read and its subscription.
- **When access ends, the subscription does.** A document that an app may not
  read is left out of the acknowledgment. When its rights change later, the
  stream ends with a `forbidden` error that names the document. The sign-in
  behind a stream is checked every 30 seconds, and with it whether the person
  may still hold its rights, such as an administrator's. A kind of sign-in that
  cannot be checked again, such as an agent's own token, is followed for 15
  minutes; the stream then ends normally and the app opens another.
- **What cannot be followed.** The acknowledgment of `subscriptions/listen`
  leaves out every address that Labby will not tell about, as MCP asks. If
  nothing is left of a subscription, it ends with an `invalid_param` error, or
  `forbidden` where the app may not read one, that gives the reason for each
  address. `resources/subscribe` answers with that reason too. Tool schemas,
  `lab://catalog`, `lab://<service>/actions`, the contracts and the `ui://lab/`
  pages are not followed. Skills are covered by `resourcesListChanged`.
- **Through another Labby** the documents work as `lab://upstream/<name>/<address>`,
  as far as the sign-in of the link may read them.
- **Code Mode** scripts cannot follow anything, since a run ends. Its
  `codemode.listResources("labby")` gives the dates below, so that a script can
  tell whether to read again.

`resources/list` describes each of Labby's own resources, File Stash files
included, with MCP's annotations: `audience`, `priority` and `lastModified`. A
file carries the time it was last changed. For a live document it is the time at
which Labby first saw it say what it says now, by the same rule as for notices.
What is part of the program carries the time this Labby started. Skills, tool
schemas, and the catalog on a route of its own carry no date, because Labby does
not know one. In `_meta`, `ai.dinglebear.labby/subscribable` says whether this
caller can follow the resource. Resources of connected servers pass through as
they are.

Over HTTP, `subscriptions/listen` also accepts `stash://me/files/<id>` addresses
of File Stash, and with the
[filesystems extension](#filesystems-extension-experimental) on, paths and folders under
`stash://me/tree` and `stash://me/shared`. `resourcesListChanged` covers the Stash's
files. See
[Hearing about changes](../services/STASH.md#hearing-about-changes).

Hosted HTTP MCP is stateless (`NeverSessionManager`): there is no
`Mcp-Session-Id`, no standalone `GET`/SSE stream, and rmcp ignores client
notifications, so nothing can be pushed to a legacy HTTP client. Every push
capability is therefore withheld from that `initialize` response instead of
being promised. Delivering it would require serving the 2025-06-18 transport
era's session management, which is a transport decision, not a subscription
one.

The stdio bridge (`labby mcp` beside a running Labby) acknowledges a
subscription before it can ask that Labby. It leaves out what no Labby follows,
such as `lab://catalog`. What only the running Labby can turn down, such as an
address that this sign-in may not read, is acknowledged and then only logged as
a warning, unless nothing else was asked: then the reasons come back.

The stdio bridge withholds `resources.subscribe` because it has no legacy
subscribe relay, although listings there can say that a resource can be followed. Its list-change relay stops if the daemon's listen stream
ends; the session then hears nothing further until it reconnects.

## Legacy Sessions And Client Input

A legacy session does not understand an MRTR `input_required` result. When
`tools/call`, `prompts/get` or `resources/read` produces one for such a session
(from a proxied upstream, or from one of Labby's own destructive-action
confirmations), Labby plays the MRTR client role for it. Standalone stdio and
the stdio bridge both do this; the bridge does it against the daemon's
`input_required`.

1. Each `inputRequests` entry becomes the matching legacy request on the
   session: `elicitation/create`, `sampling/createMessage` or `roots/list`.
   The client's answers are collected under the keys the server issued.
2. The original request is retried with `inputResponses` and the server's
   `requestState`, unchanged, for at most 10 rounds
   (`DEFAULT_MRTR_MAX_ROUNDS`). Past that the call fails with
   `confirmation_required`.

Labby never answers any of these requests itself. The capabilities the session
declared at `initialize` (elicitation, sampling, roots) are advertised on each
of its requests as `_meta` `clientCapabilities`, so a relayed upstream and
Labby's own confirmation gate see what the client can answer.

A legacy request is sent only when the client declared the matching capability
(`elicitation.form`, `elicitation.url`, `sampling`, `sampling.tools`, `roots`).
Every request in a round is checked before any is sent, so the user never sees
a prompt for a call that cannot complete. A missing capability fails the call
with JSON-RPC `-32021` (`MissingRequiredClientCapability`), `kind =
"input_required_unsupported"` and `required_capability` naming what the client
must declare. Stateless HTTP cannot carry a server-to-client request at all,
and rmcp gives its requests no declared capabilities, so a legacy HTTP call
that needs input always takes this error path.

Each legacy request is bounded by the pool's `relay_timeout`
(`upstream_relay_timeout_ms`, default 5 minutes; the same default without a
gateway) and fails with `input_timeout` when it expires. A client cancellation
of the original call cancels the outstanding legacy request and fails the call
with `cancelled`; the original request is not retried. A client that answers
with a JSON-RPC error has that error returned unchanged.

### Modern clients that cannot answer

The same rule holds for a 2026-07-28 client, which gets `input_required`
itself. When `tools/call`, `prompts/get`, `resources/read` or `tasks/get` would
return a question of a kind that the request's `clientCapabilities` do not
list, Labby returns the `-32021` error above instead, and the question is not
shown to anyone. The error's data also has the specification's
`requiredCapabilities` object. A task status notification with such a question
is not sent.

Not covered: Code Mode's nested upstream input (`codemode` runs) still requires
a 2026-07-28 caller, and fails with `input_required_unsupported` for legacy
sessions.

### Legacy upstreams that ask the client

The other direction is a legacy (`initialize`) upstream, which asks with a
server-to-client `elicitation/create`, `sampling/createMessage` or
`roots/list` while its relayed `tools/call`, `prompts/get` or `resources/read`
is still running.

- A 2026-07-28 client gets `input_required` for its request. `inputRequests`
  hold the upstream's requests; `requestState` starts with
  `labby.relay-input.v1.` and names the upstream call Labby is holding open.
  The retry with that `requestState` and `inputResponses` answers the
  upstream; the result is the upstream's final answer or the next round's
  `input_required` (at most 10 rounds). Each `requestState` is single use and
  only valid for the same caller, upstream and target. An unknown, used or
  expired one (pending entries last `upstream_relay_timeout_ms`, default 5
  minutes) fails with `-32602` and `data.reason =
  "relay_input_state_unknown"`; `inputResponses` that do not answer every
  pending key fail with `data.reason = "relay_input_responses_invalid"` and
  leave the entry pending. Cancelling the retry cancels the upstream call.
  The retry must reach the same Labby process.
- A legacy client on a live session (standalone stdio, or the stdio bridge's
  client through the daemon) receives the same legacy request and answers it
  directly.
- The relay connection's `initialize` advertises only the input capabilities
  the session can serve: what a legacy session declared at its own
  `initialize`, or what a 2026-07-28 request declared. Anything else is
  refused with `method_not_found` (sampling with tools with `-32602`); Labby never answers `roots/list` with an
  empty list on the client's behalf. A legacy stateless HTTP session can
  serve none of them.

### Sign-in questions

A tool call to a server whose sign-in lapsed returns `input_required` with one URL
elicitation under the key `labby.signin`, if the client declared `elicitation.url`.
Its `requestState` is bound to the caller and the exact call. `accept` means that the
person agreed to open the link; the retry then waits for the sign-in itself, and may
answer with a `requestState` alone, which the client sends back without asking
anything. See [Sign-in Links](../services/UPSTREAM.md#sign-in-links).

## Optional Extensions

Extensions that Labby implements itself and that a person can turn on or off are
listed once, in `crates/labby-runtime/src/mcp_extensions.rs`. Each entry has its
setting, the commit of the specification it follows and the capability keys it
uses. `crates/labby/src/mcp/extensions.rs` announces the enabled ones and serves
their methods.

```toml
[mcp.extensions.filesystems]
enabled = true
```

| Setting | Specification | Default |
| --- | --- | --- |
| `openai` | [openai/mcp-extensions](https://github.com/openai/mcp-extensions), see [OpenAI Extensions](#openai-extensions) | on |
| `interceptors` | [experimental-ext-interceptors](https://github.com/modelcontextprotocol/experimental-ext-interceptors) | off |
| `filesystems` | [experimental-ext-filesystems](https://github.com/modelcontextprotocol/experimental-ext-filesystems) | off |
| `labels` | [experimental-ext-tool-annotations](https://github.com/modelcontextprotocol/experimental-ext-tool-annotations) | off |
| `dpop` | [ext-auth DPoP](https://github.com/modelcontextprotocol/ext-auth) | off |

`openai` is implemented: see [OpenAI Extensions](#openai-extensions).

`dpop` is implemented: it ties sign-in tokens to a key, for
[clients of Labby](../runtime/OAUTH.md#tokens-tied-to-the-client-dpop) and for
[Labby at connected servers](../services/UPSTREAM.md#tokens-tied-to-labby-dpop).
It has no capability key; it shows in the OAuth metadata.

`interceptors` is implemented: Labby calls the interceptors of connected servers
and has more settings for it, see [Interceptors](../services/INTERCEPTORS.md). It
announces nothing and adds no method.

`labels` is implemented: see
[Tool and data labels](#tool-and-data-labels-experimental).

`filesystems` is implemented: see
[Filesystems extension](#filesystems-extension-experimental).

Saving `config.toml` applies a switch without a restart. With
`LABBY_CONFIG_WATCH=0` it needs a restart, because `SIGUSR1` and
`labby gateway reload` only reload the gateway. Legacy clients read capabilities
once, at `initialize`, so they see a change after they reconnect, and a
`labby mcp` bridge keeps the switches it started with. A disabled extension
changes nothing on the wire. While one is on, its server keys belong to Labby
like those of Tasks or Skills: a connected server's declaration of them is not
passed on, and its methods are not routed there generically.

## OpenAI Extensions

Labby serves parts of [OpenAI's MCP extensions](https://github.com/openai/mcp-extensions/blob/8ffe0f651cf6118f666f6c3e76904b1d98a86ae9/docs/spec.md)
(v0.3.0) for ChatGPT. They are on by default. To turn them off:

```toml
[mcp.extensions.openai]
enabled = false
```

| Part | What Labby does |
| --- | --- |
| Sidebar and tab | `labby_home` has a `global` and a `thread` entry point. Its page lists the caller's Stash files, searches them, and shows administrators which servers are connected. `/files/<file id>` is a deep link to one file. |
| File viewer | `labby_open_file` has a `file` entry point for `.md`, `.markdown`, `.json`, `.jsonl`, `.ndjson`, `.csv`, `.tsv`, `.log`, `.toml`, `.yaml` and `.yml`. The page reads the file through ChatGPT, so its contents never reach Labby. It opens Stash files the same way, and only shows files: it does not edit them. |
| @-mentions | Labby announces `openai/mentions` with the search tool `labby_mentions`. It finds Stash files, Labby's skills, the resources Labby already knows of connected servers, and what servers with an `openai/mentions` search of their own answer within two seconds. It asks only a search tool marked read-only (`readOnlyHint`), because `labby_mentions` itself promises to change nothing. It contacts servers Labby has not reached yet, and offers only what Labby would then read. It leaves out servers the caller signs in to personally, and asks no linked Labby to search. A server that is too slow is left out for 30 seconds. |
| Richer forms | Where the client declares `openai/elicitation`, Labby's own confirmation is a button named after the action instead of a box to tick. |
| Icons | Each of Labby's tools has its own icon, in every client and whatever the setting. |

The three tools are read-only, need a read scope, and carry
`_meta.ui.visibility: ["app"]`, because a person starts them from the app and not
the model. They are served on the root route, and on protected routes that
offer Tools, Resources and the `stash` service. A Project-bound caller does not
get them.

For connected servers:

- Entry points in a tool's `_meta["openai/ui"]` pass through unchanged, also
  behind Code Mode, for servers whose [apps are trusted](#upstream-mcp-app-trust).
- Extended forms pass through in both protocol generations. Labby turns
  `openai/elicitation/create` into the 2026-07-28 form and back.
- `openai/settings` and a server's own `openai/mentions` name tools that ChatGPT
  calls directly with the person's authority. Labby announces them only for one
  server, and only when every named tool is that server's own and listed on the
  route, so not behind Code Mode. A server's mentions are announced only on a
  route without Labby's own search.

Inside Code Mode, a connected server can ask with an extended form. A sidebar
page, a file viewer and @-mentions start in the app's own interface, so a script
cannot use them.

## Upstream Extensions

Labby passes MCP extensions (SEP-2133 `capabilities.extensions`) and
`experimental` keys through to and from upstreams without code for each
extension. Labby's own extensions (Tasks, MCP Apps, Skills, Events, and every
enabled [optional extension](#optional-extensions)) are not passed through:
Labby answers them and its advertisement for them wins. Two that pass through
have rules of their own: [files](#files-extension-sep-3635) and
[A2UI](#a2ui-extension).

- **Advertisement.** `server/discover` and legacy `initialize` add the union of
  the extension and `experimental` keys declared by the connected upstreams the
  caller's route may see. A Team route never sees another route's upstream
  keys. When several upstreams declare one key, Labby keeps the settings
  entries they all agree on and drops the rest (a single declarer's settings
  pass unchanged), so the result does not depend on upstream order. An
  upstream contributes once it has been connected. One that each person signs
  in to contributes only to the person whose own connection declared the key. A discover result that includes upstream keys
  has `ttlMs: 0` and private cache scope.
- **Client capabilities.** The client's own extension and `experimental` keys
  (Labby-owned ones excepted, but label keys included) reach the upstream: per request in `_meta`
  `clientCapabilities` on 2026-07-28 upstreams, and in the relay connection's
  `initialize` for legacy upstreams. A legacy client's keys come from its
  `initialize`. At most 32 keys per map, keys up to 256 bytes and settings up
  to 4 KiB each are forwarded. The pooled path (`MCP_UPSTREAM_RELAY_MODE =
  "pooled"`) forwards only extension and `experimental` keys, never Tasks.
- **Methods.** A request whose method Labby does not own goes to the visible
  upstream that declared the owning extension. A key `vendor/name` owns the
  methods `name/...` and `vendor/name/...` (the convention Skills and Events
  follow); core MCP namespaces are never claimed. With one declarer the request
  goes there. With several, the client names one with
  `_meta["ai.dinglebear.labby/upstream"]` or a `params.uri` of the form
  `lab://upstream/{name}/{native}` (rewritten to the native URI); otherwise the
  call fails with `-32602` and `data.candidates`. A hint naming an upstream that
  does not serve the method fails the same way. A method no visible upstream
  declared stays `-32601`. The upstream's own JSON-RPC errors come back
  unchanged. The stdio bridge forwards these requests to the daemon, so it
  routes the same way.
- **Sign-in per person.** A request for an upstream with OAuth goes out on the
  connection of the caller's own sign-in (a Team route uses its Team's), never
  another person's and never the shared one. Labby learns what such an upstream
  declares when it connects it for that person. A request that names an upstream
  not connected yet, or whose method no known upstream declares, connects the
  caller's own upstreams to find out first. Labby does that only with a sign-in
  that is stored already and never opens a browser for it. It leaves an upstream
  that fails alone for 30 seconds, and longer after each further failure, up to
  10 minutes, unless a request names it. Because of this, a method that worked without a named upstream can
  start to answer "declared by several upstreams" once the caller's own upstream
  is known; naming one in `_meta` or the URI always works.
- **Code Mode.** A script calls `codemode.request(upstream, method, params)`; see
  [Code Mode](../dev/CODE_MODE.md#extension-methods). It can't receive an
  extension's notifications, because a run has nothing that listens.
- **Notifications.** An upstream notification in an extension namespace
  (`notifications/name/...` or `notifications/vendor/name/...`) reaches a client
  only if that client declared the extension, tagged with
  `_meta["ai.dinglebear.labby/upstream"]` naming the upstream. Notifications
  sent during a relayed request go to that request's client. Notifications on an
  upstream's shared `subscriptions/listen` stream, or on a legacy upstream's
  shared pooled connection, go to persistent legacy sessions whose route
  offers the upstream. A 2026-07-28 client asks for them with the extension's
  own field in its `subscriptions/listen` filter, such as `fooListChanged`:
  see [Extension fields](#extension-fields-in-subscriptionslisten). Labby answers
  for Events itself: a listener that sets SEP-3415's `eventsListChanged` hears `notifications/events/list_changed`
  when an upstream's event types change (see
  [Agent Notifications](../dev/AGENT_NOTIFICATIONS.md#list-changes)); event
  occurrences travel on `events/stream`. The stdio bridge relays these to its
  own client.

### Extension fields in `subscriptions/listen`

Labby can't know what an extension's filter field means, so it passes on up to
32 fields that it doesn't know and that are set to `true`. For as long as the
client listens, each upstream that declared an extension the client declared too
gets a `subscriptions/listen` stream of its own with those fields, and for an
upstream with OAuth that stream uses the listening person's sign-in. Each notice
in a namespace of one of the client's extensions comes back on the client's
stream, tagged with its upstream. Lost streams are opened again, and every 30
seconds Labby looks for upstreams connected or changed since. An upstream that
refuses the stream is asked again after 5 minutes. A stream ends when the person
signs out of the upstream or may no longer use it, and the client's whole
subscription ends within a minute when their own access to Labby ends. Listening
for these fields needs an execute scope, like the extension's requests.

Six limits follow:

- Labby has to confirm the filter before it knows who is asking. A confirmed
  field means that it was passed on, not that an upstream will send anything. A
  field is left out when no upstream on the route could know it; one that is not
  connected yet could.
- The stdio bridge (`labby mcp` beside a running daemon) does not relay these
  notices, so it confirms no such field.
- Notices sent while a stream is down, or before it is open, are not repeated.
- A local (stdio) upstream, and one on the pooled path, is heard on its shared
  connection, which doesn't say which extensions this client has. An upstream
  that sends notices only to clients that declared the extension stays silent
  there.
- Listening clients may hold 64 upstream connections of their own in total, and
  16 per person. Past that, a stream uses the shared connection, or the person's, with the same
  effect.
- An upstream on an older protocol version has no such stream. Its shared
  connection's notices reach a listener whose field is named after the
  notification (`fooListChanged` for `notifications/foo/list_changed`) or like
  the extension's key. For an older upstream with OAuth there is no shared
  connection, so its notices don't arrive.

## Supported Product Boundary

Finding servers, skills and plugins is the [`discover`](../services/DISCOVER.md)
tool. The MCP server does not offer ACP, Marketplace, Registry-browser, Fleet/node,
Deploy-product, or old Agent Artifact Manager tools. Historical contracts
remain only in Git history.

On Linux, File Stash uses the ordinary one-tool service shape for
bounded metadata operations and offers authorized file reads as
`stash://me/files/{opaque_file_id}` resources.
The URI is a stable object identity, not a filesystem path or filename. See
[STASH.md](../services/STASH.md) for the authorization, size, and error contract.
Unsupported platforms omit the service and its resources from MCP discovery.

A fresh Linux install without completed owner setup has an explicit
`access_setup_required` gate. Authenticated Stash listing and reading preserve
that kind, the admin-facing setup message, and the standard recovery
metadata instead of collapsing the condition to `service_unavailable` or a
permission denial. Discovery never bootstraps an owner or converts that error
into an empty successful catalog. Corrupt, insecure, locked, read-only, or
otherwise unavailable stores remain outages; denied and nonexistent resource
reads remain indistinguishable. The managed Artifact follow loop waits for
owner setup without emitting a failed-reconciliation warning every tick.

### External client regression check

With explicit executable paths, run the isolated Coco smoke matrix:

```bash
python3 scripts/ci/coco_interop_smoke.py \
  --labby-bin /absolute/path/to/labby \
  --coco-bin /absolute/path/to/coco-mcp \
  --output-dir /tmp/coco-interop-results
```

The output directory must not already exist. The runner uses disposable homes,
a prompt-only stdio fixture and a loopback HTTP listener, then stops only its
own processes. It exercises legacy, modern and automatic negotiation, cold
prompts, argument validation, Code Mode, resource reads and unauthenticated
HTTP rejection. On Linux it also requires actionable Stash setup errors from
the deliberately unprovisioned home. It does not complete owner setup, contact
production upstreams, or test browser OAuth, keyrings or desktop UI.

Coco can return exit zero for a partial snapshot. Inspect `listFailures` in
addition to the process exit code. A pre-setup Stash error must stay visible;
this is not a complete resource catalog or evidence of successful onboarding.

## Tool and data labels (experimental)

Labby implements the Tool Annotations Interest Group's
[draft](https://github.com/modelcontextprotocol/experimental-ext-tool-annotations)
at the revision pinned in `labby_runtime::mcp_extensions`. It is off by default:

```toml
[mcp.extensions.labels]
enabled = true
# Your own labels on connected servers' tools. `*` stands for anything.
irreversible = ["mail::send_*"]   # cannot be undone: Code Mode asks first
reversible = ["tracker::close"]   # can be undone, whatever its server says
sensitive = ["mail::*"]           # its answers hold sensitive data
```

A saved file applies at once. Your labels count over the server's own, and
`irreversible` wins over `reversible`. The lists also cover Labby's own services
(`labby::stash`) and Code Mode's `unraid`, `state`, `git` and `openapi`
providers (`state::writeFile`).

The lists also hold for what a script changes or asks there without a tool:
`<server>::resources/write` and `<server>::resources/delete` for the
[filesystems extension](#filesystems-extension-experimental), and
`<server>::<method>` for `codemode.request`. `mail::*` covers all of them. A
script's write to the Stash counts as `labby::stash`.

`irreversible` and `sensitive` match a tool behind a linked Labby under the name
scripts use, `<link>.<server>::<tool>`, and the name it has on the linked Labby,
however the server part is spelled. `mail::send` can therefore cover both your own
`mail` and one behind a link. `reversible` takes a question away, so it needs the
exact name scripts use, or the one with the link in it.

**A label is a claim.** Labby has not checked what a connected server says, so
every place that shows a label also shows its source: `server` (with its name),
`labby`, `settings`, or `unknown` for a `ui://` or `a2ui://` resource, whose address does not
prove which server sent it. A missing label never means safe, public or undoable.

| Where | What happens while it is on |
|---|---|
| Labby as a server | Announces `io.modelcontextprotocol/data-labels` and `io.modelcontextprotocol/primitive-annotations` with the schemes it may write. Its own tools carry `webmcp.tool-annotations.v1` (`effectHint`), set by the furthest-reaching action. Answers of `stash`, `artifacts`, `memory` and `access` are `basic.v1` `sensitive`, those of `server_logs` and `messages` also `untrusted`, and those of `discover` `untrusted` |
| Labby as a gateway | Labels of connected servers pass through unchanged, known scheme or not. A listed tool also gets `_meta["ai.dinglebear.labby/labels"]`: whether its calls can be undone and your `sensitive` label, each with its source. A server cannot write that entry on a listed tool or an answer itself; one inside a single content block is not Labby's. A linked Labby passes its entries on, and here they count as that Labby's claims. Labby asks nothing on a direct call: the app sees the labels and decides |
| Code Mode | Asks before a call marked as impossible to undo, and puts the labels of everything the run touched on the final answer, failed runs included |

**Impossible to undo.** These count: `outcome: "irreversible"` under
`io.modelcontextprotocol/action-metadata` (in the tool's `annotations`, or in its
`_meta`), `{"undo": "impossible"}` under Labby's own scheme
`ai.dinglebear.labby.undo.v1`, either of them passed on by a linked Labby, and
your `irreversible` list. The draft's
`undo-cost.v1` can only say how to undo a call, never that it cannot be undone.
`destructiveHint`, `consequential` and `requiresReview` never raise the question.

**Code on a linked Labby.** A script can also run code over there, with
`<link>::codemode`, its `snippets` service or one of its saved snippets. This Labby
does not see which tools that code calls. It asks before the whole run if a tool
behind that link is marked as impossible to undo, or if it cannot list them, and
names the tool. Tools that `expose_tools` hides here count too, since that code can
still call them, and so do this Labby's own when the other one links back to it, or is too
old to say whether it does.
Of the `snippets` service only the actions that run a snippet count. To avoid the question, call the tools by their own names, use
`codemode_read`, or list `<link>::codemode` under `reversible`. A linked Labby that
is too old to list its tools is not recognized, so nothing is asked for its code.

**The question** is a form (MCP elicitation) that shows the tool, who says it
cannot be undone, and the arguments. Values that look like secrets are hidden and
long ones shortened in the middle, each on its own, so that no argument pushes
another out; lines before the arguments name the ones concerned.
Invisible and text-reordering characters are written out. Only an accepted
form with its switch turned on sends the call. A no is `confirmation_required`.
Each call asks for itself, but a call that the person refused is not asked about
again in that run, and after three refusals no further one is: they all fail at
once. Questions already on the screen stay.

An app that cannot show the form, or closes it with `cancel`, gets
`confirmation_required` with an `approval_url`, as for
[Stash](../services/STASH.md#what-you-can-do-and-the-rules). Nothing is sent. The person
signs in there, reads the same question and answers. The run does not wait, so the
agent then makes the same call again, without the calls of the script that already
went through. A yes counts once, within 15 minutes, for the same app, caller, tool
and arguments, and is used up even if the server then cannot be reached. These
questions and those of Stash share one limit of 8 waiting per person; past it the
call fails with `rate_limited`. Without `LABBY_PUBLIC_URL`, for a caller that is no person Labby
knows (such as local stdio), for a run that came over a link (whoever signed the
link in need not be the person asking), for `labby code run` without a selected daemon, and for a snippet run through
the `snippets` service there is no address: they get `input_required_unsupported`. If a server or your settings mark the
tool as impossible to undo only after that check, the call ends with
`contract_changed`. A change on the far side of a linked Labby is seen at the next
refresh of its tools.

**The final answer's `_meta`** holds the combined labels in
`io.modelcontextprotocol/data-labels`. They only ever ask for care: `sensitive`,
`untrusted`, the data classes `confidential` and `restricted`, and for
`ifc.fides.v1` always `untrusted` with `private`, once an answer claimed either.
`data-class.v1` also collects the `regulatory` scopes and other `labels` of all
answers. A
claim that data is public, internal or trusted is never made for the whole run.
Beside it is the full list in `ai.dinglebear.labby/labels`, where such claims do
appear, each with its source:

```json
{"labels": [{"about": "tool", "on": "mail::send", "scheme": "io.modelcontextprotocol/action-metadata",
  "value": {"outcome": "irreversible"}, "source": {"from": "server", "name": "mail"}, "times": 1}]}
```

`omitted` counts labels and values left out, because the list is long, one server
sent many, or the answer is near `code_mode.max_response_bytes`. Your own labels and
those about calls that cannot be undone come first and go last. The combined
labels, a few KiB at most, always stay.
CLI and HTTP answers show the same `_meta` as a field.

The draft advises a server to send only the schemes that an app lists, and allows
others when it cannot know who reads the result later. Labby sends every label,
because a missing one could pass for harmless. The draft has no test suite that
runs against a server; `mcp/labels_spec_tests.rs` checks what Labby sends against its
schemas and examples.

Where it cannot work:

- The draft keeps labels out of text and `structuredContent`, so a person or
  model sees them only when the app shows `_meta`. Many do not yet.
- No server labels the local `state`, `git` and `openapi` providers; only
  your lists do. Data that one run saves and a later one reads has lost its labels.
- The `upstream_content` of a Code Mode trace holds a connected server's blocks as
  they came, with the labels it put on them, and no source beside them.
- A label on the definition of a resource or prompt is passed on but is not part of
  a run's list. Labels on what the resource or prompt returns are.
- Labby never marks its own tools as impossible to undo: one tool has many actions.
  Its destructive actions keep their own confirmation. Listing such a tool under
  `irreversible` asks before every action of it, so a destructive one asks twice, or more often by
  link. `writeArtifact` cannot ask, so while `labby::stash` is listed it keeps no
  copy in the Stash. A page that a hosted agent shows in its chat is still kept
  for the chat's owner.
- A failed `labby code run` reports no labels.
- The labels of a run that a restart cut off are lost. Its report is marked
  `sensitive` and `untrusted` instead.
- A direct call through a linked Labby is asked about here or not at all. Code
  that runs on a linked Labby also asks there, if that Labby has this on.

## Files extension (SEP-3635)

Labby passes the MCP files extension (`io.modelcontextprotocol/files`, the
working-group draft tracked as SEP-3635) through from upstream servers to
callers. The extension moves file bytes outside JSON-RPC: a tool that takes a
file answers its first `tools/call` with `resultType: "input_required"` and
signed upload targets in `_meta["io.modelcontextprotocol/files"].uploads`, the
client sends the bytes there, then retries with the echoed `requestState`. A
tool that returns a file lists download targets in the completed result's
`_meta`.

Labby advertises the extension per route: only when an upstream the caller's
route can see advertises it, with `upload` only when one of those upstreams
offers `upload`, and never with `maxInlineBytes` or other settings. An
upstream advertising an unknown `revision` counts as not advertising it, and
the answer is never cached across routes. Labby forwards a caller's
per-request `upload` and `download` declaration to the upstream (other
settings are dropped, and so is a declaration for an unknown `revision`), and
declares `upload` and `download` on its own `tools/list` requests so upstreams
list their file tools. Upload requests in the older shape
(`resultType: "upload_required"` with a top-level `uploads` list) are accepted
and handed to callers in the current `input_required` shape.

Labby is a gateway in the draft's terms. Targets it can pass on unchanged (a
presigned `url` target with `credentials: "omit"`) go straight to the caller.
Targets the caller cannot use (a `path` target, relative to the upstream's
address that callers never see, or an `include` target, which needs Labby's
upstream credential) are relayed: Labby replaces the target with its own at
`{route}/labby-files/<ticket>`, with `credentials: "include"`, the original
`method`, no `form`, and an `expiresAt` no later than the original's. The caller
sends the bytes there with its own Labby credential; Labby streams them to the
original target with the upstream's credential (its bearer or OAuth token and its
configured `headers`/`headers_env`, for `include` targets only), and answers `2xx` only after the
original target did. Downloads relay the same way, including `Range` requests.
Bytes are streamed, never staged on disk.

A client on stdio (Labby's own stdio server or the stdio bridge to a running
Labby) has no HTTP address to reach a relay at, so it gets only presigned `url`
targets with `credentials: "omit"`, as the draft requires of stdio servers;
anything else ends an upload with `isError: true` and leaves a download out with a
note.

| Rule | Behavior |
|------|----------|
| Relay mode | `[mcp.files] relay`: `"path_include_only"` (default) relays only targets the caller cannot use, `"all"` relays every target, `"off"` relays nothing: an upload request with a `path` or `include` target ends the call with `isError: true`, and a returned file with such a target is left out of the result with a note |
| Tickets | A relay ticket is encrypted (XChaCha20-Poly1305) with the installation key, bound to the verified caller, and expires after two hours or at the target's own `expiresAt`. Another caller's ticket, an expired one or a tampered one gets `404`. So does a ticket used on another route, or after the route stopped offering the upstream or its tools, or after the caller lost project access or the Team credential changed. Ticket values are replaced with `<ticket>` in logs and traces |
| Size limits | `max_file_bytes` (default 256 MiB) per file and `max_call_bytes` (default 1 GiB) per call. A relayed upload needs `Content-Length`, which may not exceed the file's declared `size` or the limit (`411`/`413`). Downloads are checked against their declared `size` and `digest` |
| Time limits | A relayed upload may take 30 minutes in total. A download fails when no bytes arrive for 120 seconds |
| Upstream credential | An `include` transfer is refused when the upstream has a credential configured that Labby cannot obtain. It goes out without one only when none is configured |
| Target shape | Targets must follow the draft: exactly one of `url` and `path`, absolute `https` URLs without user info, no `Authorization`, `Cookie`, `User-Agent` or Fetch-forbidden headers, form uploads over `POST` only, unique `fileId` values. Relayed `url` targets must use `https` and must not resolve to private addresses; `allow_private_url_targets` lifts both rules. A `path` target of an upstream whose MCP address is `http` works only when that address is on loopback; otherwise the transfer gets `502`, whatever `allow_private_url_targets` says |
| Caller binding | Labby seals the upstream's `requestState` with the verified caller, the tool name and a digest of the arguments. A retry whose state was sealed for another caller, tool or argument set, or has expired (two hours), fails with `-32602` and never reaches the upstream |
| One upload request | A retry that comes back with a second upload request ends with `isError: true` |
| Unknown outcomes | When the retry that answers an upload request gets no usable answer (timeout, lost transport, cancellation), Labby returns `isError: true` saying the outcome is unknown and does not resend it. A `-32602` from the upstream (a consumed or rejected `requestState`) passes through to the caller as the upstream sent it |
| Declared directions | An upload request to a caller that did not declare `upload` ends with `isError: true`. Download targets are removed, with a text note, for a caller that did not declare `download` |

The sealing and ticket key is kept in `files-state.key` (32 random bytes,
mode `0600`) in the installation root (`LABBY_HOME`, by default `~/.labby`), so pending uploads and relay tickets
survive a restart. A replica that shares the state directory shares the key.
If the file exists but cannot be read, or cannot be created, Labby logs the
path and the error and refuses file uploads and relays, rather than fall back to
a key that would not survive a restart. It tries again on the next call, so no
restart is needed after the file is repaired.

```toml
[mcp.files]
# relay = "path_include_only"        # off | path_include_only | all
# max_file_bytes = 268435456         # 256 MiB
# max_call_bytes = 1073741824        # 1 GiB
# allow_private_url_targets = false  # let relayed url targets reach private addresses and use http
```

An upstream's ordinary multi-round `requestState` that never touches the
extension still passes through verbatim. Target URLs, headers and states are
never logged.

### Files in Code Mode

Code Mode is a client of the extension itself. Where a tool's input schema marks
a parameter with `x-mcp-file`, its TypeScript signature shows
`{ artifact: string } | { stash: string } | string`: a script passes the id of an
artifact it owns (`{ artifact: id }` or the bare id) or of a File Stash file it
may read (`{ stash: id }`), and the host checks the file against the parameter's
`accept` and `maxSize`, sends a `FileInput` in its place, and uploads the bytes
itself when the upstream asks. A file a tool returns is fetched, checked against its `size` and `digest`,
and saved as a new artifact; the call's value is then
`{ result, files: [{ artifactId, name, mimeType, size, sha256, stash }] }`, where `stash`
is its copy in the caller's [File Stash](../services/STASH.md#the-agents-space), so one call's
output can be the next call's input; files that could not be saved are listed in
`failedFiles` with a reason. Binary artifacts can be written with
`writeArtifact(path, base64, { encoding: "base64" })` and read back with
`codemode.readArtifact(id, { encoding: "base64" })`. The run never sees targets,
credentials or the upstream's files `_meta`. If sending a file fails, the tool did
not run. A `failedFiles` entry means the tool did run and only saving its file
failed: do not call it again just for that. If the call says the outcome is
unknown, check before calling again.

`[mcp.files]` does not apply here: private and `http` `url` targets are always
refused. A saved file may be as large as an artifact (8 MiB by default,
`LABBY_CODE_MODE_ARTIFACT_MAX_MIB`), and one result saves at most 16 files, all
within `upstream_request_timeout_ms`; the rest are listed in `failedFiles`.

#### Stash files as tool arguments

`{ stash: id }` hands a File Stash file to a tool without the script loading it.
Labby opens the file as the caller, with the checks of a
`stash://me/files/<id>` resource read: the caller owns it or it is shared with
them, and the run could call `labby::stash` (not a read-only run, and not one
narrowed away from it; those get `forbidden`). The tool is told the file's
display name and content type. The file may be as large as the Stash's MCP read
limit (10 MiB by default), the same limit as reading it into the run, because
it is the same read. Labby copies it to a private temporary file for the call
and removes the copy when the call ends; nothing is added to the run's
artifacts. A file that cannot be opened (unknown, not shared, no longer shared,
expired) gets one `invalid_param` answer, whichever it was. Labby's own
`labby::*` tools take a Stash file by their own parameters instead.

#### Files as strings

Many tools take a file's contents as a plain string instead: a mail tool's
base64 `attachments[].content`, an issue tracker's `contentBase64`, a text body.
There a script adds `as` to the handle, for either source:

```js
await codemode.gmail.create_draft({
  to: ["sam@example.com"], subject: "Report", body: "Attached.",
  attachments: [{ filename: meta.display_name, mimeType: meta.content_type,
                  content: { stash: fileId, as: "base64" } }],
});
```

- `{ stash: id, as: "base64" | "text" }` and `{ artifact: id, as: "base64" | "text" }`
  are replaced by the file's contents as a string before the arguments are
  checked against the tool's schema. Only an object with exactly these two keys
  counts; any other object passes as it is.
- It works wherever the schema admits a string, at any depth (16 levels), and on
  tools without a schema. On an `x-mcp-file` parameter `as` is an error: pass the
  handle alone.
- `base64` is the standard alphabet with padding. A tool that wants URL-safe
  base64 has to be fed another way, since the script never holds the string to
  convert it. `text` requires valid UTF-8.
- Where the schema itself says the string is base64 (`contentEncoding: "base64"`
  or `format: "byte"`), a bare `{ stash: id }` or `{ artifact: id }` is converted
  as base64. On any other string parameter a bare handle is an `invalid_param`
  that says to add `as`.
- The file name and content type are not filled in: such tools take them in
  sibling fields, so the script passes them (from `stash.metadata` or the
  artifact receipt).
- The contents travel inside the arguments, so one call may carry 8 MiB of
  them, counted after encoding (about 6 MiB of files as base64), in at most 64
  handles. They are not uploaded and not saved, and the run's trace records the
  handle the script wrote, never the contents.

Current limits:

- Claude only performs file transfers for connectors it trusts for them (for
  example managed MCP servers in Claude Desktop with uploads and downloads
  enabled), so a Labby URL added as a custom connector may see no transfers.

## Filesystems extension (experimental)

Labby implements the
[resource operations draft](https://github.com/modelcontextprotocol/experimental-ext-filesystems/blob/386ba00c1dc25e6f94753a237e430b16381ac086/docs/proposals/resource-operations.md)
of the Filesystems Working Group at commit `386ba00`. The draft is not accepted and
may change without notice, so it is off until `config.toml` turns it on. Saving the
file is enough; there is no restart.

```toml
[mcp.extensions.filesystems]
enabled = true
```

While it is off, nothing of it is announced or answered.

| Method | What it does |
| --- | --- |
| `resources/stat` | One file or folder and its revision, without the content. |
| `resources/directory/read` | The direct children of a folder. Skills share this method; `skill://` addresses still go to them. |
| `resources/write` | Create (`ifNoneMatch: "*"`) or replace (`ifMatch`) a file. Needs `lab` or `lab:admin`. |
| `resources/delete` | Delete a file that is still at `ifMatch`. Needs `lab` or `lab:admin`. A Stash file goes only once the person agrees, see below. |
| `ai.dinglebear.labby/resources/search` | Labby's own, since the draft leaves search out. Takes `uri` and a `glob`, a `query` for words in the text, or both, and `cursor`. |

Labby announces `io.modelcontextprotocol/resource-operations` with
`directoryRead: true`, and `ai.dinglebear.labby/resource-search` for its search.
`resources/read` adds the revision to
`contents[]._meta["io.modelcontextprotocol/resource-revision"]`. Errors are the
draft's: `-32602` with `notFound` or `invalidUri`, `-32010` with `revisionMismatch` or
`alreadyExists` and `currentRevision`, and `-32011` with `notSupported`.

A listing or search continues while it returns `nextCursor`. One search request looks at
up to 2,000 files, so a page can be empty and still not be the last.

**The Stash.** Addresses, access and limits are in
[Files and folders as MCP resources](../services/STASH.md#files-and-folders-as-mcp-resources).

**Deleting a Stash file** asks the person, as `stash.delete` does. The protocol lets a
server ask through the client only during a few methods, and this is not one of
them, so `resources/delete` first fails with `data.kind: "confirmation_required"` and an
`approval_url`. The person signs in there and answers, and the same request then works
once. The yes is for that revision: if the file changes meanwhile, nothing is deleted
and the answer is `revisionMismatch`. This needs `LABBY_PUBLIC_URL`; without it the
answer is `notSupported` and names `stash.delete`. In Code Mode
`codemode.deleteResource` asks in the app itself where the app can show the question.

**Request size.** Labby's MCP endpoints take requests of up to 16 MiB, which fits the
Stash's largest single write, 8 MiB, in base64.

**Connected servers.** The same methods work on `lab://upstream/<name>/<uri>` when that
server declares the extension itself. Labby checks the route, `proxy_resources`,
`expose_resources` and the caller's scope, leaves children it does not offer out of
listings, puts its own addresses in the answer and removes `ai.dinglebear.labby/` keys
that the server set. A server each person signs in to with OAuth is asked under the
caller's own sign-in. A Team route uses its Team's, and administrators and local use
share Labby's own, as everywhere else. Someone who has not signed in is refused with
`oauth_needs_reauth`. These things do not work there:

- Writes and deletes when `expose_tools` limits the server to some tools. Changing its
  resources would get around that limit, so the answer is `notSupported`.
- A plain `resources/stat` with the server's native URI and a routing hint. Use the
  `lab://upstream/` address.

**Following changes.** A connected server's file can be listened to as
`lab://upstream/<name>/<uri>` where the server lists it in `resources/list` and delivers
updates; a file it only shows in a directory cannot. For the Stash see
[Hearing about changes](../services/STASH.md#hearing-about-changes).

**Searching a connected server.** The draft has no search, so Labby walks the server's
directories and, for a `query`, reads its text files. It needs the server to declare
`directoryRead`. The `glob` is matched against the address below the directory that was
named, or the file's name where the server's addresses do not nest. A file matches a
`query` when it has every word, in any case, in its first content of up to 1 MiB. One
request makes at most 48 requests to the server, in about 20 seconds, and returns at
most 50 files; `nextCursor` goes on from there. The walk goes 32 folders deep. What the
server would not show is counted in `_meta["ai.dinglebear.labby/unreadable"]`. Name the
deepest directory you can: a `query` over many files is slow.

**Code Mode.** See [helpers](../dev/CODE_MODE.md). They need the run to reach Labby's own
services, so they do not work on a route with an upstream allowlist. `labby code run`
has them when it uses a running Labby, as the person it is signed in as. Without one it
runs on its own, where nobody is signed in, and they answer `not_found`.

## A2UI extension

Labby supports version 1.0 of the
[A2UI extension for MCP](https://github.com/a2ui-project/a2ui/blob/main/specification/v1_0/extensions/mcp/docs/a2ui_extension_specification.md)
(`org.a2ui/ui`), in which a tool result carries an interface that the client draws
itself.

**What Labby advertises.** `server/discover` and `initialize` list in
`agentCapabilities["1.0"].supportedCatalogIds` the catalogs of the
[`a2ui` service](../services/A2UI.md), where the caller can reach it, and those of every
upstream the caller sees and the admin trusts. `acceptsInlineCatalogs` is true only if
Labby's own service is not on the route and every one of these upstreams says so.

**What a client declares.** Labby looks for `rendererCapabilities` in the places and the
order of the extension: the request's `clientCapabilities`, its `_meta.a2ui`, and the
capabilities of an older session. Labby's own surfaces go only to a client that names every
catalog they use. Other clients get the text.

**Upstreams.** A2UI passes through under the same trust as an MCP App: `proxy_apps` and
`proxy_resources`.

- `a2ui://` layouts are listed under their own URI and read from the one upstream whose
  tool names them. `a2ui://lab` and `a2ui://labby` are reserved.
- The client's declaration goes on to the upstream, also for a call that a Code Mode run
  makes. If it is too large, its inline catalogs
  are left out, and the ids stay.
- Without that trust, a result's A2UI arrives as plain JSON, without the metadata and the
  media type that make a client draw it. The same goes for the result of a task. The
  upstream's tools are listed without the layout or surface they name, so their results
  cannot fill another server's surface.

**Tools for surfaces.** `a2ui_action`, `a2ui_error`, `a2ui_call_function`,
`a2ui_function_response`, and any tool with `visibility: ["app"]`, are never in the Code Mode
catalog, and Code Mode cannot call the first four. Only a client that draws surfaces sees
them in `tools/list`.

**Events.** All of Labby is one server to the client, which sends each event without saying
whose surface it was. It can also send what a person entered on its surfaces
(`org.a2ui/rendererDataModel`) along with every call. So Labby passes both on only where
the caller's route has exactly one upstream with `proxy_apps` and `proxy_resources` on, and
only to that one. An upstream counts even if it never mentions A2UI, because its results
can still draw. A [protected route](../services/GATEWAY.md) with that one server is a way to
have events beside other trusted servers. Otherwise the first four tools are not listed, a call to one is `forbidden`, and
the entered data is taken out of a call before it leaves.

**Code Mode.** A run's result carries the surface of its last call that drew one. Labby
reads the layout itself and sends it along as messages. A client that does not draw the
surface's catalog gets the call's MCP App widget instead, when there is one. If the client read the layout, it
would fill it with the run's own structured result. A run's trace says how many messages a
call had, not what they were.

## Server Cards (SEP-2127)

Labby publishes [MCP Server Cards](https://modelcontextprotocol.io/seps/2127-mcp-server-cards)
so clients can discover a server's identity and connection details before
connecting. Every card endpoint is public, read-only, and served with
`Content-Type: application/mcp-server-card+json`, `Access-Control-Allow-Origin: *`,
an `ETag` that honours `If-None-Match`, and `Cache-Control: public`.

| Endpoint | What it serves |
| --- | --- |
| `GET /mcp/server-card` | Labby's own card. Mounted only when the HTTP MCP transport is. |
| `GET /.well-known/ai-catalog.json` | AI Catalog for the requesting host: Labby's card on its public host, plus the card of each enabled protected route on that host. |
| `GET {public_path}/server-card` on a protected route's host | The route's card, served before route authentication. |

Labby's card lists a `streamable-http` remote only when a public URL is
configured, and that URL is the canonical MCP resource (`public_url` plus
`resource_path`), never a value taken from `Host` or `X-Forwarded-Host`.
Without a public URL the card has no remote and the catalog inlines it. With
static bearer auth and no OAuth, the remote declares a secret `Authorization`
header input; the token itself never appears.

Protected routes follow their target:

- `gateway_subset` routes serve Labby's identity with the route's public
  resource as the remote.
- `upstream` and `backend_url` routes proxy the backend's own card from
  `<backend MCP URL>/server-card`. Labby keeps the validated identity fields
  (`name`, `version`, `description`, `title`, HTTPS `websiteUrl` and
  `repository`, HTTPS or `data:image/` icons) and the backend's protocol
  versions, and replaces `remotes` with the route's public resource. Backend
  URLs, headers, variables, `extensionsInfo`, and `_meta` are dropped, and the
  upstream credential is not sent. Fetches do not follow redirects (a
  redirect counts as no card), time out after 5 seconds, are capped at 64 KiB,
  and are cached for 5 minutes, including misses; requests that arrive
  together share one fetch. A backend
  without a valid card gives the route a 404 and keeps it out of the catalog.

Behind a reverse proxy, forward `/.well-known/ai-catalog.json`,
`/mcp/server-card`, and each route's `{public_path}/server-card` to Labby
without authentication.

## Agent Skills (SEP-2640)

Labby implements the accepted MCP Skills extension behind the `skills` cargo
feature. The pinned revision, URI grammar, and verification requirements
live in [`docs/contracts/skills-extension.md`](../contracts/skills-extension.md),
which is also published in-band as the `lab://contracts/skills-extension`
resource so a client that does not speak the extension can still discover it.

Labby declares `io.modelcontextprotocol/skills` in the peer's extension
capabilities. The `directoryRead` setting is true on routes that offer Skills
and Resources, also when Skills of connected servers are passed on. Check
the connected peer's advertised setting before calling
`resources/directory/read`. The server rechecks route policy on every call.

### Methods

| Method | Behavior |
|--------|----------|
| `skills/list` | First-party skills plus every enabled, skills-proxying upstream the caller's route can reach |
| `skills/get` | One entry by URI. `-32602` means the URI is not a skill this server serves |
| `resources/read` | Serves `skill://` files. Resource listing shows visible Skill manifests. Use each manifest to discover its supporting files |

### Product surfaces

Labby does not register a duplicate `skills` action tool. Agents use the native
`skills/list`, `skills/get`, and `resources/read` protocol methods. The local
CLI offers `labby skill list|search|get|read` for admin inspection. Managed
Artifact lifecycle operations are separate and are offered through the
authenticated `artifacts` tool and `POST /v1/artifacts`.

### Authorization

`skills/list`, `skills/get`, and `skill://` reads require the same scope as
listing resources or prompts (`lab:read` and up), **not** admin. Agents are the
intended consumers. The admin-facing `gateway.skills.list` action is separate
and does require admin, because it reports configuration state (which upstreams
opted in, what was excluded and why) rather than skill content.

Skills methods inherit the same per-client throttling posture as every other MCP
method. Labby has no generic MCP rate limiter, so they are not specially
protected, nor specially shown.

### Operator-provided skills

Drop a skill directory into `$LABBY_HOME/skills/<name>/` and it is served under
the same reserved `labby` origin as the bundled ones: one first-party namespace
from a client's point of view. A bundled skill wins a name collision, so a
dropped-in directory cannot redefine what an existing `skill://labby/…` URI
means.

The tree is read **once at startup**, and each file's digest is computed from
the bytes read in that same pass. Adding or editing a skill therefore needs a
restart. That is deliberate: re-reading per request would let a file change
between publishing a digest and serving the file it describes, which is exactly
the mismatch a conforming client must refuse.

A skill is skipped, with a logged reason, when it contains a symlink at any
depth (the target could sit outside the root and would be served as first-party
content), has no `SKILL.md`, has a directory name disagreeing with its
frontmatter `name`, holds a file over 16 MiB, or holds more files than the
per-skill manifest cap. One bad directory never costs an admin their other
skills.

### Origin namespacing

Proxied skills are relabelled as `skill://<upstream-name>/…`. The label is
host-assigned, which is what the threat model requires: a skill from one origin
must never shadow a same-named skill from another. Nothing is deduplicated by
name: names are labels, not identifiers, and one server may legitimately serve
two skills sharing a final segment. `labby` is reserved for first-party skills
and an upstream with `proxy_skills` enabled may not claim it.

### Exposure and the manifest-bound read gate

A proxied skill is visible when the upstream sets `proxy_skills` (opt-in,
unlike `proxy_resources`/`proxy_prompts`), the skill passes `expose_skills`, and
the caller's route may reach that upstream.

Skill-file reads are **manifest-bound**: a read is granted because the URI
appears in a verified skill manifest, not because `expose_resources` allows it.
The two gates are independent: `expose_resources` neither grants nor blocks a
skill-file read, and a skill manifest cannot make an ordinary upstream resource
readable.

### What digest verification does not prove

The SEP is explicit that digests are unsigned, come from the same server as the
content, and that *"[a]ny intermediary on the path, such as a gateway, can
rewrite both the listing and the content together. Hosts MUST NOT treat a digest
match as a security boundary."*

Labby is exactly that intermediary. Verification here is a **consistency check**:
it catches corruption, truncation, and staleness after a skill is updated. It
is not tamper detection. A digest match proves the bytes are the ones the entry
described; it proves nothing about whether those bytes are safe.

### `allowed-tools` through a gateway

A skill's `allowed-tools` frontmatter names tools in its *origin's* namespace.
Downstream of Labby the catalog is aggregated, so those names could otherwise
resolve against a different server's tools, or against Labby's own privileged
ones.

Every aggregated entry therefore carries an `_meta` block under
`ai.dinglebear.labby/skillOrigin` describing what the origin actually accounts
for downstream:

| Field | Meaning |
|-------|---------|
| `label` | The host-assigned origin label, also the first URI segment |
| `toolAccess` | `direct` or `code_mode_only` |
| `reachableTools` | Direct-mode `skills/get` includes this origin’s downstream tool names |
| `note` | Present only when `code_mode_only`: why there is nothing to scope against |

Native `skills/list` pages report direct-mode tool names once per origin in
`_meta["ai.dinglebear.labby/skillOrigins"][label]`. Use the entry’s
`skillOrigin.label` to find its names. The compatibility `skills.list` and
`skills.search` actions offer this same label-to-names mapping as `origins`.

Under Code Mode, raw upstream tools are hidden from `tools/list`, so
`reachableTools` is deliberately **omitted** rather than emitted empty:
publishing downstream names that do not exist would be a worse answer than
saying so plainly.

This lives in `_meta`, never in `frontmatter`. The SEP requires frontmatter to
be the author's YAML verbatim and requires a host to refuse the skill on any
field-by-field discrepancy against the fetched `SKILL.md`, so anything Labby
adds has to sit outside it.

Every value here is a fact about Labby's own catalog, never an interpretation of
skill content: the skill remains data, not directives.

### Enabling skills proxying is a trust decision

`proxy_skills` is flipped through `gateway.update`, which is `destructive: false`
and therefore not elicitation-gated the way `gateway.remove` is. Config mutation
is reversible and backup-first, so that classification stands, but enabling
skills aggregation means an upstream's instructions reach agents through Labby.
`gateway.skills.list` shows which upstreams have it on, along with each
catalog's cache age and what was excluded or truncated.
