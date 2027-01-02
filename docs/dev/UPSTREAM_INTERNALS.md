---
title: "Upstream Runtime Maintenance Notes"
created: "2026-09-28"
updated: "2027-01-02"
---

# Upstream runtime maintenance notes

An upstream is an MCP server that Labby connects to. This page explains how the code for those connections works and why, for when you change it.

Detailed rationale and source map for `crates/labby-gateway/src/upstream/`. Read only the relevant section while changing that subsystem. This reference is not an automatic instruction import; the concise [upstream guide](../../crates/labby-gateway/src/upstream/AGENTS.md) carries the mandatory rules. Paths such as `pool/` below are relative to that source directory. Source files own current symbols and numerical limits; recheck them rather than treating this map as a generated inventory.

This is the surface-neutral upstream runtime in `labby-gateway`. It manages HTTP, Unix-socket, and stdio MCP connections, bounded discovery, and routed tool/resource/prompt requests.

## Why an extracted runtime, not a product surface

CLI, MCP, and HTTP adapters consume this runtime through shared product dispatch and gateway composition. The compatibility module at `crates/labby/src/dispatch/upstream.rs` re-exports the extracted runtime; it is not the implementation owner. Do not recreate the old product-local `dispatch/upstream/` tree or make one surface depend on another.

Dependency direction is `product adapters -> shared dispatch/gateway composition -> labby-gateway::upstream`. This crate must not depend back on product MCP, API, CLI, or UI handlers.

## Files

