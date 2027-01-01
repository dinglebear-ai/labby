---
title: "Observability"
created: "2026-07-30"
updated: "2026-12-25"
---

# Observability

This document is the canonical observability contract for `lab`.

It defines:

- where instrumentation is mandatory
- which structured fields are required
- how caller context flows across boundaries
- what must never be logged
- what must be verified before a service is considered online

This is not optional guidance. Service integrations and shared infrastructure must conform to it.

## Goal

Every user-visible service action must be traceable end to end across:

- CLI dispatch
- MCP dispatch
- API dispatch
- shared SDK transport
- service health probes

When a request fails, operators must be able to answer:

- which surface invoked it
- which service and action ran
- which instance was targeted
- which outbound request was attempted
- whether the failure happened in validation, auth, transport, or server response handling

## Ownership

Observability follows the owning execution boundary:

- `labby` owns caller context and surface dispatch logging
- `labby-apis::core::HttpClient` owns shared SDK HTTP request logs
- `labby-gateway` owns upstream MCP request, catalog, and usage telemetry
- `labby-codemode` owns runner/broker diagnostics; `labby-openapi` owns its
  hardened outbound execution events

That means:

- CLI, MCP, and API must log the user-visible action boundary
- `HttpClient` must log every outbound request
- service modules must not invent custom logging formats

## Mandatory Instrumentation Points

The following boundaries must emit structured logs.

### CLI Dispatch

Every CLI service action must emit one dispatch event.

Required fields:

- `surface = "cli"`
- `service`
- `action`
- `elapsed_ms`

Optional when applicable:

- `instance`
- `operation = "health"`
- `kind` on failure

### MCP Dispatch

Every MCP tool action must emit one dispatch event.

Use local structured tracing. The current MCP surface does not advertise the
removed legacy logging capability or deliver dispatch logs through
`logging/setLevel` / `notifications/message`.

Required fields:

- `surface = "mcp"`
- `service`
- `action`
- `elapsed_ms`

Optional when applicable:

- `instance`
- `operation = "health"`
- `kind` on failure
- `input_tokens` / `output_tokens` — estimated request/response token counts
  (≈compact UTF-8 bytes/4 heuristic; `output_tokens = 0` on failure) on the dispatch finish event

### API Dispatch

Every product API service action must emit one dispatch event.

Required fields:

- `surface = "api"`
- `service`
- `action`
- `elapsed_ms`
- `request_id`

Optional when applicable:

- `instance`
- `operation = "health"`
- `kind` on failure
- `input_tokens` / `output_tokens` — estimated request/response token counts
  (≈compact UTF-8 bytes/4 heuristic; `output_tokens = 0` on failure) on the dispatch finish event

This same contract applies to auth-adjacent HTTP handlers that are part of the
product surface, including:

- `/auth/session`
- `/auth/logout`
- OAuth authorize/callback/token handlers where `lab` itself is the actor

Those routes must not silently bypass the normal dispatch schema just because
they are not mounted under `/v1/{service}`.

### Actor Correlation

Operator-facing events that have an authenticated subject must use `actor_key`
for activity scoping instead of persisting or exposing the raw subject. The
actor key is:

- `HMAC-SHA256(subject, LABBY_ACTOR_KEY_SECRET)`
- hex encoded as 64 lowercase characters
- stable for one installation as long as `LABBY_ACTOR_KEY_SECRET` is preserved
- intentionally not portable across installations with different secrets

`LABBY_ACTOR_KEY_SECRET` is a secret value stored in `~/.labby/.env`. If absent,
`lab` generates it on first use. Empty or anonymous subjects have no
`actor_key`; `mine_only` style activity queries must exclude those rows rather
than inventing a sentinel actor.

Compute `actor_key` once when binding an authenticated session, then clone that
bound value into later events. Do not derive it inside tracing subscriber
callbacks or per-log-event hot paths.

The raw subject remains a credential-adjacent identifier and must not be stored
in persisted log fields or returned to the Activity UI. A short redacted display
tag is allowed only for human diagnostics and must not be used for
authorization or filtering.

### Shared Outbound Requests

`labby-apis::core::HttpClient` must emit:

- one `request.start` event before every outbound call
- one `request.finish` event on success
- one `request.error` event on failure

This applies to all shared request helpers, including:

- `get_json`
- `get_json_query`
- `get_void`
- `post_json`
- `post_void`
- `put_json`
- `patch_json`
- `delete`
- `delete_query`

The upstream OAuth HTTP client follows the same request event contract for
discovery, registration, token exchange, and refresh requests.

`HttpClient` logs must inherit the caller span from CLI, MCP, or HTTP dispatch.

### Outbound RMCP Client Requests

Outbound RMCP client operations are part of the same observability contract as
shared HTTP requests.

Every proxied upstream RMCP operation must emit:

- one start event before the outbound RPC, at `DEBUG`
- one finish event on success, at `INFO` for item operations (`tool.call`,
  `resource.read`, `prompt.get`, ...) and at `DEBUG` for catalog sweeps
  (`tools.list`, `resources.list`, `prompts.list`, `skills.list`)
- one error event on failure or timeout, at `WARN`

Inbound dispatch follows the same rule: MCP, API and Code Mode `dispatch start`,
`dispatch route selected` and `gateway codemode start` are `DEBUG`, and the
`dispatch ok` / `gateway codemode ok` finish (or the warning on failure) carries
the timing and outcome at `INFO`.

The usage store, not the file log, is the durable per-call record, so routine
start lines and sweep finishes stay out of the default `labby=info` file log.
A healthy heartbeat (`upstream reprobe succeeded` with `attempt = 0`) and the
per-session `server.info` capability advertisement are `DEBUG` for the same
reason; a reprobe that succeeds after failures also logs one `INFO`
`upstream reprobe recovered` line.

