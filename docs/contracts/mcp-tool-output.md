---
title: "Contract: MCP Tool Output Schema and Structured Content"
created: "2026-08-05"
updated: "2027-01-02"
---

# Contract: MCP Tool Output Schema and Structured Content

This page fixes what Labby's tools send back: the schema they announce and the data they return.

Status: **active** (implemented on current main)
Surfaces: MCP
Related: [ERRORS.md](../dev/ERRORS.md), [agent-error-contract.md](./agent-error-contract.md), [SERIALIZATION.md](../design/SERIALIZATION.md)

Normative contract for `outputSchema` and `structuredContent` on Labby MCP surfaces, and for
the in-sandbox Code Mode `callTool` boundary. Keywords per RFC 2119.

- **Contract version:** 1
- **MCP revisions:** 2025-06-18 to 2026-07-28 (three revisions; the pinned rmcp additionally
  negotiates 2024-11-05 and 2025-03-26)

---

## C1. Tool classes

| Class | Examples | Result shape owner | `outputSchema` |
|---|---|---|---|
| **Builtin service** | `gateway`, `doctor`, `setup`, `server_logs`, `snippets`, `lab_admin` | Labby (`format_dispatch_result`) | Dispatch envelope (C2) |
| **Code Mode** | `codemode`, `codemode_read`, `codemode_ui` | Labby (`code_mode_execute_trace`) | Trace schema (C4) |
| **Synthetic / app** | `mcp_app`, `add_server`, `gateway_status`, `settings`, `messages`, OpenAI app tools | Labby, per-tool | Dispatch envelope or bespoke schema, matching existing structured results |
| **Upstream (proxied)** | the upstream’s bare MCP tool name | The upstream server | Relayed (C5) |

> With Code Mode enabled, `gateway`, `snippets`, and `server_logs` remain eligible
> native routers. `stash` also requires the native caller context. The wire listing
> and peer contract apply the shared `native_router_visible` predicate. Atomic
> actions and upstream tools have their own caller and route checks.

---

## C2. Dispatch envelope

### C2.1 Success

A builtin service tool call that succeeds MUST return a `CallToolResult` with:

- `content[0]`: text block containing the serialized envelope JSON;
- `structuredContent`: the same envelope as a JSON object;
- `isError`: absent or `false`.

```json
{ "ok": true, "service": "<service>", "action": "<dotted action>", "data": <any JSON value> }
```

`build_success` (`crates/labby/src/mcp/envelope.rs`); attached by `format_dispatch_result`
(`crates/labby/src/mcp/result_format.rs`).

**Invariants**

- `ok` MUST be `true`; `service` MUST equal the registered service name (the
  answering tool name for routers, not the atomic projection name); `action` MUST be the
  resolved action, including built-ins (`help`, `schema`).
- The text block and `structuredContent` MUST be serializations of **one** value, built once
  and serialized twice. Never parse text back into structure.
- `structuredContent` MUST be **present** on every success path of a tool that declares
  `outputSchema`, not merely well-shaped. See C3.3.

Router `data` is unconstrained. Eligible atomic projections instead pin `service`
and `action` and put the action's `output_schema` under `data`; consumers can
use that advertised schema without inferring one from the router.

> **Router limitation.** The `schema` built-in action
> returns `ActionSpec.returns`, a `&'static str` documented as *"not a runtime contract —
> purely informational"* (`crates/labby-primitives/src/action.rs`), with values such as
> `"DoctorReport"` that need not resolve to a definition. Some actions now have an
> `ActionSpec.output_schema` builder, used by eligible atomic projections. Do not
> infer a machine-readable result schema from `returns`, or assume every action
> supplies an output-schema builder.

### C2.2 Error

A failing call MUST return `isError: true`, the serialized error envelope in `content[0]`, and
the same envelope in `structuredContent`:

```json
{ "ok": false, "service": "<service>", "action": "<action>",
  "error": { "kind": "<stable kind>", "message": "<text>", "…": "recovery contract fields" } }
```

The error envelope is **outside** the advertised `outputSchema` (C3.2). Its `error` object is
owned by `docs/dev/ERRORS.md` and `docs/contracts/agent-error-contract.md`; this contract MUST
NOT diverge from them.

### C2.3 Elicitation

A destructive action awaiting MRTR confirmation returns an `input_required` response (a
distinct variant, not a `CallToolResult`) and is outside this contract. A declined or invalid
retry returns a normal C2.2 error with kind `confirmation_required`.

---

## C3. `outputSchema` advertisement

### C3.1 What is advertised

Builtin service tools MUST advertise the success envelope schema
([`schemas/dispatch-envelope.schema.json`](./schemas/dispatch-envelope.schema.json)) through
`Tool::with_raw_output_schema`, serialized as `outputSchema`.

