# labby-codemode — Host-Neutral Code Mode Runner

This crate owns the host-neutral JavaScript execution sandbox. Gateway-specific
catalog/search wiring lives in `labby-gateway`; this crate should stay focused
on runner execution, protocol, snippet/artifact handling, normalization, and
shared Code Mode data types.

Exception: this crate also owns Labby's runner-reserved local Code Mode
providers (`state`, `git`, `openapi`, and `sandbox`). They are not host upstream tools.
`state`/`git`/`sandbox` remain unscoped admin/trusted-local only. OpenAPI static/no-auth
operations keep that same boundary, but an operation configured with a
subject-scoped `oauth_upstream` may be dispatched by an authenticated unscoped
caller with execution authority and a verified subject. Route/tool-scoped runs
remain excluded. The host resolves the OAuth credential after the sandbox
boundary; the kernel never interprets or persists it.

The `state` and `git` providers serialize workspace access with `WORKSPACE_LOCKS`.
`enqueue_local_provider_call` dispatches OpenAPI before acquiring a workspace
lock. Read the registry and HTTP client from the host via `openapi_registry()`
and `openapi_http_client()`, and resolve caller credentials through
`resolve_openapi_credential()`. Keep outbound HTTP in `labby-openapi`: its
`reqwest` client requires HTTPS, disables redirects, and revalidates peer IPs.
Keep specification parsing and HTTP dispatch there.

`sandbox` is the optional disposable-workload provider. Its `microsandbox-sdk`
feature and operator-owned `LABBY_CODE_MODE_SANDBOX_PROFILE_JSON` are separate
from the Linux Microsandbox runner transport below. Workloads use their own
admission/cleanup lifecycle outside `WORKSPACE_LOCKS`; they cannot acquire
caller-selected mounts, networking, or credentials. Without the feature,
dispatch reports `not_available`. Tests using validation or fake transports do
not establish that a real microVM works; see [crate reference](README.md).

`codemode.search`/`codemode.describe` intentionally do **not** use the
`local_provider.rs`/`WORKSPACE_LOCKS` admin-only gate. `search()`'s matching
stays a pure in-sandbox JS closure over a catalog that is already
filtered per-entry through `discovery_entry_visible()` (tool entries use
`scope.allows()`, metadata authorization belongs to its source) before discovery/proxy JS is
generated (`execute.rs`'s `build_code_mode_proxy`), and remains available to any
`can_execute()` caller, including route-scoped and tool-scoped ones.

`codemode.describe()`'s target-matching (exact id/path/helper, bare-name,
ambiguous-target resolution) also stays local JS, over the same scope-filtered
`__codemodeDiscovery` index `search()` uses. The resolved entry's `.dts` type
body is fetched through `callTool("__lab_internal::describe_types", { id })`, but
the host resolves it from the exact `ToolsRender` snapshot retained when
`build_code_mode_proxy` built that execution's discovery index. It therefore does
not re-enumerate the broad live catalog after target resolution. The reserved
bridge still re-applies `discovery_entry_visible(entry, scope)`; a direct internal
call made before proxy construction may fall back to `list_tools`, and any failure
on that fallback propagates so sandbox `describe()` can expose an explicit
`schema_status: "unavailable"` plus `schema_error` instead of silently
omitting the parameter declaration.