Required fields:

- `upstream`
- `capability`
- `operation`
- `elapsed_ms` on finish/error

When the call originates from API or HTTP MCP, the RMCP events must inherit the
surrounding caller context, including `request_id` when present. Timeouts must
be logged as explicit failures rather than disappearing into generic disconnect
noise.

SEP-2243 tool-header recovery has its own structured sub-events. A typed rmcp
`HEADER_MISMATCH` emits `action = "tool.header_mismatch"`, `event = "detected"`,
`upstream`, and `mismatch_count`. The same-peer `tools/list` refresh emits
`action = "tool.header_cache.refresh"` with `event = "start|finish|error"` and
`schema_refresh_count`; a replay emits `action = "tool.header_cache.retry"` with
`event = "finish|error"` and the corresponding retry counter. Gateway runtime
status exposes these cumulative per-upstream values as `header_recovery`, omitted
while all counts are zero. Never emit tool arguments or synthesized
`Mcp-Param-*` values in these events.

Resource catalog fan-out uses `operation = "resources.list"`. It runs on
connect, reconnect, gateway reload, an upstream `resources/list_changed`, and
the discovery warm-up of cold snapshots, not on every downstream
`resources/list`, which is served from the cached snapshot. Each upstream
emits a DEBUG `upstream.request.start` followed by a DEBUG
`upstream.request.finish` or a WARN `upstream.request.error`, including `subject_scoped = true` for OAuth resource
passes. When proxy policy permits an optional capability that the upstream did
not advertise during initialize, the gateway does not probe the missing method;
it emits a DEBUG upstream.request.skipped event with
kind = capability_not_advertised instead. Prompt discovery follows the same
negotiated-capability rule. This makes a slow catalog refresh attributable to
the exact upstream while keeping unsupported optional capabilities out of
upstream error-rate signals.
Each shared or subject-scoped fan-out phase has a 10-second ceiling (or the
smaller configured upstream request timeout), and preserves partial results.
The combined MCP `prompts/list` path is stricter: raw and subject-scoped OAuth
passes share one absolute upstream request deadline, including cold connection
acquisition, concurrency-gate wait, and cursor pagination. Deadline warnings
use `kind = "timeout"`, identify the phase, and set `partial_result = true`;
the request returns all prompts completed before the deadline.

Cold subject-scoped tool, prompt, and resource discovery shares the configured
fleet-wide discovery concurrency gate. Resource aggregation additionally emits
a warning when its global item or serialized-byte cap truncates the partial
catalog; the event includes `limit` and the accepted item or byte count. These
events must not include the OAuth subject.

Resource subscription reconciliation is not part of the caller's
`resources/list` latency budget. It runs as a coalesced background batch with:

- `action = "subscription.refresh.schedule"`, `phase = "scheduled|coalesced"`
- `action = "subscription.refresh.batch"`, `phase = "start|finish|cancelled"`
- `upstream_count` on every event and `elapsed_ms` on batch completion

Pool drain cancels pending reconciliation so an obsolete pool cannot recreate
subscriptions after replacement.

The 2026-07-28 MCP surface does not advertise the removed legacy logging
capability. Required observability is emitted through local structured tracing,
not `logging/setLevel` or `notifications/message`.

### Gateway usage telemetry (`UsageStore`)

Upstream tool/resource/prompt call outcomes schedule best-effort writes to
`$LABBY_HOME/usage.db` (default `~/.labby/usage.db`) through the shared
`pool/usage_record.rs` helper, including pooled and relayed paths. Writes are
detached with `tokio::spawn`; they are not awaited by the observed call. Disabled
capture, saturation, write failure, or process exit can leave missing rows. A
write failure is logged (`usage store record_call failed`) and dropped rather
than surfaced to the caller. A tool result with `isError` is recorded as
`tool_error`, not `ok`. Exact aggregates describe retained rows, not a
guaranteed lossless audit of every request.

Labby also records the skills and snippets it serves itself, through
`GatewayManager::record_capability_use`, in the same table:

| `capability` | `operation` | `upstream_name` / `tool_name` | When |
|--------------|-------------|-------------------------------|------|
| `skills` | `skill.get` | skill origin / skill path | MCP `skills/get`, CLI `skills get`, Code Mode `getSkill` |
| `skills` | `skill.read` | skill origin / skill path | a read of the skill's `SKILL.md` |
| `skills` | `skill.file.read` | skill origin / skill path | a read of one of its supporting files |
| `snippets` | `snippet.run` | `labby` / snippet name | a `snippets.exec` or live `snippets.test` run, with its receipt timing |
| `snippets` | `snippet.call` | `labby` / snippet name | `codemode.run(name)` in a script, after the runner's budget check, timed for the resolve only |

The skill path is the URI path without the origin and `/SKILL.md`, so two
skills that share a folder name stay apart. A lookup that resolves nothing
is stored as `(unresolved)` rather than the requested name, and a skill miss
is recorded only for `labby` or a configured upstream origin: the requested
name is caller input, and storing it would let any reader mint unbounded
distinct rows. A `snippet.run` row is written with the run receipt, so a
request refused before a run starts (unknown snippet, invalid input) is not
counted as a run.

MCP, CLI and Code Mode skill reads all reach the skill facade
(`resolve_visible_skill`, `get_visible_skill`, `read_visible_skill_file`), so
each get or read is counted once there, attributed to the inbound caller. The
upstream pool does not write rows for its own skills RPCs (catalog sweeps,
`skills/get`, file reads): those are transport for the facade's use and
appear only in the request log. A one-shot CLI command waits up to two
seconds at exit for queued rows to land. A `gateway.usage.metrics` call with
`capability = "skills"` or `"snippets"` returns per-name totals, failures and
hourly activity. Skill rows for the first-party `labby` origin are visible
only to unscoped callers.