| File | Purpose |
|------|---------|
| `upstream.rs` | Module entrypoint. |
| `pool.rs` | Pool state, connection wrappers, `InProcessConnector`/`InProcessRegistration` types, builders, module declarations, and re-exports. Also owns shared admission permits, OAuth publication guards, recovery counters, and connection-generation helpers; capability-specific operations live in `pool/` child modules as additional `impl UpstreamPool` blocks. |
| `types.rs` | `UpstreamEntry`, `UpstreamTool`, `UpstreamHealth` types and the `CIRCUIT_BREAKER_THRESHOLD` / `REPROBE_INTERVAL` constants. |
| `auth.rs`, `http_client.rs`, `process_guard.rs`, `transport.rs` | Bearer/websocket auth, body-capped HTTP client, process-group guard, and transport modules. `transport/websocket.rs` owns WebSocket I/O; `transport/unix_socket.rs` builds the reqwest client that connects to a Unix socket. |
| `http_client/response_budget.rs` | Memory admission for HTTP response bodies and SSE streams: the call and connection-upkeep totals, the per-upstream shares, and the headroom that lets one response at a time finish when the rest is taken. Limits are in [Response Size Cap](../services/UPSTREAM.md#response-size-cap). |

### `pool/` child modules

`pool.rs` keeps the struct definitions; each child module carries method bodies (private fields are visible to descendant modules, so no `pub(super)` is needed for fields, only for cross-module-called private inherent methods).

| Module | Purpose |
|--------|---------|
| `pool/helpers.rs` | Leaf knobs + constants (`DISCOVERY_TIMEOUT`, `DEFAULT_MAX_RESPONSE_BYTES`, …), error classification, naming, redaction, `UpstreamCachedSummary`, prompt/resource merge/rewrite/`cached_upstream_tool`, `max_response_bytes()`, `estimate_response_size`. |
| `pool/logging.rs` | `UpstreamRequestLog` + `log_upstream_request_{start,finish,error}`, `capability_name`, `is_capability_unsupported`. |
| `pool/entries.rs` | `UpstreamEntry` constructors, `health_str`, and the **single** fail-closed exposure-policy compiler (`resolve_named_exposure_policy`) that `expose_tools`/`expose_resources`/`expose_prompts` all resolve through, plus the `prompt_exposed`/`resource_exposed` matchers and the shared `log_exposure_filter` debug event. Never add a second policy implementation. |
| `pool/validate.rs` | `validate_upstream_config` + the `validate_*` tests. |
| `pool/connect.rs` | `connect_upstream` / `_http` / `_websocket`, `runtime_origin_label`, jitter/oauth-log helpers (reads env). All transport fns are generic over the client handler `H: ClientHandler`; `connect_upstream_with_client` passes `()` (the default for pooled connections), while `connect_upstream_with_handler` is the seam the relay path uses to install a `RelayClientHandler`. |
| `pool/http_cancellation.rs` | Builds the bounded HTTP/Unix-socket cancellation side channel, serializes relay-token requests and standard cancellation notifications, and requires an acknowledged relay-token response before treating delivery as correlated. |
| `pool/connect_stdio.rs` | `connect_stdio_upstream` (child-process spawn + process-group guard) + `connect_in_process_service_peer`. |
| `pool/connect_stdio_tests.rs` | Unix-only regressions for the stdio connect path: a child that exits before answering the handshake is spawned exactly once and is never remembered as a legacy-lifecycle command, even when its stderr tail resembles a lifecycle rejection, and a **live** child's stderr never drives that classification either. |
| `pool/connection.rs` | `UpstreamConnection` `Debug`/`Drop`/`shutdown` + `UpstreamPool::acquire_peer`. |
| `pool/lifecycle.rs` | `drain_for_swap` (pool replacement) and `drain_for_exit` (process exit: bounded, then drops the remaining connections, which kills their process groups). |
| `pool/discover.rs` | `discover_all_inner` + `discover_all*` variants + `routable_upstream_peers`. |
| `pool/ensure.rs` | Lazy seeding + on-demand tool discovery; `replace_catalog_tools` shared mutator. |
| `pool/capability.rs` | `discover_capability_counts`. |
| `pool/probe.rs` | `ensure_probe_task` + `reprobe_upstream` background heartbeat/reconnect. |
| `pool/registration.rs` | In-process service-peer registration. |
| `pool/relay.rs` | `RelayClientHandler`: a `ClientHandler` for dedicated upstream connections that mirrors the downstream agent's MRTR input capabilities. `UpstreamPool::call_tool_relayed` uses a per-`(upstream, session_id, subject, capability_fingerprint)` connection cache (`relay_connections`) or opens one through the generic connection seam. Capability generations coexist so renegotiation cannot terminate an older in-flight call. Calls preserve typed MCP errors and `input_required`; the handler does not implement legacy server-initiated callbacks. MCP proxy branches forward the current request capability snapshot, including an empty snapshot when metadata is absent. The raw branch also honors the configured `MCP_UPSTREAM_RELAY_MODE=pooled` opt-out. |
| `pool/relay_cache.rs` | Relay capability fingerprints, cache key/value ownership, downstream rebinding, and bounded relay-cache LRU eviction. Keeps connection lifecycle state separate from relay request translation/execution. |
| `pool/relay_cancellation.rs` | Coordinates acknowledgement-aware relay-token cancellation, standard cancellation compatibility delivery, fixed relay-send deadlines, and bounded detached request-handle cleanup. |
| `pool/relay_cancellation_tests.rs` | Focused regressions for early false acknowledgements, blocked relay sends, and stalled request-handle cleanup. |
| `pool/tasks.rs` | Shared durable-route authorization for get/update/cancel, current request cancellation/capabilities, and retained or reacquired task peers. |
| `pool/task_reconnect.rs` | Authorized peer reacquisition without replaying task creation; configuration/credential publication guards and companion retirement. |
| `pool/task_registration.rs` | Durable-before-ack registration, dispatched-config binding, live-before-ID publication, bounded early notifications, and replacement-safe rollback. |
| `pool/task_route_store.rs` | Metadata-only SQLite operations, bounded asynchronous admission, transactional quota checks, persisted retention observations, and durable revocation with quarantine on failure. |
| `pool/task_route_schema.rs` | Atomic schema initialization/validation, SQLite durability settings, and no-follow owner-only database opens. |
| `pool/task_route_record.rs` | Opaque ID validation, immutable owner/config binding, upstream timestamps, checked TTL arithmetic, and monotonic observations. |
| `pool/task_route.rs` | Public surface-neutral route authorization and per-request capability/cancellation context. |
| `pool/notifications.rs` | Owns the normalized notification event bus plus generation-guarded `subscriptions/listen` acknowledgment snapshots, retry tasks, concurrent refresh batching, and exact-upstream tool re-listing before downstream catalog publication. |
| `pool/oauth_invalidation.rs` | Single credential-lifecycle boundary that closes subject, relay, and task-retained peers after OAuth replacement, refresh, clear, or shared-provider revocation; returns structured invalidation counts without revealing raw subjects. |
| `pool/list_changed_refresh.rs` | Per-upstream, coalesced `list_changed` refresh workers (`ListChangedRefresher`, `ListChangedKinds`, `LIST_CHANGED_COALESCE_WINDOW`). The bus consumer only records which kinds an exact upstream reported; a worker task per upstream waits one coalescing window, re-lists that upstream's tools and/or resources concurrently (`refresh_after_list_changed`; prompts need none), then calls the injected forwarder so the downstream notification is never sent while the cache is still stale. One upstream's slow re-list never delays another upstream's events. Dropping the refresher aborts its workers, so its lifetime matches the consumer that feeds it. |
| `pool/list_changed_refresh_tests.rs` | Regressions for the refresh workers: a gated slow re-list does not delay another upstream's forwarded notification, a burst from one upstream collapses to at most two re-lists with one forwarded notification each, prompts forward without a re-list, and dropping the refresher aborts in-flight workers. |
| `pool/notifications_tests.rs` | Focused regressions for acknowledgement visibility, stale-generation isolation, concurrent refresh deadlines, and retry after initial failure. Its `SubscriptionServer` fixture (with a `resources/list` gate and call counter) is shared with the list-changed refresh tests. |
| `pool/listing_timeout_tests.rs` | Focused regressions for the per-upstream listing wall-clock bounds: stalled prompt/template listings must degrade to partial data within the `listing_catalog_timeout` budget. |
| `pool/catalog_pagination.rs` | Bounded pagination for catalog listing RPCs (`collect_bounded`): at most `MAX_CATALOG_PAGES` (64) pages per upstream per pass, plus per-page item and cursor-byte caps and a total deadline. The per-traversal item cap returns the collected prefix successfully and logs truncation. Shared item/byte budget exhaustion, page, cursor, serialized-byte, and deadline violations are hard errors. Every upstream listing path (tools, prompts, resources, templates: connect-time discovery included) must use this instead of rmcp's unbounded `Peer::list_all_*`; `/clippy.toml` bans the `list_all_*` methods outright. The per-upstream listing wall-clock cap (`catalog_listing_timeout` / `CATALOG_LISTING_TIMEOUT`) lives in `pool/resources_list.rs`. |
| `pool/catalog_publication.rs` | Immutable publication of the routable tool, regular-resource, regular-resource-template, and regular-prompt projections; deliberately excludes UI resources/templates, skills, OAuth subjects, local and synthetic rows, and unrelated capability health. Also owns each upstream's retained resource snapshot (`ResourceSource`, regular and `ui://` rows validated and byte-budgeted together, stamped with `listed_at`), the cache-only listing `cached_upstream_resources_allowed`, and `cold_resource_snapshots`, which classifies snapshots as missing or stale for the warm-up. A snapshot **admission** failure (duplicate or malformed URI, oversized row, breach of the retention budget shared by all upstreams) is a per-upstream verdict for resources and resource templates: it withholds only that upstream from the projection and never unpublishes the others. The verdict is retained in `ResourceSourceState::Failed` / `ResourceTemplateSourceState::Failed` and read back by `withheld_snapshots`, which is what admin surfaces render; it is deliberately **not** written to the entry's capability `last_error`, because resources, resource templates and resource reads share that one slot and every success clears it. The other publication failures still apply to all upstreams at once and are all-or-nothing: an incarnation mismatch (an internal invariant violation), the `MAX_UPSTREAM_RESOURCES` route cap, the publication-time byte ceiling, and the whole prompt projection. Each projection carries an independent generation so one catalog family cannot perturb another's publication identity. Owns the `CatalogWriteGuard` republish invariant: `catalog_write()` hands out the guard and its `Drop` calls `publish_if_changed()`, so no caller has to mark a projection dirty by hand. A `land:` merge silently dropped this module's `mod` declaration, which is what motivated the `xtask` module-reachability gate. |
| `pool/skills_exposure.rs` | Explainable exposure decisions for validated Agent Skills (`SkillExposureReason`: `allow_all` / `matched_pattern` / `not_matched`). Enforcement and the admin explanation evaluate the same compiled `SkillExposurePolicy`, so the admin surface never reverse-engineers a reason from a boolean after the policy context is gone. |
| `pool/tools_call_exact.rs` | Exact publication-bound regular `tools/call` kernel. Crate-private, deliberately unmounted, and freshness-only: it does not authorize AssetUse/admin/destructive execution and does not elicit. Usage telemetry is scheduled only after an exact checked apply and stays unattributed on this path. SEP-2243 recovery treats rmcp's peer-object schema cache as a non-authoritative transport hint only. |
| `pool/tools.rs` | Tool queries (`healthy_tools*`, `find_tool*`, `tool_schema`, exposure rows, summaries, runtime metadata, health). `subject_scoped_tools` applies `expose_tools` from the live `UpstreamConfig`, since a subject-scoped tool list never reaches the catalog and so has no `UpstreamEntry::exposure_policy` to read. |
| `pool/tool_call_cancel.rs` | Cancel-aware `tools/call` (both the `call_tool` and single-shot `call_tool_once` shapes; `Peer::call_tool` is one round trip: the MRTR round-driving loop lives on `RunningService`, which the pool never holds). rmcp has no drop-based cancellation for ordinary requests, so dropping a response future abandons the local await while the upstream keeps running. The guard here sends `notifications/cancelled` for the in-flight request id if the future is dropped before the response arrives, and disarms on every terminal outcome. Delivery is detached but bounded by `CANCELLATION_DELIVERY_TIMEOUT` and logged, so a wedged upstream cannot accumulate parked tasks holding peer clones. Fires on *any* early drop, which is how the Code Mode path (which cancels by dropping the call future rather than passing a token) is covered without threading anything across the crate boundary. Pooled-path counterpart to `relay_cancellation.rs`. |
| `pool/pooled_cancellation_tests.rs` | Regressions pinning pooled-path cancellation: a cancelled call surfaces `CapabilityCallError::Cancelled`; the upstream observes the cancellation (its `context.ct` fires) and does not run to completion; a call cancelled *before* dispatch never reaches the upstream at all (the `biased` guarantee); a Code-Mode-style dropped future notifies too; a timeout notifies too; repeated cancellations do not trip the circuit breaker; and an uncancelled call is unaffected. |
| `pool/tools_call.rs` | `call_tool` + `subject_scoped_call_tool`. Owns `subject_scoped_tool_is_exposed`: the fail-closed `expose_tools` guard the OAuth execution primitives (here and the subject-scoped arm of `call_tool_relayed`) apply so a hidden tool is uncallable independently of which caller resolved the owner. |
| `pool/tools_exposure_tests.rs` | Focused regressions for `expose_tools` parity between the catalog-backed and OAuth subject-scoped paths: symmetry, fail-closed on a malformed or empty allowlist, per-upstream policy isolation, and hidden-means-uncallable. |
| `pool/usage_record.rs` | `record_usage_call`: fire-and-forget usage-telemetry write after every tool/resource/prompt call outcome, bounded by `UsageStore`'s write semaphore. |
| `pool/health.rs` | Circuit breaker: `record_*`, `should_reprobe*`, `*_last_error`, `upstream_status`/`upstream_count`. |
| `pool/resources_exposure_tests.rs` | Regressions pinning `expose_resources` on both the listing and the read (list-only filtering is a bypass). |
| `pool/prompts_exposure_tests.rs` | Regressions pinning `expose_prompts` on the listing, `prompts/get`, and subject-scoped owner lookup. |
| `pool/resources_list.rs` | Bounded resource listing + synthetic `gateway_*` documents. Three entry points: the live fan-out (`list_upstream_resources*`, which republishes snapshots), the cache-only projection the MCP `resources/list` handler and Code Mode read (`cached_upstream_resources_with_provenance_allowed`), and the single-flight warm-up that re-lists only missing or stale snapshots (`spawn_resource_snapshot_warmup`, run to completion regardless of the caller's deadline). Both listings share one bound (`bound_listed_resources`). OAuth listings reuse the per-subject connection cache. Native `ui://` (mcp-ui) resources skip the `lab://upstream/{name}/…` rewrite so they stay addressable by the same URI a tool's `_meta.ui.resourceUri` references. |
| `pool/subscription_schedule.rs` | Coalesces resource-triggered subscription refreshes onto cancellable background batches so `resources/list` never waits for acknowledgement handshakes. |
| `pool/resources_read.rs` | `read_upstream_resource` + `subject_scoped_read_resource` + `read_upstream_ui_resource` (reverse-looks-up the owning upstream by cached native `ui://` `resource_uris`, forwards the read, preserves the native URI for mcp-ui widget resources, with **no** `lab://upstream/` rewrite). |
| `pool/resource_links.rs` | Prefixes the resource URIs in tool results, prompts and completed tasks so `resources/read` accepts them. Every path that returns an upstream answer applies it. Takes the prefix off again in the arguments sent to the same upstream. |
| `pool/prompts_list.rs` | Prompt listing + ownership lookup (`collect_upstream_prompts`, `find_prompt_owner`, …). |
| `pool/prompts_get.rs` | `subject_scoped_prompts`, `get_prompt`, `subject_scoped_get_prompt`. |
| `pool/prompts_exposure.rs` | `retain_exposed_prompts`: applies incarnation-checked compiled `expose_prompts` policies to an already-merged prompt list. |
| `pool/rate_limit.rs` | Per-`(upstream, subject)` connect holds after an HTTP 429 (`RateLimitHolds`), the `retry after N s` message, and epoch fencing so a late 429 from a replaced definition holds nothing. See [Rate limits](../services/UPSTREAM.md#rate-limits-http-429). |
| `pool/events.rs` | Proxied SEP-3415 Events. `events/list` reads only live connections that declared Events, never connects, and shares one deadline and byte budget across the fan-out; `events/poll`, `events/subscribe` and `events/unsubscribe` run through the capability-call skeleton; `events/stream` runs on the caller's relay connection behind a process-wide stream cap. |
| `pool/extensions.rs` | Generic SEP-2133 extension and `experimental` passthrough: aggregation of declarations from shared connections, with Labby-owned keys filtered out of both maps. |
| `pool/relay_custom_request.rs` | Extension requests Labby does not own: `custom_request_relayed` on the caller's relay connection, `custom_request_pooled` through the capability-call skeleton. |
| `pool/relay_input.rs`, `pool/relay_input_park.rs`, `pool/relay_input_answer.rs` | Server-to-client requests a legacy upstream raises during a relayed call: forward to a legacy downstream session, or park the call behind a single-use `requestState` and return `input_required` to an MRTR client; driving, resuming, expiring and abandoning parked calls. `pool/relay_input_testkit.rs` holds their fixtures. |
| `pool/legacy_client.rs` | Client-handler wrapper for legacy `initialize`; on a pooled connection, `PooledLegacyEvents` turns the connection's own notifications into bus events and drops request-scoped extension notifications. |
| `pool/legacy_subscriptions.rs` | Legacy `resources/subscribe` over the pooled connection, counted per connection incarnation, under the call permit, stopping on a 429. |
| `pool/task_route_error.rs` | Typed failure of a routed `tasks/get`/`tasks/update`/`tasks/cancel`; keeps an upstream JSON-RPC error verbatim. |
| `pool/testsupport.rs` | Shared fixtures and mock servers, enabled by tests or the `testkit` feature (`pub(crate)`). |

**The 500-LOC limit (tests included) remains the target and the rule for new
files.** Multiple legacy upstream modules still exceed that target and require
follow-up splits. All new files added to `pool/` must stay under 500 LOC.

## Key Types

- `UpstreamPool`: holds live connections and discovered tool catalogs. Cloneable (Arc internals).
- `UpstreamEntry`: snapshot of a single upstream: name, tools, health state.
- `UpstreamTool`: a discovered tool with its cached input schema and owning upstream name.
- `UpstreamHealth`: `Healthy` or `Unhealthy { consecutive_failures }`.
- `UpstreamConnection`: a live rmcp `Peer<RoleClient>` with its owning `RunningService`.

## Constants

| Constant | Value | Location |
|----------|-------|----------|
| `CIRCUIT_BREAKER_THRESHOLD` | 3 | `types.rs` |
| `REPROBE_INTERVAL` | 30 seconds base | `types.rs` |
| `MAX_REPROBE_INTERVAL` | 30 minutes | `types.rs` |
| `DEFAULT_UPSTREAM_CALL_CONCURRENCY` | 8 per upstream | `pool/helpers.rs` |
| `DISCOVERY_TIMEOUT` | 15 seconds (HTTP/WebSocket/Unix socket) | `pool/helpers.rs` |
| `STDIO_DISCOVERY_TIMEOUT` | 60 seconds | `pool/helpers.rs` |
| `DEFAULT_MAX_RESPONSE_BYTES` | 10 MiB ordinary response | `pool/helpers.rs` |
| `DEFAULT_MAX_SKILL_RESPONSE_BYTES` | 24 MiB Skills wire response | `pool/helpers.rs` |
| `FIRST_HOLD` / `LONGEST_HOLD` | 15 seconds, doubling to 5 minutes, after a 429 that names no wait | `pool/rate_limit.rs` |
| `LONGEST_NAMED_HOLD` | 15 minutes, the longest `Retry-After` honoured | `pool/rate_limit.rs` |
| `MOST_HOLDS` | 1024 `(upstream, subject)` holds | `pool/rate_limit.rs` |
| `UPSTREAM_ERROR_PASSTHROUGH_CAP_BYTES` | 256 KiB retained upstream JSON-RPC error | `pool/capability_call.rs` |
| `MAX_PROXIED_STREAMS` | 128 proxied `events/stream`s across all upstreams and callers | `pool/events.rs` |
| `MAX_LIST_PAGES` / `MAX_LISTED_EVENTS` | 4 `events/list` pages and 256 events per upstream | `pool/events.rs` |
| `DRAIN_WINDOW` | 50 ms wait for straggling stream notifications | `pool/events.rs` |
| `LEGACY_SUBSCRIBE_CONCURRENCY` | 8 legacy `resources/subscribe` at once | `pool/legacy_subscriptions.rs` |
| `MAX_PARKED_RELAY_INPUTS` | 256 parked relay calls | `pool/relay_input.rs` |

## Credential and lifecycle error boundaries

`auth.rs::required_bearer_token` rejects an explicitly configured but missing or
empty bearer credential before connection/spawn with
`upstream_credential_missing`. A present empty or non-Unicode environment value
does not fall back to a stale installation `.env` value. Omitting the credential
reference still selects anonymous access. Preserve this typed failure through
lazy discovery; it requires admin repair, not caller reauthentication.

For HTTP `server/discover`, auth, quota, and server-failure statuses must not
be mistaken for evidence of an older MCP lifecycle. The adapter preserves
eligible JSON-RPC errors, rebinding a mismatched ID only for discovery; ordinary
RPCs still require exact IDs. A stdio command remembered as `initialize`-only is
probed with `server/discover` again once it answers `initialize` with `-32601`. See [Error Contract](ERRORS.md#upstream-http-errors-during-lifecycle-discovery).
Stdio logs now separate spawn, protocol negotiation, and initial tool-catalog
refresh, carrying PID and generation without logging argv values.

Tool-request tracing is composed by `labby-gateway::trace_context` above the
transport: it injects a fresh child context into request metadata, preserves
unrelated metadata, and instruments the outbound future with that same child.
Retries reuse the prepared request context. The pool log helpers inherit these
spans; baggage is never an authorization or routing input. See
[Observability](OBSERVABILITY.md#mcp-request-trace-propagation).

## Rules

- Do not read env vars outside `pool/helpers.rs` (`max_response_bytes()`, `upstream_discovery_concurrency()`) and the connect modules (`pool/connect.rs`, `pool/connect_stdio.rs`, `pool/http_cancellation.rs`). Keep env reads confined to that small, named set of places.
- Do not import MCP-specific types (envelopes, registry) from `mcp/`.
  The `InProcessConnector` IoC seam (`pool.rs`) is the correct boundary: the
  MCP layer (`crate::mcp::in_process_peer`) injects a connector at startup; the
  pool calls it without knowing about `LabMcpServer`. As of A-M6, `connect_stdio.rs`
  no longer has any `crate::mcp` import: the boundary is clean. Do not re-add
  `mcp/` imports to any `dispatch/upstream/` file.
  **PATH/basename-only spawn-guard caveat (S6):** the spawn-guard allowlist check
  in `crate::security::spawn_guard` (`crates/labby-gateway/src/security/spawn_guard.rs`) is basename-only:
  `/tmp/x/node` passes because its basename is `node`. This is an accepted
  residual: the trust boundary is admin-write access to the gateway config, and
  no further PATH resolution is performed at spawn time. See
  that module for the canonical comment.
- Do not import API-specific types (router, state) from `api/`.
- **A Unix upstream is an HTTP upstream with another connection.** `transport/unix_socket.rs` only builds a `reqwest::Client` for the socket and the URL to ask it for; `BodyCappedHttpClient` handles the messages. Do not add a second message client for sockets: the one Labby had read a 429 with a JSON-RPC body as the upstream's own error. Normal upstream RPCs and the relay-cancellation side channel must use this client so rate limits, Host/request-target handling, response caps, SSE limits, auth, and SEP-2243 header behavior cannot drift apart.
- The pool is constructed in `cli/serve.rs` and injected into `AppState` and `LabMcpServer`.
- Circuit breaker accounting is owned by the pool's capability/relay primitives.
  Adapters must not record a second failure or success for an already-accounted
  call. Completed tool errors and valid MCP rejections prove reachability;
  caller cancellation does not trip the breaker. Open circuits use exponential
  quarantine, and every failed reprobe resets the quarantine clock. See
  [Error Contract](ERRORS.md#circuit-breaker-and-completed-tool-errors).
- A caller-attributed tool call must carry the downstream cancellation token. `timed_capability_call_with_timeout` takes `cancel: Option<&CancellationToken>` and abandons both the bulkhead wait and the RPC when it fires, letting the RPC's own guard tell the upstream to stop. `None` is correct only for fan-out/discovery passes, which have no downstream request to withdraw from. Do not add a parallel `*_cancellable` method: thread the token through the existing signature.
- `biased;` in those `select!`s is load-bearing. The RPC future is lazy, so polling the token first means an already-cancelled caller never dispatches the request at all; without it tokio's random order writes the request out roughly half the time, running a side effect for a caller that is already gone.
- A cancelled call is NOT a circuit-breaker failure (the caller withdrew and the upstream is healthy) and it logs at INFO with `event = "cancelled"`, not the WARN `event = "error"`. Client disconnects are routine; upstream error rate is the primary is-my-gateway-sick signal and must not be buried under them. The no-breaker decision depends on the HTTP transport backstop exceeding the upstream deadline (`LabConfig::http_request_timeout`), so a wedged upstream still trips through `Timeout` before any caller withdraws.
- Every caller-attributed upstream RPC must pass through the per-upstream bulkhead. Do not bypass `timed_capability_call` or the relay generation registration when adding tool, prompt, resource, or task paths. The documented exceptions are the fan-out aggregation passes, discovery (`pool/discover.rs`) and prompt/resource listing (`pool/prompts_list.rs`, `pool/resources_list.rs`), which run under their own discovery concurrency/timeout bounds, keep deliberate partial-result semantics, and record per-upstream failures through the circuit breaker, `*_last_error`, and classified `warn!` logs instead.
- **SEP-2243 tool-header recovery is exact and single-shot.** rmcp derives
  `Mcp-Param-*` mirrors from `x-mcp-header` annotations learned by `tools/list`
  on each transport. Pooled, OAuth-subject, and MRTR relay connections may hold
  independent schema caches. On rmcp's typed `ErrorCode::HEADER_MISMATCH`, the
  tool-call primitive re-lists tools on that exact peer to refresh rmcp's
  transport-local schema cache and retries the same request once under the
  original deadline. The relay path must keep that refresh/replay state in the
  boxed `send_relay_tool_request_with_header_recovery` helper: inlining it into
  `call_tool_relayed` makes the already-large future exceed Tokio worker stack
  headroom when relays nest across multiple Labby hops, even on calls that never
  take the recovery branch. Do not synthesize parameter headers from arbitrary
  arguments, broaden the matcher to ordinary MCP errors, inline the recovery
  state back into the relay future, or add an unbounded retry loop: annotated
  headers are a selective privacy boundary and HeaderMismatch is the
  pre-dispatch signal that makes one replay safe. Recovery observability uses
  `action = "tool.header_mismatch"`, `tool.header_cache.refresh`, and
  `tool.header_cache.retry`; each event carries the upstream name and its
  monotonic counter. `gateway.status` also shows non-zero
  `header_recovery` counters per upstream. The regression test
  `relay_header_recovery_future_stays_structurally_boxed` enforces the durable
  invariant directly: the HeaderMismatch refresh/replay helper returns a
  `BoxFuture`, so unrelated growth in `call_tool_relayed` cannot weaken or
  spuriously trip the guard. Do not inline that recovery state back into the
  outer relay future.
- OAuth credential mutation is a run barrier, not merely a token-cache
  update. Callback replacement, clear, a refresh the provider rejects, and shared-provider revocation
  must route through `pool/oauth_invalidation.rs` so initialized subject peers,
  OAuth relay peers, and task-retained peers are closed before success is
  reported. A successful refresh of the same grant changes no authority: live
  clients load the token from the credential store for every request, so their
  peers and running calls stay. Never log raw OAuth subjects from this boundary; emit only
  `upstream`, a bounded `reason`, and per-cache invalidation counts.
- **Exposure is enforced on discovery *and* on access.** `expose_tools`,
  `expose_resources`, and `expose_prompts` must each gate the listing path and
  the direct-access path (`tools/call`, `resources/read`, `prompts/get`,
  `completion/complete`) on every routing variant: catalog-backed, OAuth
  subject-scoped, and MRTR relay. Filtering only the list leaves the item
  reachable by name/URI, which is a bypass, not a restriction. Catalog-backed
  paths read the compiled policy off `UpstreamEntry`; subject-scoped and relay
  paths have no catalog entry and resolve it from the live `UpstreamConfig`
  through the same `pool/entries.rs` helpers. The cached
  `prompt_names`/`resource_uris` inspection snapshots stay deliberately
  unfiltered so the admin exposure editor can still see excluded entries.
- Stdio lifecycle ownership lives in `pool/stdio_transport.rs`; it is the single waiter for child exit so PID, generation, exit status, stderr tail, and invalidated requests remain correlated. Its `ChildExitObserver` records the `transport_eof` termination, and `connect_stdio.rs` consults it before any lifecycle-compatibility respawn: a child that died before answering proves nothing about which MCP lifecycle it speaks.
- **Lifecycle classification reads the MCP error alone.** `compatibility_retry`
  must be given `StdioConnectError::protocol_error()`, never
  `diagnostics_with_error()`. The latter appends the child's captured stderr,
  and "Method not found" is ordinary MCP server log vocabulary, so matching
  protocol patterns against it downgrades and respawns healthy upstreams. The
  child-exit gate cannot cover this: a still-running child never sets it, and
  the exit is not observable at all when the handshake fails at the send step.
  Full diagnostics remain correct for admin-facing errors, the fallback log
  line, and `cache_repair`, which is legitimately stderr-driven.

## Legacy sessions

rmcp refuses to send `input_required` to a pre-2026-07-28
session. `mcp/legacy_input.rs` downgrades it instead, in
`LabMcpServer::{call_tool,get_prompt,read_resource}` and the stdio bridge:
each `inputRequests` entry is sent to the session as `elicitation/create`,
`sampling/createMessage` or `roots/list`, and the request is retried with the
answers (keyed as issued) and the server's `requestState`, up to
`DEFAULT_MRTR_MAX_ROUNDS`. It sends a legacy request only when the session
declared the capability at `initialize`; otherwise the call fails with
`-32021` and `input_required_unsupported`. The declared capabilities are also
written into each request's `_meta` `clientCapabilities` (only when absent), so
the relay and Labby's own confirmation gate see them. Keep that driver the only
place a legacy session is asked for input, and never answer a request inside
Labby.

Legacy change notices go through the same `PeerRegistry`: a persistent legacy
session (`transport_label == "stdio"`) registers a `NotificationTarget::LegacyPeer`
at `on_initialized`, removed when its transport closes. Stateless HTTP cannot
push, so `withhold_legacy_unusable_capabilities` clears every push capability
for it. Do not advertise a legacy push capability a transport cannot deliver.