Historical search/describe tradeoffs and dated probe results live in the
[crate reference](README.md#discovery-implementation-history). Preserve the
host-side snapshot and authorization contracts above.

`CatalogRenderCache` (`labby-gateway`) remains a single-slot cache with no scope
component in its fingerprint, unchanged by the Arc-wrap — and **every** caller
reaches it, not only the unscoped CLI path (an earlier version of this note
claimed otherwise; that was never true — `catalog_from_tools` reads/writes this
cache unconditionally, `use_cache` only selects where `raw_tools` is sourced
from). That's safe in practice only because the fingerprint is derived from
`raw_tools`' actual content, so a cache hit implies content equivalence
regardless of who's asking. It does **not** make the cache scope-safe at the
tool level: `CatalogRenderCache`/`ToolsRender.entries` is filtered by namespace
(`allowed_upstreams`) at best, never by `ToolScope`'s finer-grained per-tool
grant. `describe_types` originally skipped that per-tool filter and leaked
`.dts` (parameter type signatures) for tools outside a caller's `scope.tools`
grant to any caller who called `callTool("__lab_internal::describe_types", ...)`
directly rather than through `codemode.describe()`'s own already-scoped
matching — it now applies `discovery_entry_visible(entry, scope)` before
returning a result, matching `semantic_rank`'s host-side filtering
(`code_mode_host.rs`) and `build_code_mode_proxy`'s own filtering. See
`crates/labby-gateway/src/gateway/code_mode.rs`'s `CatalogRenderCache` doc
comment for the full fingerprint-safety argument. Any new `__lab_internal::*`
handler that reads `.entries` must apply this same filter — nothing upstream
of it enforces scope at the tool level.

---

## Runtime — QuickJS via subprocess stdio (NOT Wasmtime)

The live Code Mode runner is a **QuickJS subprocess** communicated with
over a framed stdio line protocol. There is NO Wasmtime/fuel path on any live
code path; the old Wasmtime runner reference file was deleted during extraction.

Execution limits (QuickJS side):
- **Configurable wall-clock timeout** — `CodeModeConfig.timeout_ms` defaults to 30 seconds, with validated values of 1–300,000 ms. `execute.rs` reserves response time and `runner_drive.rs` enforces the resulting deadline.
- **80 MiB memory limit** — enforced by `labby-js-heap`; QuickJS's own `set_memory_limit` misses part of its arenas. Hitting the limit can crash the engine, so never run it in the host, not even to parse (`snippet_check.rs`).
- **Stack depth limit** — enforced by QuickJS natively.

The emitted `ToolError` kind when the wall-clock timer fires is `"timeout"`.
`code_mode_fuel_exhausted` is NOT emitted by this runner; see `docs/dev/ERRORS.md`.

---

## Warm-runner pool (Perf H1)

The runner **process** is pooled and long-lived; the **JS runtime is rebuilt
per execution**. This amortizes the dominant fixed cost (fork + process startup)
while isolating the JS heap. The parent must also enforce ownership of the
stdio frames: a fresh heap does not remove replies already in the pipes.

- **Runner loop.** `runner.rs` reads a `Start` → builds a FRESH QuickJS runtime
  + context → installs the bridge globals → runs to settle → emits `Done`/`Error`
  → resets per-execution state and **loops back to read the next `Start`**. The
  child loop exits on stdin EOF; the parent terminates failed/recycled runners.
- **Fresh runtime per `Start` is the contract.** Never reuse a QuickJS runtime
  across executions — a brand-new runtime has no globals, no
  `__labPendingToolCalls`, and no captured data from a prior caller. This
  heap isolation is separate from the parent-enforced protocol boundary.
- **Per-execution resets** (`runner.rs`): the `next_seq` counter resets to 0.
  `reset_execution_jail` attempts to remove the previous cwd jail and enter a
  fresh subdirectory. Filesystem failures are non-fatal; the runner keeps an
  isolated working directory, but a fresh directory is not guaranteed. This
  reset is defense-in-depth; fresh JavaScript runtime creation is the required
  cross-caller JS-state isolation contract.
- **Parent pool** (`pool.rs`, `pool/runner_handle.rs`, `pool/config.rs`): a
  bounded set of long-lived runner handles, one execution per runner at a time
  (`size` runners ⇒ `size` concurrent executions). Slot ownership uses an explicit
  free-list so concurrent checkouts never collide.
- **Disposition.** Only `Done` with native `reuse_ready: true` proof and no
  pending host work is **released** back to the pool. A bounded native ledger
  tracks emitted requests and consumed replies independently of caller-mutable
  JS maps, including both step phases on the reused seq. Missing/false proof
  preserves the successful response and completed trace but **evicts without
  replay** when host work has settled. `Done` with pending host calls remains a
  protocol error. A per-execution `Error` cancels/drops pending host work and
  **evicts without replay**, preserving its structured error and partial trace.
  Late replies or terminal frames can remain even when the pending set is empty;
  never reuse an errored runner merely because its JS runtime was dropped.
  If a pooled runner exits before emitting
  any valid protocol event, it is **evicted** and the execution is replayed once
  on a guaranteed-fresh ephemeral runner; no host-visible side effect could have
  crossed the protocol boundary yet. A crash after protocol activity, timeout, or
  protocol fault is **evicted without replay**.
- **Settlement deadline semantics.** External `callTool` work reserves a result-ack
  window that scales with the in-flight call count up to a bounded ceiling;
  `runner_drive.rs::result_ack_reserve` owns the calculation. The window stays inside
  the per-execution wall-clock budget and applies only when the remaining time
  exceeds twice the computed reserve. This leaves time to relay `ToolResult`/`ToolError` and
  receive `Done`/`Error` without materially shortening healthy upstream calls.
  The separate hung-runner watchdog remains 5 seconds. After the final tool result
  is relayed, the runner gets up to that 5-second grace, but never beyond the outer execution
  deadline. `runner_settlement_timeout` is emitted only when the full dedicated
  grace expires; if the outer deadline arrives first, surface the ordinary Code
  Mode `timeout` instead. Very short executions that cannot fit the reserve keep
  their original tool deadline and therefore remain outer-deadline limited.
  Arming the reserve emits `action = "codemode.result_ack.reserve"`,
  `event = "armed"`, `reserve_ms`, and a process-lifetime monotonic
  `result_ack_reserve_use_count` at DEBUG. A genuine full-grace expiry emits
  `action = "codemode.settlement"`, `event = "watchdog_expired"`, and
  `settlement_watchdog_expiry_count` at WARN. These counters stay in local
  structured logs; never expose process-wide values in caller result payloads.
- **Recycle-after-K.** A pooled runner is killed+respawned after `recycle_after`
  executions (default 100) as cheap insurance against native-side fragmentation.
- **Backpressure.** When all pooled slots are busy, a checkout spawns a bounded
  ephemeral (overflow) runner (`max_overflow` cap) — never unbounded growth, never
  an indefinite queue. Overflow is logged at `action = "pool.overflow"`.
- **Turns.** `RunnerPool::checkout_for` admits executions through
  `pool/admission.rs`: at once while capacity (`size + max_overflow`) is free,
  otherwise the waiting caller (subject) with the fewest running goes first. Clients in
  `LABBY_CODE_MODE_PRIORITY_CLIENTS` (default `vml`) pass that line, here and at each
  upstream's call slots (`UpstreamCallSlots` in labby-gateway), and find an eighth kept free. The
  lease holds the turn until the runner is available again. An execution started
  by one that holds a runner bypasses the turns, or it would come last while its
  own parents wait for it.
- **Config + kill switch** (env, read at manager construction):
  - `LABBY_CODE_MODE_POOL_SIZE` — pooled runners (default 2, clamped to 16).
    **`0` disables pooling** → the drive layer falls back to spawn-per-execution
    (byte-identical to the pre-pool path).
  - `LABBY_CODE_MODE_POOL_RECYCLE_AFTER` — executions before recycle (default 100).
  - `LABBY_CODE_MODE_POOL_MAX_OVERFLOW` — max simultaneous ephemeral runners
    (default 64, which is also the maximum).
- **Optional microVM boundary.** `LABBY_CODE_MODE_RUNNER_BACKEND=microsandbox`
  requires absolute `LABBY_CODE_MODE_MICROSANDBOX_EXE` and an already-cached
  `LABBY_CODE_MODE_MICROSANDBOX_IMAGE`. Each process is created as a restricted,
  no-network, 1-CPU/256-MiB microVM and attached with `msb exec --stream`; the
  validated runner executable is its only read-only host mount. `process`
  remains the default and rollback backend.
- **Security invariants persist for the pooled process** because they are set
  once at spawn: `env_clear()`, `process_group(0)`/Job Object, `kill_on_drop`,
  `prctl(PR_SET_DUMPABLE, 0)`. The 80 MiB heap / configured wall-clock / stack limits
  are enforced PER EXECUTION (heap+stack by the fresh runtime; wall-clock by the parent
  `drive_runner` deadline, which kills+evicts on expiry rather than reusing a
  runtime interrupted mid-execution).

When the broker has no `CodeModeHost` (some tests / standalone paths) there is
no pool; it spawns a one-shot runner directly (the handle's `Drop` kills it).

---

## Parent ↔ Runner stdio Protocol

Messages are newline-delimited JSON sent over the child's stdin/stdout. A single
runner process serves **multiple** `Start`→`Done`/`Error` cycles over its
lifetime (warm pool); it parks on the next `Start` read after each and exits only
on stdin EOF.

Messages are tagged by a `"type"` field (serde `tag = "type"`, snake_case), NOT
a `"kind"` field. `protocol.rs` is the source of truth; the shapes below mirror
`CodeModeRunnerInput` / `CodeModeRunnerOutput`.

**Parent → runner (`CodeModeRunnerInput`):**

```jsonc
// Start an execution (the runtime is rebuilt fresh per Start)
{ "type": "start", "code": "<js source>", "proxy": "<generated codemode proxy js>" }

// Reply to a tool_call broker request
{ "type": "tool_result", "seq": <u64>, "result": <json> }

// Reply to a snippet_resolve request with resolved snippet source
{ "type": "snippet_resolved", "seq": <u64>, "code": "<js>", "input": <json> }

// Reply to a tool_call/snippet_resolve with a structured error
{ "type": "tool_error", "seq": <u64>, "contract_version": 1, "kind": "<error kind>", "message": "<string>", "origin": <origin>, "recovery": <advice>, "side_effects": <risk> }

// Reply to a step_begin: execute fn; replay values are reserved for a future host.
// replay=null (or absent) ⇒ execute; replay=<json> ⇒ return that value without running fn.
{ "type": "step_decision", "seq": <u64>, "replay": <json|null> }

// Ack a step_result: the host accepted the value for recording; the runner returns it.
{ "type": "step_recorded", "seq": <u64> }
```

**Runner → parent (`CodeModeRunnerOutput`):**

```jsonc
// full_result is optional and defaults to false. Set it to receive the full MCP result.
{ "type": "tool_call", "seq": <u64>, "id": "<upstream::name>", "params": <json>, "full_result": true }

// Runner wants to write an artifact
{ "type": "artifact_write", "seq": <u64>, "path": "<rel path>", "content": "<string>", "content_type": "<media type>" }

// Runner wants to resolve a snippet by name
{ "type": "snippet_resolve", "seq": <u64>, "name": "<snippet>", "input": <json> }

// Runner entered codemode.step(name, fn): the host decides replay-vs-execute
// BEFORE fn runs. Consumes a seq from the same monotonic spine as tool calls.
{ "type": "step_begin", "seq": <u64>, "name": "<step name>" }

// Runner ran the step fn (decision was execute) and is journaling its result.
// Reuses the step_begin seq — the host records at that journal entry.
{ "type": "step_result", "seq": <u64>, "value": <json> }

// Execution completed
{ "type": "done", "result": { "state": "json"|"undefined", "value": <json> }, "logs": ["..."], "reuse_ready": <bool> }

// Execution error (JS exception or internal runner error)
{ "type": "error", "contract_version": 1, "kind": "<error kind>", "message": "<string>", "origin": <origin>, "recovery": <advice>, "side_effects": <risk> }
```

The child loops after `done`/`error`, but the parent reuses only native-qualified
`done` with no pending host work and evicts after `error`. Missing `reuse_ready`
defaults to false, preserving compatible results without assuming reuse proof.
There is no `shutdown`/`ready` message or execution epoch on the wire.
Do not add fields
to the wire protocol without updating both sides and `protocol.rs`.

`step_recorded` does not prove that persistent storage has flushed. The gateway's
`record_step` hook buffers bounded, redacted rows in memory and flushes them at
the run boundary. Its decision hook always executes; replay variants remain
reserved and do not provide caller pause, confirmation, or resume.

---

## Sandbox Containment Invariants

The following invariants govern runner subprocess security. All rows below are
**implemented** on the live code path — there are no remaining "(planned)"
items.

| Invariant | Current state |
|-----------|--------------|
| No ambient network APIs | Enforced by QuickJS — no `fetch`, no `XMLHttpRequest`, no Node builtins |
| No dynamic import of host modules | Enforced by QuickJS module resolver |
| Process-group guard | Runner transport spawned with `process_group(0)` (Unix) / Job Object (Windows); `kill_on_drop(true)`; `killpg` reaches descendants. Windows Job Object assignment fails runner startup rather than silently degrading, while the sanctioned `labby-winjob` boundary documents the accepted spawn-to-assignment race. A Microsandbox runner also owns a cleanup guard that attempts force-removal of its named microVM on eviction/drop. |
| Env isolation | **Implemented.** Runner transport spawned with `env_clear()` (`pool/runner_handle.rs`, in `PooledRunner::spawn`) — the transport inherits no Labby host environment. Microsandbox receives configuration as validated argv and no host credentials are forwarded; the guest retains only image/runtime defaults. |
| Optional microVM | **Implemented, opt in on Linux.** Restricted Microsandbox guest; no network; immutable cached image only (`--pull never`); 1 CPU; 256 MiB; process-wide admission defaults to 4 guests (hard cap 16); lifecycle tied to the pooled runner. Explicit cleanup is bounded and failures fall back to a bounded worker queue; unconfirmed cleanup fails closed. Labeled stale guests are reconciled at startup and graceful shutdown awaits pool drainage. A 24-hour guest backstop covers ungraceful host death, and live pools proactively recycle before it. Only the validated Labby executable is mounted read-only. MCP authority and secrets remain in the host. |
| `PR_SET_DUMPABLE` | **Implemented.** `runner.rs:22` calls `prctl(PR_SET_DUMPABLE, 0)` as the runner's first act on Linux, blocking `/proc/<pid>/environ` readback. Failure is non-fatal and warns via stderr (drained into the parent's response logs). |
| Per-run cwd isolation | A direct-process runner has a long-lived host `TempDir`; a Microsandbox runner creates its own guest-local `TempDir`. On each `Start`, `runner.rs::reset_execution_jail` attempts to remove the previous jail and enter a fresh subdirectory. Failures are non-fatal and can leave filesystem state behind in the isolated runner directory. This is defense-in-depth, not a hard containment boundary. |
| Artifact path containment | Enforced: `artifacts.rs` rejects any traversal/absolute component up front (`reject_path_traversal`), normalizes `\`→`/`, joins lexically under the per-run artifact store root, then walks the destination's ancestors with `symlink_metadata` (`reject_existing_symlink_ancestors`) to reject any existing symlink in the path. (Lexical + lstat-walk containment — it deliberately does **not** call `std::fs::canonicalize`.) |
| Artifact size cap | Enforced: 8 MiB default (`LABBY_CODE_MODE_ARTIFACT_MAX_MIB`) |
| Tool call budget | Enforced in `runner_drive.rs`: 512 ordinary calls per run by default, configurable up to 2,048 via `LABBY_CODE_MODE_MAX_CALLS_PER_RUN` or the host-installed `max_calls_per_run` fallback. Excess calls reject as `call_budget_exceeded`. Reserved internal calls have a separate ceiling of 32. Explicit and automatic artifact writes share a hard 64 MiB / 256-file per-run payload budget and serialized store-byte admission. Param/step-name caps: [README](README.md#limits-and-platform-requirements). |

**Writing tests that assert on env isolation:** `env_clear()` has landed, so a
test asserting the runner child has a minimal/empty environment reflects real
behavior and need NOT be `#[ignore]` when it can inspect the child hermetically
(e.g. via the runner's own reporting). Do not re-introduce an `#[ignore]` "until
env_clear lands" comment — that state is in the past.

---

## File Responsibilities

| File | Purpose |
|------|---------|
| `runner.rs` | Runner subprocess entry point: the warm-pool loop (read `Start` → fresh runtime → run → `Done`/`Error` → reset + park), per-execution sequence reset + best-effort cwd-jail reset, `PR_SET_DUMPABLE`. |
| `runner/stdio.rs`, `runner/reply_ownership.rs` | Native framed IO and bounded consumed-reply proof; duplicate/unexpected replies or exhausted tracking capacity disqualify process reuse without changing dispatch budgets. |
| `runner_drive.rs` + `runner_drive/` | Parent-side driver: acquires a runner (pool lease or standalone), drives the protocol loop, classifies the outcome (`Completed`/`ExecutionError`/`RunnerUnavailableBeforeActivity`/`RunnerUnhealthy`), retries a pre-protocol pooled-runner exit once on a guaranteed-fresh runner, enforces the wall-clock timeout, and finalizes leases (release vs evict). |
| `pool.rs` | `RunnerPool` + `RunnerLease`: bounded warm pool, free-list slot ownership, recycle-after-K, bounded ephemeral overflow, kill switch. |
| `pool/runner_handle.rs` | `PooledRunner`: one long-lived runner process + its stdin/lines/stderr-drain, process-group/Job-Object guard, spawn (`env_clear`, `process_group`, `kill_on_drop`). |
| `pool/microsandbox.rs` | Opt-in microVM create, `exec --stream` attachment, bounded startup, and force-remove lifecycle guard. |
| `runner_backend.rs` | Fail-closed selection and validation for the direct-process and opt-in Microsandbox runner transports. |
| `pool/admission.rs` | `AdmissionQueue`: turns among callers once every runner is taken. |
| `pool/config.rs` | `PoolConfig`: env-driven pool size / recycle / overflow knobs and the kill switch. |
| `runner_io.rs` | Framed stdio line protocol with the child process. |
| `execute.rs` + `execute/` | `execute()` entry point: build context, inject preamble, call driver, return result. The host extracts widget metadata before unwrapping its tool result; the broker captures the returned `ToolCallOutcome.ui` (last-wins), and `apply_ui_opt_in` surfaces it on the final response while preserving `{ __ui: <result> }` unwrapping compatibility. |
| `host.rs` | Host trait and adapters that let gateway or tests provide tool/snippet/artifact behavior without coupling this crate back to gateway. |
| `broker.rs` | Broker implementation for tool calls, snippet resolution, artifact writes, and per-run UI capture. |
| `preamble.rs` | Injects the `callTool` bridge stub and catalog proxy into the JS environment. |
| `protocol.rs` | Wire types for all parent↔runner messages (serialization-stable). |
| `schema.rs` | JSON Schema helpers for tool description injection. |
| `normalize.rs` | Normalizes caller source before the run. |
| `shape.rs` | Result shape metadata helpers. |
| `truncate.rs` | Output size limiting before returning to caller. |
| `trace.rs` | Execution span helpers (`tracing`). |
| `types.rs` | Shared Code Mode types: tool descriptors, callers, scopes, execution responses, traces, and UI links. |
| `ts_signatures.rs` | **Live** TypeScript signature / `.d.ts` generator called by `types.rs::CatalogDescriptor::tool_with_safety`. NOT legacy shims. |
| `sandbox.rs`, `sandbox/sdk.rs`, `sandbox/recovery.rs` | Reserved disposable workloads, optional SDK execution, and owned-guest cleanup/recovery. Separate from the runner transport. |
| `util.rs` | Error constructors, catalog sizing, and environment and filesystem helpers. |
| `artifacts.rs` | Artifact write handler: path containment check, size cap, atomic write. |
| `snippet.rs`, `snippet/store.rs` | Snippet resolution types and filesystem-backed snippet store. |
| `wrapper.rs` | Wraps caller snippets in the async IIFE harness expected by the runner. |

---

## Rules

- Do not reintroduce Wasmtime/fuel execution paths; the live kind is `"timeout"`.
- Do not add `code_mode_fuel_exhausted` to new match arms; the live kind is `"timeout"`.
- Do not expose host network APIs to the runner child.
- Keep `protocol.rs` as the single serialization-stable wire contract. The
  mcp-ui `{ __ui: <result> }` wrapper is a **host-side return convention**
  detected on the runner's returned `result` — it adds **no** new parent↔runner
  wire fields.
- Keep each file under 500 LOC; split following the existing pattern if a file grows.
- Library driver fixtures use the private `RunnerConfig` test-owned TempDir;
  keep that owner alive through runner cleanup and assert against the same root
  used by `DriveState::for_config`. Never use ambient `LABBY_HOME`/`HOME` for a
  writable or negative artifact fixture, or mutate those globals across tests.

---

## Related Docs

| Need | Reference |
| --- | --- |
| Crate integration and API map | [Crate reference](README.md) |
| Surface documentation and examples | [Code Mode](../../docs/dev/CODE_MODE.md) |
| `"timeout"` and artifact kinds | [Errors](../../docs/dev/ERRORS.md) |
| Gateway trust model and catalog/search wiring | [Gateway instructions](../labby-gateway/src/gateway/AGENTS.md) |