Query it via `gateway.usage.metrics` and `gateway.usage.calls` — both admin-gated, same as `gateway.enrich.*`. `gateway.usage.metrics` computes complete-window totals, failures, latency percentiles, top/least/slow targets, actors, upstream distribution (calls, failures, mean and nearest-rank median latency per upstream), throughput, hourly activity, time buckets, and optional stable filter facets from the durable store. Exact aggregation is limited to 1,000,000 matching rows; broader queries return `invalid_param` and must be narrowed. Optional facets also return `invalid_param` when any facet exceeds 1,000 distinct values rather than silently returning an incomplete inventory. Hourly activity accepts an IANA timezone for DST-correct local-hour buckets, with `timezone_offset_minutes` retained as a fixed-offset compatibility fallback in the inclusive range -1440 to 1440. `gateway.usage.calls` is the bounded keyset-paginated event explorer and supports the same upstream/target/capability/operation/subject-scope/actor/outcome/search filters. Metrics facets enumerate capability, operation, and shared-versus-subject scope alongside targets, actors, upstreams, and outcomes; slowest-target rows preserve that complete dimensional identity. CLI: `labby gateway usage metrics` / `labby gateway usage calls`; the CLI exposes the same filters and aggregate bucket/facet options as the shared action contract. Both actions enforce the same route-scope restriction as `gateway.enrich.*` — a route-scoped caller only sees usage data for the upstreams visible on their route.