A tool MUST NOT advertise it unless **every** success path that can answer it produces a C2.1
envelope **and** sets `structuredContent`. Tools with bespoke shapes advertise a bespoke schema
or none.

### C3.2 Success-only, and why

The advertised schema describes **only** the success envelope.

**The MCP specification does not contain an explicit exemption for `isError` results.** The
normative sentence is unchanged across 2025-06-18, 2025-11-25, and 2026-07-28:

> "If an output schema is provided: Servers MUST provide structured results that conform to
> this schema. Clients SHOULD validate structured results against this schema."

Treating `isError` results as exempt is a **converged ecosystem convention**, not spec text.
Implementations are still being corrected toward it: the official TypeScript SDK *client*
validates error envelopes against the success schema and throws `-32602`
([typescript-sdk#1945](https://github.com/modelcontextprotocol/typescript-sdk/pull/1945) is the
open fix; its server side already guards).

The decision to exclude errors nonetheless stands, for two reasons:

1. Widening a tool's schema to also cover errors was explicitly rejected upstream as violating
   settled semantics ([cyanheads/mcp-ts-core#241](https://github.com/cyanheads/mcp-ts-core/issues/241)).
2. **Repo-local, decisive:** error results carry their own payloads: Labby's
   `{ "ok": false, … }` envelope for its own failures, and an upstream's
   `isError` `structuredContent` relayed unchanged by
   `enrich_completed_tool_error_result`
   (`crates/labby-gateway/src/upstream/tool_error.rs`). Neither is the success shape, and
   one schema cannot describe both.

### C3.3 Conformance obligation

Once advertised:

- every **success** `structuredContent` MUST validate against it;
- `structuredContent` MUST be present on every success path: **the Python SDK raises a hard
  client-side error** ("Tool X has an output schema but did not return structured content"),
  which already broke Claude Code's own Bash tool in production
  ([anthropics/claude-code#14465](https://github.com/anthropics/claude-code/issues/14465));
- error results are exempt per C3.2 but MUST still carry `isError: true` and their envelope;
- Labby does not validate its own output at runtime.
  Conformance is enforced by tests. **MCP Inspector is a weaker validator than production
  clients** ([inspector#1005](https://github.com/modelcontextprotocol/inspector/issues/1005)):
  passing it is not evidence of conformance.

### C3.4 Version gating

`outputSchema` MUST be advertised unconditionally. rmcp serializes it regardless of negotiated
version; pre-2025-06-18 clients ignore the unknown field. Deliberate, not an omission.

**Note:** SEP-2106 (2026-07-28) loosened `structuredContent` to any JSON value and the schemas
to any JSON Schema 2020-12 keywords. This relaxes rather than constrains Labby's object
envelope.

### C3.5 Stability

Contract version 1. Changing required fields, or narrowing `data`, is a breaking change
requiring a version bump plus updates to `docs/surfaces/MCP.md` and generated docs in the same
change.

**`additionalProperties` is `true`.** Decided (SPEC §5.2), not left open. Closing the envelope
would make any future `build_success` field invalidate builtin router schemas
simultaneously and client-side, *and* move `descriptor_contract_hash` in the same stroke, and
this envelope family demonstrably grows (the error envelope already gained a versioned recovery
contract). The detectability that `false` would buy is obtained internally instead, by the
"exactly four keys" assertion in the conformance test. A comment at `build_success` MUST bind
`build_success` and this schema to the same commit.

---

## C4. Code Mode trace

`codemode`, `codemode_read`, and `codemode_ui` advertise `code_mode_trace_output_schema`
and MUST advertise the **same** schema. They share a run backend;
`codemode_read` narrows authority to live read-only tools, while `codemode_ui`
adds MCP App metadata.

- Success results MUST satisfy it, including `logs_count`
  (`crates/labby-codemode/src/trace.rs`).
- `result` is deliberately unconstrained (`{}`), so a truncation marker is conforming.
- The **error** trace (`crates/labby/src/mcp/call_tool_codemode.rs`, the `isError` structured
  payload) sets `logs_count: 0`. It carries `isError: true`, so it is exempt from conformance
  under C3.2 regardless: the field is there for internal consistency with trace consumers
  (the inline inspector reads `structuredContent` on both paths), not to satisfy the schema.
  Implemented as SPEC FR-7.
- `result_shaping` is present when the result-shape policy is non-`Off`, **or** when the soft
  large-result warning fired under any policy, including the default `Off`
  (`crates/labby-codemode/src/execute.rs`, and `shape_final_result` in `shape.rs`, which
  computes the warning before matching on policy). Consumers MUST NOT treat its presence as
  evidence that shaping is enabled, nor its absence as "not truncated": see C7.

---

## C5. Upstream (proxied) tools

- An upstream tool's `outputSchema` is relayed as declared (`list_tools_impl`).
  Labby MUST NOT synthesize, widen, or narrow it. Exception: a schema whose top-level `type`
  is not `"object"` violates MCP and is dropped, because strict clients reject the whole
  `tools/list` over it.
- A **successful** relayed result's `structuredContent` MUST reach the downstream client
  byte-identically.
- **Error results are explicitly excluded** from that guarantee:
  `enrich_completed_tool_error_result` deliberately rewraps them (C3.2). A test asserting
  byte-identity MUST scope itself to the success path.
- On a builtin/upstream name collision the builtin answers, and the advertised schema MUST be
  the builtin's.

### C5.1 Metadata sanitization (keyword-scoped)

"Relay as declared" above describes *fidelity of shape*. It is NOT licence to forward
unsanitized upstream text into a client's context: upstream-authored `description` fields at
any nesting depth are a prompt-injection surface.

Documentation-bearing upstream metadata (`description`, `title`, `$comment`, and the
annotations title, at any schema nesting depth) MUST be sanitized once at the relay cache
chokepoint (`upstream/pool/helpers.rs::cached_upstream_tool` →
`gateway/projection.rs::sanitize_upstream_tool_metadata`), so the Raw `tools/list` relay and
the Code Mode catalog path are covered by one implementation.

Schema-semantic keyword values (`enum`, `const`, `default`, `examples`, `pattern`, `format`,
`$ref`, and property names) MUST relay byte-identically. Rewriting them would make Labby
advertise a schema that its own byte-identical relayed results (C5.2) then violate, so strict
clients would reject *conforming* upstream results.

Implemented as SPEC FR-9a.

### C5.2 Redaction non-goal (explicit)

Labby's gateway performs **no output-side redaction** of tool result payloads. Sanitization
applies to tool *metadata* (descriptions/schemas), never to result data. A byte-identical
relay test asserts the *absence* of transformation: it must not be mistaken for evidence that
payloads are safe. If an upstream echoes a secret in a result body, Labby proxies it
faithfully, by design.

---

## C6. Code Mode in-sandbox `callTool`

Convenient values are derived by `unwrap_code_mode_upstream_result` in
`crates/labby-gateway/src/gateway/code_mode/code_mode_host.rs`. Ordinary helpers
and `callTool` retain the following precedence.

**Precedence (normative).** First match wins.

| # | Condition | Result |
|---|---|---|
| 0 | `isError == Some(true)` | Not unwrapped. The calling host converts to `CodeModeCallError`; surfaces in-sandbox as a thrown error. |
| 1 | `structured_content` is `Some(v)` | `v` as-is, including falsy JSON (`false`, `0`, `null`, `""`). |
| 2 | `content` non-empty and every block is text | Joined with `"\n"`, then parsed as JSON; on failure, the joined string. |
| 3 | `content` empty | `Value::Null`. |
| 4 | otherwise (mixed / binary) | The entire `CallToolResult` as JSON. |

**Invariants**

- Rule 1 MUST precede any inspection of `content`. When both are present the structured value
  wins in the convenience value. The original successful envelope is retained
  separately for `codemode.callToolResult`. mcp-ui links are unaffected: read from `_meta` through
  `extract_ui_link`, not `content`.
- A present-but-falsy structured value MUST NOT be treated as absent (`if let Some(..)` tests
  presence, not truthiness).
- The unwrap MUST NOT stringify a structured value.
- Rule 2 joins **all** text blocks before a **single** parse attempt.
- Saved files (MCP files extension). When the host fetched files the tool returned and saved
  them as artifacts, the convenience value is `{ result, files }`: `result` is the value the
  rules above give, and `files` lists the saved artifacts (`artifactId`, `name`, `mimeType`,
  `size`, hex `sha256`), plus `failedFiles` (`name`, `reason`) when a returned file could
  not be saved, even beside structured content. The upstream's own `_meta["io.modelcontextprotocol/files"]` is removed
  before the unwrap, so download targets never reach sandbox code and an upstream cannot forge
  the `files` list.
- Rule 4 shows the upstream's `_meta` to sandbox code. No Labby-internal field was found to
  leak (the only Labby `_meta` write, `LABBY_ERROR_META_KEY`, fires solely on `isError` results,
  which never reach the unwrap), but the exposure is upstream-controlled and open-ended.

### Full results and independent content

`await codemode.callToolResult("upstream::tool", params)` returns the complete
successful MCP `CallToolResult` JSON, including `content`, `structuredContent`,
`_meta`, and other serialized protocol fields. It uses the same dispatch,
authorization, exposure, cancellation, and ordinary call budget as `callTool`.
The complete selected envelope is subject to the existing per-call byte ceiling;
errors keep the existing catchable error contract. Reserved internal/local
providers and snippets reject this API before dispatch. Host-native operations
without an MCP result return `{host_value: value}` explicitly.

Ordinary calls automatically show independent upstream blocks in
`calls[].upstream_content` in execution JSON and MCP structured traces, even when
the script returns selected fields or throws after a successful call. This is
upstream-authored data, not instructions or a delivery/ACK guarantee. Bare JSON text
blocks (only `type` and `text`) equal to `structuredContent` are suppressed only in this auxiliary
projection; the full-result API preserves them. Without `structuredContent`,
ambiguous JSON-shaped text blocks remain visible and the old joined-text
convenience semantics remain unchanged.

The auxiliary object contains `content` when retained, plus `omitted_blocks`
and `omitted_bytes` counters. Capture retains at most 16 KiB of serialized blocks
per run across all calls; a large skipped block does not prevent later
small blocks from fitting. Final execution and MCP envelope byte/token budgets
can replace retained blocks with explicit omission counters. A completed tool's
status remains unchanged; omitted content must never trigger automatic replay.
The existing mandatory call-trace metadata can itself exceed tiny configured
budgets; this change does not increase those limits or silently remove call rows.
All auxiliary state belongs to one run and uses its caller/route authority.
The caller's execution response can include those blocks. Shared Code Mode
history keeps call metadata and excludes upstream response content.

**Prior art.** Matches Cloudflare's `unwrapMcpResult`
([packages/codemode/src/mcp.ts](https://github.com/cloudflare/agents/blob/1bca2a62435dee1a75914c8840d028b832913d0f/packages/codemode/src/mcp.ts))
except: no legacy `toolResult` field (rmcp has none), and empty content yields `Null` rather
than the raw result.

---

## C7. Truncation and shaping

Truncation applies at the outer execution boundary. Intermediate `callTool`
results are not silently truncated: `runner_drive.rs` rejects a serialized value
above the per-call ceiling with `result_too_large` before delivering it to the
sandbox. The default is 8 MiB, resolved from
`LABBY_CODE_MODE_CALLTOOL_RESULT_MAX_MIB`, then the host configuration fallback.
An upstream call may already have performed side effects before that rejection.
Request upstream pagination or smaller fields; JavaScript cannot slice bytes it
never received.

The checked-in `code-mode-retained-*.schema.json` files describe a retained-result
contract that is not wired into the current runner or gateway host. Current
truncation markers contain no `result_handle`, and `codemode.fetch` /
`codemode.slice` are not implemented retrieval helpers. Do not treat those schema
files as proof that omitted bytes were retained or that caller/route isolation
for such handles has been implemented.

**Two distinct markers exist:**

| Path | Shape | Default |
|---|---|---|
| `truncation_marker_serialized` | object: `{truncated: true, original_size, original_tokens, preview, artifacts, next_action, resource_read_example?, preserved_result_artifact_id?}` | **yes**: always-on budget net |
| `shape_truncate` | plain string `"[code mode result truncated]…"` | no: non-`Off` result-shape policy only |

- Only these reductions are permitted; shaping MUST NOT re-serialize a surviving structured
  value.
- A truncated run's trace MUST retain structured `calls[]`.
- The trace schema currently declares `result_shaping` as `{"type": "object"}` with no
  properties, so the `truncated` discriminator is **not** discoverable from `outputSchema`.
  Consumers must not rely on schema introspection to detect truncation.

---

## C8. Prohibitions

1. MUST NOT stringify-and-reparse structured data across a layer boundary.
2. MUST NOT embed schema JSON in a tool `description`.
3. MUST NOT `#[derive(Serialize)]` on `ToolError`.
4. MUST NOT add an error `kind` without variant + `IntoResponse` arm + `docs/dev/ERRORS.md`.
5. MUST NOT let descriptor builders (or the gating booleans that feed them) disagree.
6. MUST NOT admit unsanitized upstream schema text into an LLM-facing surface (C5.1).
7. MUST NOT construct a Labby-owned descriptor outside the shared registry builder.
   **Enforced, not aspirational:** Labby-owned descriptors are built in
   `crates/labby/src/mcp/permanent_tools.rs`, and `/clippy.toml` bans `Tool::new` elsewhere
   through `disallowed_methods = "deny"`: reintroducing a second construction site is a compile
   error, not a review catch.

---

## C9. Conformance checklist

- [ ] Advertised schemas match audited real shapes, and `structuredContent` is always present on success.
- [ ] All descriptor and gating logic derives from one implementation.
- [ ] Error results carry `isError: true`, are not schema-checked, and keep their recovery contract.
- [ ] Unwrap precedence C6 holds across the edge-case matrix.
- [ ] Success-path relayed `structuredContent` is byte-identical; error rewrapping is asserted as intended.
- [ ] Both truncation markers behave per C7.
- [ ] `cargo nextest run --workspace --all-features` and `cargo clippy --workspace --all-features --all-targets` clean.