Set `LABBY_GATEWAY_USAGE_DISABLED=1` to disable capture entirely (no store is opened at startup). Retained rows are pruned on a 6-hour cycle to a 30-day retention window; `labby serve` starts the loop but the batched deletion logic (`UsageStore::spawn_prune_loop`/`prune_older_than`, deleting up to 5,000 rows per statement so a large backlog never holds SQLite's writer lock for long) lives entirely in `UsageStore`.

In-flight fire-and-forget writes are capped by a semaphore (`WRITE_SEMAPHORE_PERMITS`, 64 permits) — a saturated burst drops the write and logs a warning rather than queuing unboundedly or spawning an unbounded number of tasks. `~/.labby/usage.db` is created with owner-only (`0600`) permissions since `actor` is a stable per-user identifier, even though nothing in the store is a credential.

This store captures upstream calls, not dispatch-level events for gateway
management actions such as `gateway.add`. Schema version 3 retains the v2
timestamp, target, capability, operation, subject-scope, actor, outcome, latency,
and nullable response-byte columns, and adds nullable attribution fields:
inbound actor, actor kind, surface, client name/version, Agent, Task, and harness
IDs, plus the upstream-subject-tag storage field. Older databases migrate in
place; legacy rows can lack attribution. The current writer deliberately leaves
`upstream_subject_tag` null: OAuth credential subject is not inbound actor
identity. Client labels are bounded self-reported MCP metadata, not authenticated
identity. Metrics and call queries also support client-name/version and Agent
filters. Schema version 4 adds nullable `network_origin` (client IP as text,
or `local`; at most 64 bytes) and `authorized_client_id` (the verified OAuth
`azp`). A binary built before version 4 refuses a version 4 database, so back
up `usage.db` before upgrading if a rollback is possible. See `usage/store.rs`, `usage/query.rs`, and
`labby-runtime/src/usage_actor.rs`. `response_bytes` is present for complete
responses and remains null for outcomes without one.

The operator UI deliberately separates these two retention shapes:

- **Usage** reads the 30-day SQLite store for durable upstream volume, latency, outcome, actor, capability, operation, OAuth-scope, and response-size analysis.
- **Traces** reads a bounded admin-only `server_logs.query` window with `correlated_only` and `stop_after_limit` enabled, then groups emitted `trace_id`, `request_id`, or `execution_id` fields into request timelines. The log normalizer promotes those correlation identifiers plus `span_id` and numeric `call_ordinal` from tracing span context into the normalized event fields, so nested upstream events inherit the outer request identity without flattening arbitrary span metadata. Root request terminal events determine success/failure; child upstream finishes or warnings cannot complete or fail the parent request. When the retained query is truncated, the oldest correlation group is discarded because it may have been cut at the sample boundary.
- **Overview** combines the durable Usage totals with a bounded retained-log sample for dispatch-by-surface, estimated tokens-by-tool, and Code Mode fan-out. Its log query stops after the retained-entry limit and uses a small scan budget; the dashboard refreshes on a slower cadence than the live trace view so observability does not become a sustained log-scanning workload. Those panels must be labeled as retained samples; token values are the `compact UTF-8 bytes / 4` estimates emitted at dispatch boundaries, not provider billing totals. A successful empty log query is a collected zero, while an unavailable log query leaves only those three dimensions uncollected.

Raw source IP is not a Usage or Traces metric. Do not add it merely to populate an operator card; retain the privacy-safe `actor_key` contract above unless a separately reviewed security requirement calls for network-source retention.

### Log Files

Every process writes JSON log lines to `lab.YYYY-MM-DD.log` in its log
directory: `LABBY_LOG_DIR` (from the environment or the installation's `.env`),
then `[log].dir`, then `$LABBY_HOME/logs` when `LABBY_HOME` names an existing
installation, else `~/.local/share/labby/logs`. The packaged Linux service uses `$LABBY_HOME/logs`,
and `labby logs` and doctor read logs found there before the default directory.

A file that reaches 64 MiB is continued in `lab.YYYY-MM-DD.N.log`. The seven
newest days are kept, and at most 512 MiB in total; the oldest files are deleted
first. While lines cannot be written, `/ready` reports `log_file_unavailable`.

Requests are logged before authentication, so what a client sends is bounded: a
path, host or method is cut to 512 bytes, and an `x-request-id` is kept only when
it is one token of at most 128 letters, digits or `-_.:/+=@#`. Any other id is
replaced by a generated one, which the response returns.

### Health Probes

Successful `/health` and `/ready` requests are recorded at DEBUG, because
supervisors poll them; failed ones stay at INFO like other routes.

Health probes are not normal business actions and must be distinguishable in logs.

When a health check runs, logs must include:

- `operation = "health"`

Health probes must also preserve the normal dispatch and request fields for their surface.

### Destructive Actions

Destructive actions must log:

- intent before execution
- outcome after execution

Intent logs must make it clear which action is about to mutate state. Outcome logs must indicate success or failure.

Gateway reconcile actions must log their mutation intent and outcome:

- `gateway.add`
- `gateway.update`
- `gateway.remove`
- `gateway.reload`

Those actions must also log reconcile phase transitions and outcome details
without exposing credential-bearing URLs, commands, tokens, or secret env
values.

### Catalog Change Notifications

`notifications/tools/list_changed` is a client-visible side effect, not an
internal event: clients discard and rebuild their connector namespace when they
receive one. A burst of them invalidates tool bindings mid-turn, so calls fail
*before* reaching Labby and carry no dispatch trace of their own. That makes the
notification path the only place the failure is observable, and it is therefore
instrumented as a first-class boundary.

**One choke point.** Every emitter funnels through
`mcp/catalog_notifications.rs::notify_catalog_peers`. Churn accounting happens
there and nowhere else — recording at the individual emitters would count one
diff once per connected peer. New emitters must route through it rather than
calling `peer.notify_*_list_changed()` directly.

The sole exception is subscription catch-up, which also lives in
`mcp/catalog_notifications.rs`. A catalog change can finish before a session
registers its notification sink. Immediately after registration, Labby compares
the current visible tool contract with the last **complete** `tools/list`
contract that session received. A mismatch emits one
`action = "catalog.notify.catchup"` event and one `tools/list_changed` signal.
It may race with normal fanout and produce a harmless duplicate; losing the only
signal is forbidden. A failed or timed-out catch-up send emits
`action = "peer.disconnect"`, `phase = "tools.catchup"`, and prunes the sink.

Only the final page of a revision-bound `tools/list` publishes that session's
baseline. An interrupted or partial pagination sequence remains unpublished,
so subscribing afterward receives the conservative catch-up signal. Continuation
cursors are bound to the descriptor-set revision; stale or unversioned tool-list
cursors fail instead of silently joining pages from different contracts.

**Every emission must be attributed.** `notify_catalog_peers` takes a `source`
label from `labby_runtime::catalog_notify`, which is the single vocabulary
shared by the gateway and MCP crates:

| `source` | Emitted by |
|---|---|
| `gateway.reload.selective` | reconcile that kept the live pool and selectively reconciled added upstreams |
| `gateway.reload.full` | reconcile that rebuilt the upstream pool |
| `gateway.code_mode.set` | Code Mode contract update that did not rebuild the upstream pool, including the legacy Code Mode inspector switch |
| `gateway.mcp_apps.set` | Labby-owned MCP App visibility update that did not rebuild the upstream pool |
| `mcp.extensions.set` | A saved `[mcp.extensions]` switch changed which tools and resources Labby serves |
| `gateway.enrich.hint_apply` | `gateway.enrich.hint.apply` writing a `code_mode_hint` |
| `gateway.tool_discovery` | upstream that answered its first contact after the raw `tools/list` that made it had returned |
| `mcp.call.codemode` | post-run catalog delta observed by a `codemode` call |
| `mcp.call.mcp_app` | Labby-owned MCP App visibility change made through the always-available `mcp_app` control tool |
| `mcp.call.upstream` | post-call catalog delta observed by a raw upstream proxy call |
| `upstream.subscription` | scoped list-change signal from one live upstream subscription |
| `upstream.notification_lag` | bounded authoritative catalog reconciliation after the subscription receiver skipped events |
| `skills.directory` | rescan of `$LABBY_HOME/skills` that published a changed skill set (`resources/list_changed`) |
| `coalesced` | several emitters converged on one net change; see the `catalog.notify.flush` event for the contributors |
| `unknown` | unattributed — means a new emitter shipped without a label |

Adding or renaming a label is a change to this table in the same commit.

**The fanout is per peer, not a broadcast.** `tools/list_changed` is a claim
about one session's tool list, and two sessions can hold different contracts
over the same gateway state — `McpRouteScope` restricts which upstreams and
services a route exposes, and a protected route may set
`expose_code_mode = false`, which shows that session raw upstream tools while
everyone else sees the constant `codemode` tool. So `tools_changed` reaching
`notify_catalog_peers` is a **hint** ("something happened that could move a tool
list"), and the verdict is computed per peer by re-deriving that peer's
`PeerContract` and comparing it to the contract the peer was last told about.
Resource and prompt signals from a named upstream are filtered by each peer's
route scope. A protected route never receives list-change timing from an
upstream it cannot list or call. Global reconcile signals remain conservative
and reach every accepting peer because the skipped upstream identity is unknown.

When the upstream broadcast receiver reports lag, Labby emits
`action = "catalog.reconcile.start"`, refreshes tools, resources, and prompts
from authoritative upstream state under a 30-second bound, then emits
`action = "catalog.reconcile.finish"` with `outcome`, `skipped`, `elapsed_ms`,
and either `refreshed_tools`, `resource_count`, and `prompt_count`, or
`timeout_ms`. Both success and timeout schedule one coalesced global signal with
`source = "upstream.notification_lag"`: refresh futures may have mutated only
part of the caches before the outer deadline. Timeout uses
`outcome = "timeout_partial_unknown"` and `convergence_scheduled = true` so an
operator can distinguish bounded partial recovery from a clean refresh.

A trigger that moves nobody's contract emits `action = "catalog.notify.skipped"`
at `DEBUG` and is **not** counted as a notification — the healthy outcome for
raw upstream churn under Code Mode.

**Required fields on `action = "catalog.notify"`** (`surface = "mcp"`,
`service = "peers"`):

| Field | Meaning |
|---|---|
| `source` | emitting site, from the table above |
| `peer_count` | connected peers considered |
| `peers_notified` | peers whose contract actually moved |
| `peers_skipped` | peers left alone because their contract was unchanged |
| `notify_total` | notifications since process start |
| `since_last_ms` | gap since the previous notification; absent for the first |
| `window_count` / `window_secs` | notifications within the recent window |
| `in_flight_tool_calls` | tool calls open at emission time |
| `during_tool_call` | `in_flight_tool_calls > 0` |

`during_tool_call = true` is the field that matters: the notification landed
while a caller's turn was open, so it can invalidate a binding that caller is
using. It is the difference between catalog movement and the flapping clients
actually feel.

**Notifications are coalesced and deferred while calls are open.** Emitters call
`catalog_coalesce::schedule_catalog_notification` rather than the fanout
directly. A trigger starts a settle window (restarted by each new trigger), so
a burst — a reload plus its follow-on enrichment and per-call triggers — is
delivered as one notification instead of one per trigger. The flush then waits
for in-flight tool calls to drain, because a notification delivered while a
call is open invalidates the binding that call is using; that is the failure
clients report, and it leaves no trace on the dispatch path because the call
dies before reaching Labby. Deferral is bounded by `max_hold` — a late
notification is a nuisance, a lost one is a bug — and a flush forced by that
bound logs a non-zero `in_flight_tool_calls`.

The batch is logged at `DEBUG` as `action = "catalog.notify.flush"` with
`sources` (every contributing emitter, not just the last), `source_count`, and
`deferred_for_calls_ms`. When more than one emitter contributed, the fanout's
`source` field becomes `coalesced` and the flush event is where the real
attribution lives. What is finally sent is recomputed per peer at flush time,
so the delivered notification reflects settled state, never a stale
intermediate.

Code Mode's synthetic descriptors include enabled, route-scoped upstream names
and normalized operator hints from gateway configuration. A name, hint, enabled
state, or route-scope change is a real descriptor change and must produce a
`tools/list_changed` notification. Runtime health and discovered-tool churn do
not change the host-cached `codemode`, `codemode_read`, or `codemode_ui`
descriptors by themselves. Reconcile logs therefore separate namespace
determinants from suppressed raw-tool churn. Final Code Mode responses are also
shaped against the configured budget after trace composition. Truncation is
visible, but retained call metadata can still exceed that best-effort envelope
budget; see [Code Mode](CODE_MODE.md#final-result-shaping).
Code Mode result-ack reserve activation logs once per execution at DEBUG as
`action = "codemode.result_ack.reserve"`, `event = "armed"`, with `reserve_ms`
and monotonic `result_ack_reserve_use_count`. Only a genuine full settlement
grace expiry logs at WARN as `action = "codemode.settlement"`,
`event = "watchdog_expired"`, with `settlement_watchdog_expiry_count`; an outer
execution timeout must not increment or masquerade as that watchdog signal.

- `LABBY_MCP_CATALOG_COALESCE_MS` — settle window (default `250`, clamped 1–10000)
- `LABBY_MCP_CATALOG_MAX_HOLD_MS` — total deferral bound (default `5000`, clamped 100–120000)

**Churn is a `WARN`, not an inference.** When the window count reaches the
threshold, the fanout also emits `action = "catalog.notify.churn"` at `WARN`
with the same fields plus `threshold`. Operators should not have to count
`INFO` lines to notice a burst. Both knobs are env-tunable, read once per
process:

- `LABBY_MCP_CATALOG_CHURN_WINDOW_SECS` — window length (default `60`, clamped to 5–3600)
- `LABBY_MCP_CATALOG_CHURN_THRESHOLD` — notifications per window that count as churn (default `4`, minimum 2)

**Gateway reconcile must report what moved and what it withheld.** The
`event = "catalog.refresh.finish"` log on both reconcile paths carries, beyond
the existing counts:

| Field | Meaning |
|---|---|
| `projection` | `code_mode_visible` or `raw` — which contract the diff measured |
| `tools_added` / `tools_removed` | changed tool names, capped at 20 per list |
| `delta_truncated_count` | names dropped by the cap |
| `raw_tools_changed` | whether the raw upstream tool set moved |
| `suppressed_raw_churn` | raw set moved but the visible contract did not — a notification correctly withheld |
| `suppressed_raw_churn_total` | process-lifetime count of the above |

`suppressed_raw_churn` exists because a working filter is otherwise invisible: a
quiet log looks identical whether nothing happened or everything was correctly
filtered. A climbing `suppressed_raw_churn_total` is the healthy signal that raw
upstreams are flapping and clients are being shielded from it.

**Diagnosing reported flapping:**

1. Filter for `action = "catalog.notify"` and group by `source` — that names the
   emitting site. `peers_notified` vs `peers_skipped` shows how many connected
   MCP peers actually received the notification.
2. Check `during_tool_call` on those events. `true` means bindings were
   invalidated mid-turn, which is the reported symptom rather than a correlate.
3. Check `suppressed_raw_churn_total` on the reconcile logs. Climbing means raw
   upstream churn is being filtered correctly; flat while notifications continue
   means the churn is a genuine visible-contract change.
4. `since_last_ms` and `window_count` bound how fast it is happening.

Notification field values include upstream-controlled tool names, so they are
subject to the sanitization rule in **Redaction Rules** below. Code Mode
namespace names and normalized hints are part of the host-facing synthetic
descriptor. Their changes can invalidate the contract even though individual
upstream tool churn is suppressed.

### MCP App visibility and runtime diagnostics

MCP App failures cross three boundaries that must remain distinguishable:
catalog advertisement, resource loading, and iframe runtime execution. Treating
all three as a generic resource error makes stale host caches indistinguishable
from a Labby visibility leak.

- Every successful tools/list logs owned_app_binding_count and
  owned_app_bindings, the exact Labby-owned tool=ui://... bindings in the
  descriptor set returned to that caller.
- Every successful resources/list, including revision-bound continuation
  pages, logs owned_app_resource_count and owned_app_resource_uris.
- A read of a disabled Labby-owned UI resource logs kind=app_disabled, app,
  and resource_uri, then returns an agent-error envelope with
  recovery.action=rediscover and same_arguments=never. The caller must discard
  the stale binding and refresh tools/list plus resources/list; a sessionless
  client should reconnect or reinitialize discovery before retrying.
- The shared Labby app host reports runtime.ready, uncaught runtime.error,
  runtime.unhandled_rejection, and action.error events through the bounded
  mcp_app event action. MCP-native hosts also receive notifications/message.
- Runtime-event logs carry openai_session_key and widget_session_key
  fingerprints when those host identifiers are available. Raw OpenAI/widget
  session identifiers are never logged.

Catalog fanout emits catalog.notify.peer_capabilities for each registered peer,
recording whether that peer accepts tools/resources/prompts list-changed
notifications. A successful send emits catalog.notify.peer with the stable
registration_id and exact change families delivered. Failure/timeout logs use
the same registration_id before pruning the peer.

HTTP ingress logs record mcp_session_present plus a fingerprinted mcp_session_key,
MCP protocol version, safe request/trace correlation headers, content/accept
shape, and bounded header names. Authorization remains presence-only; bearer
tokens, cookies, API-key values, query values, and raw session identifiers are
never emitted.

A client that makes only sessionless HTTP requests has no registered peer for
server-initiated tools/list_changed or resources/list_changed delivery. In that
case app_disabled responses and fresh list evidence are the authoritative
signals for diagnosing a host that retained old widget metadata.

## Operator notifications

`crates/labby/src/notifications.rs` serves the read-only operator inbox.
`GET /v1/notifications` returns `{ "notifications": [...] }` and requires
`lab:admin`. Records come from `notifications.json` under the selected
installation root; nothing writes to it. Failure to read it logs a warning, and
the route then answers `503 service_unavailable` instead of an empty list. This feed is separate from MCP catalog notifications, the
[agent inbox](AGENT_NOTIFICATIONS.md), and the server-log stream.

## Required Fields

### Dispatch Events

All dispatch events must include:

- `surface`
- `service`
- `action`
- `elapsed_ms`

Failure events must also include:

- `kind`

Additional fields when applicable:

- `instance`
- `request_id`
- `operation`
- `upstream`
- `capability`

### Request Events

All `HttpClient` request events must include:

- `method`
- `path`
- `host`

`request.finish` must also include:

- `status`
- `elapsed_ms`

`request.error` must also include:

- `elapsed_ms`
- `kind`
- `message`

If the implementation logs a URL, it must be redacted and must not contain secrets or embedded credentials.

## Correlation Rules

Caller context must flow downward.

Rules:

- CLI spans must wrap SDK calls
- MCP spans must wrap SDK calls
- HTTP spans must wrap SDK calls
- `HttpClient` request events must inherit those spans rather than creating detached logs

The practical result must be:

- outbound request logs can be tied back to the invoking surface
- HTTP-originated requests can be tied back to a `request_id`
- multi-instance requests can be tied back to an `instance`
- outbound RMCP proxy activity can be tied back to the invoking surface and
  request when one exists

## Error Classification

The public error taxonomy remains the stable contract.

Relevant kinds include:

- `auth_failed`
- `not_found`
- `rate_limited`
- `validation_failed`
- `network_error`
- `server_error`
- `decode_error`
- `internal_error`

Dispatch layers may also emit:

- `unknown_action`
- `unknown_subaction`
- `missing_param`
- `invalid_param`
- `unknown_instance`

Transport failures must preserve enough message detail to distinguish likely classes such as:

- DNS resolution failure
- TCP connection failure
- TLS certificate validation failure
- timeout

Those details may live in the error message while still mapping to the stable `network_error` kind.

## Redaction Rules

The following data must never be logged:

- API keys
- bearer tokens
- passwords
- cookies
- authorization headers
- secret env values

Additional rules:

- do not log full request headers unless explicitly sanitized
- do not log request bodies by default
- do not log query parameters when they contain secrets
- do not echo secrets in doctor output, prompts, logs, generated docs, or UI flows
- do not log raw discovered MCP config file contents; only metadata such as path, source, and hash are acceptable
- do not persist bearer tokens, cookies, authorization headers, or raw secret material in the local log store
- do not fan out unredacted structured fields to live SSE subscribers
- upstream-controlled field values (tool names, prompt names, resource URIs from external MCP servers)
  must be sanitized before rendering in human log output — strip Unicode control characters except
  tab and newline to prevent ANSI escape injection. `sanitize_field_value()` in
  `log_fmt/formatter.rs` is the canonical implementation; apply it before any terminal styling.
- `resource_uri` field values must have query strings and fragments stripped before logging
  (`redact_resource_uri_for_logging()` in `crates/labby-gateway/src/upstream/pool/helpers.rs`). Pre-signed S3 tokens,
  OAuth params, and similar credential-bearing query parameters must not appear in log output.
- a stdio upstream's stderr is redacted line by line before it is logged or kept
  as a diagnostic tail (`redact_log_line()` in
  `crates/labby-runtime/src/redact.rs`). Pattern redaction is best effort: an
  upstream must still not print its credentials.
- daily log files are created owner-only (`0600`). An existing file keeps the
  mode its operator gave it.
- upstream URL values must have userinfo (username:password) stripped before logging
  (`upstream_target_redacted()` in the same gateway helper module).

External shell wrappers run before Rust tracing initialization. Any such wrapper
must redact its own stderr; Labby's tracing subscriber cannot sanitize output
emitted before the binary starts.

### Upstream OAuth Redaction

The outbound upstream OAuth flow (see [UPSTREAM.md](../services/UPSTREAM.md)) adds the following fields to the never-log list. They must not appear at any level, in dispatch events, request logs, tracing spans, error messages, or MCP notifications:

- OAuth `code` (authorization code from the callback)
- OAuth `state` (CSRF token)
- PKCE `code_verifier`
- `access_token`, `refresh_token`, and `id_token` from any token response
- the raw `token_response_json` payload
- `token_blob` ciphertext and `token_blob_nonce`
- `client_secret` (from the `*_CLIENT_SECRET` env var named by `client_secret_env`)
- `Authorization` headers constructed from upstream OAuth tokens
- `LABBY_OAUTH_ENCRYPTION_KEY`

Credential and state row types implement `Debug` manually to enforce this; never `#[derive(Debug)]` on them.

### Central Google Credential Broker

Shared Google credential lifecycle events should include `upstream`,
`credential_source`, `provider_generation`, fingerprinted `subject_id`, scope
counts, stable `kind`, invalidation counts, and `elapsed_ms` when applicable.

They must never include the raw Google `sub`, verified email, configured account
selector, access token, refresh token, ID token, authorization URL, OAuth code,
PKCE verifier, or client secret. Scope names are configuration metadata and may
be emitted for a targeted diagnostic event, but routine events should prefer
`required_scope_count`, `granted_scope_count`, and `missing_scope_count`.

A terminal refresh failure must log whether compare-and-delete invalidation
succeeded and the counts of dependent Labby refresh tokens and authorization
codes revoked. It must not log the deleted row. Explicit shared revocation must
log the same count-only audit shape.

Credential replacement, proactive refresh, clear, and shared-provider
revocation must also emit `action = "session.invalidate"` after the live
gateway runtime has been invalidated. Required fields are `upstream`, a bounded
non-secret `reason`, `subject_connections`, `relay_connections`, `task_routes`,
`generic_connections`, and `invalidated_total`. This event must never contain the raw OAuth subject;
when caller correlation is available at the surface, use only its bound
`actor_key`. A successful credential mutation is not complete until every
matching initialized MCP peer and task-retained peer has been closed.

## Level Rules

Human console output for one-shot CLI commands shows warnings and errors by
default. Use `-v` for routine diagnostic events or `-vv` for trace detail.
Configured log filters still govern file logging; they do not enable routine
human console events without the verbose flag. Long-running `serve` and `mcp`
commands and explicitly selected structured JSON log streams retain their
configured console filtering. `--quiet` suppresses console logs, while command
errors remain visible.

Use these level conventions consistently:

- `INFO` for successful dispatch and successful request completion
- `WARN` for expected caller or service failures such as validation, auth, or not found
- `ERROR` for unhandled or internal failures

Do not use ad hoc `println!` debugging in place of structured logs.

## Verification Requirements

A service is not considered online until observability is verified.

Minimum verification:

1. one successful action shows a dispatch event and downstream request events
2. one failing action shows a dispatch failure with a stable `kind`
3. the failing path preserves enough transport or response detail to diagnose the class of failure
4. logs do not expose secrets

Verification may use:

- unit tests for shared helpers
- mock-server tests for request behavior
- live read-only smoke tests against a real service when available

Destructive actions do not need live verification by default, but their intent and outcome logging must follow the same contract.

## Onboarding Gate

When bringing a new service online, observability is required before the service is complete.

That means the service must have:

- dispatch logging at every public surface it exposes
- shared `HttpClient` request logging for its outbound calls
- correct error kind mapping
- redaction compliance
- verification evidence that the request path is traceable end to end

If those conditions are missing, the service is not fully online even if the CLI, MCP, or HTTP action itself works.

## Example Shapes

Illustrative success fields:

```json
{
  "surface": "api",
  "service": "gateway",
  "action": "gateway.list",
  "request_id": "req-123",
  "method": "GET",
  "path": "/v1/gateway/upstreams",
  "host": "lab.example.com",
  "status": 200,
  "elapsed_ms": 42
}
```

Illustrative failure fields:

```json
{
  "surface": "cli",
  "service": "gateway",
  "action": "gateway.list",
  "method": "GET",
  "path": "/v1/gateway/upstreams",
  "host": "lab.example.com",
  "kind": "network_error",
  "message": "gateway request failed",
  "elapsed_ms": 311
}
```

## Skills (SEP-2640)

Skills events follow the standard dispatch field set. Two rules are specific to
this surface:

- **URIs are redacted before they reach a log line.** A skill URI is
  path-shaped, exactly like a resource URI, and goes through
  `redact_resource_uri_for_logging` at every site. Skill *content* is never
  logged at any level — only bounded identifiers (URI, name, digest, counts).
- **Ingest exclusions are `WARN` with a stable reason code**
  (`invalid_frontmatter`, `manifest_uri_out_of_namespace`, `missing_manifest`,
  …) plus the upstream and the redacted skill URI. One malformed skill never
  fails an upstream, so the log line is the only place the *cause* is visible;
  the count reaches operators through `gateway.skills.list` and agents through
  the listing's `_meta.excludedSkills`.

| Event | Level | Notes |
|-------|-------|-------|
| upstream skills discovery start/finish | `INFO` | per upstream, with count and `elapsed_ms` |
| skill excluded at ingest | `WARN` | reason code + redacted URI |
| snapshot truncated by a budget | `WARN` | which cap engaged |
| `skills/list`, `skills/get`, skill `resources/read` | `INFO` | one dispatch event each |

### MCP request trace propagation

With the gateway feature enabled, MCP tool calls continue valid version-00
`_meta.traceparent` values or mint a fresh unsampled trace when the parent is
missing, invalid, or unsupported. Invalid optional `tracestate` and `baggage`
values are dropped independently; neither affects authorization. Optional fields
without a valid parent are discarded. Tracestate is bounded to 512 bytes and
32 members; baggage to 8192 bytes, 64 members, and 4096 bytes per member.

Direct upstream calls and MCP Code Mode calls carry a fresh child span in
SEP-414 metadata. Code Mode additionally sends host-owned
`ai.dinglebear.labby/trace` execution IDs and zero-based call ordinals. Request
metadata unrelated to tracing is preserved. Retries of an already-prepared
upstream operation reuse its child context. CLI and HTTP Code Mode entrypoints
do not currently establish this MCP trace context.

Structured logs inherit the active trace and child span. Server-log normalization
prefers the nearest host span over event fields and omits event baggage. Baggage
is opaque propagation data and must never be logged or used as identity,
authorization, routing, or tenant context. This supplies correlation metadata;
it does not configure an OpenTelemetry exporter.

## Overview freshness and client observations

The Overview defaults to a one-hour activity window. While visible and online,
its cheap change detector queries `gateway.usage.calls` with `limit: 1` and
`include_total: false`. The additive `latest_ingested_call_id` watermark distinguishes insertions
even when timestamps are equal or writes arrive out of timestamp order. The detector does not dispatch upstream tools or record itself
as upstream usage. An older gateway without row IDs uses the slower fallback.

Activity changes are coalesced: complete-window aggregates refresh no more often
than every 10 seconds for 1h, 30 seconds for 24h, and 60 seconds for 7d/30d. A
minute refresh also ages idle windows. These are scheduling targets, not a
latency guarantee: network, database, and tab suspension can delay publication.
Hidden/offline views pause automatic work and catch up when active again.
The page reports freshness and errors rather than claiming a continuously live
stream. Requests and caches are scoped to the browser authority and API target.

The default volume chart reuses the aggregate. The optional per-server breakdown
is fetched only when selected and carries its own sample timestamp. A single
`gateway.usage.metrics` request with `include_upstream_timeseries: true` returns
at most four server series and the total series from the same SQLite read
transaction. The flag defaults to false so ordinary aggregates do not pay for
that grouping. `include_client_edges: true` likewise adds `client_edges`: calls,
failures and mean latency grouped by redacted inbound actor, client
name/version, OAuth client, network origin, Agent and upstream, busiest first
and capped at 500 rows (`client_edges_truncated` reports the cut). The web
console's fleet map joins these rows to `gateway.clients.list` by the same
redacted actor tag. The chart uses those transactional totals, never an older main
counter sample, and reports unsupported older gateways rather than combining
inconsistent snapshots. Its authority-scoped sampler coalesces in-flight work
and applies a one-minute settled-sample cooldown across timers, view toggles,
focus, and reconnect triggers.

Host resources and retained-log enrichment also use slower sampling. Log
observations start alongside, rather than before, the core aggregate. A per-hook
log sample or failed attempt is reused for up to one minute and bounded to
500 rows / 2 MiB. Aborted or stale-authority attempts cannot populate the cache,
and authentication or authorization failures remain typed errors. Token, surface,
and Code Mode values derived from logs are sampled observations, not
complete-window totals. Successful sampling provenance is informational, not a
degradation warning. Unavailable token telemetry displays an unavailable value,
not a fabricated zero.

`gateway.clients.list` is a bounded recent-observation registry, not a count of
active sessions. Legacy initialization and subsequent MCP requests refresh
observations; `last_seen_at` and `observation_count` are additive fields.
Repeated observations use private actor/connection identity for deduplication,
never a short redacted display tag. At most 500 entries are retained. The UI
shows the most recently observed entries first in a bounded, scrollable panel.

Client name/version are self-reported metadata. Bridge forwarding preserves
legacy and request-scoped client information, and Labby's own bridges identify
as `labby-bridge` rather than a generic SDK. A verified OAuth client ID is shown
separately. SDK-only metadata such as `rmcp` cannot establish the originating
application or agent; historical rows cannot be retroactively attributed without
additional trustworthy evidence. None of these descriptive fields grants
permissions or changes authenticated caller scope.

Network origin (the client IP, or `local` for stdio, in-process, Unix-socket
and loopback peers) is recorded on client observations and on each usage row,
together with the verified OAuth client ID. It is admin-only data: the client
registry is in memory, and `usage.db` (mode 0600) keeps it for the usage
retention window. A trusted `X-Forwarded-For` hop is client-supplied, so the
origin is a display label for grouping clients by machine, never authority.
