---
title: Agent error contract
created: 2026-08-04
updated: 2027-01-02
---

# Agent Error Contract

When something goes wrong, Labby tells an agent what happened, whether anything was changed and what to do next. This page fixes the format of that answer.

Status: implemented
Contract version: 1

## Purpose

Labby offers one additive, model-actionable error contract across MCP tools, MCP protocol errors, HTTP/OpenAPI responses, Code Mode JavaScript rejections, and `labby --json` failures. `ToolError` remains the canonical runtime error type; surfaces add identity and preserved evidence when they know more than the dispatcher.

## Required fields

Every agent-facing error object contains:

- `contract_version`
- `kind`
- `message`
- `origin`
- `recovery.action`
- `recovery.same_arguments`
- `recovery.guidance`
- `side_effects`

The `message` must remain useful when a client discards every other field.

## Optional context

Surfaces add relevant identity without leaking request secrets:

- `service`
- `action`
- `tool`
- `upstream`
- `command`
- `prompt`
- `resource`
- `cause`
- `original_kind`
- `evidence`
- `safety`

## Origins

- `validation`: the request was rejected before execution.
- `policy`: authentication, authorization, confirmation, or route policy blocked execution.
- `budget`: a size, rate, quota, or fan-out limit blocked execution.
- `discovery`: the requested action, tool, prompt, resource, or instance was not available.
- `tool_execution`: a completed tool result reported failure.
- `upstream_transport`: no completed upstream result arrived.
- `bridge`: the stdio bridge could not reach the canonical daemon.
- `code_mode`: the Code Mode runtime rejected execution.
- `runtime`: another Labby runtime failure.

## Retry contract

`recovery.same_arguments` describes repeating the exact request, not whether a revised request may be useful.

- `safe`: an exact retry is expected to be safe.
- `conditional`: retry only after the stated condition clears and side effects are checked.
- `discouraged`: inspect or revise before retrying.
- `never`: the request must change or external state must be repaired first.

`side_effects` is conservative. `possible` or `unknown` means the caller must check whether work committed before repeating a mutating operation. Response-size limits and execution budgets can be reached after earlier work completed; a `budget` origin does not imply that nothing ran. A producer that knows the action was not sent says `none_expected`, whatever the kind: the CLI does so when its probe of the Labby server fails. Agents must inspect operation status and the run trace, then resume only unfinished work.

For oversized responses, use supported pagination, ranges, or field selection. A size error does not guarantee omitted bytes were retained: use a resource or artifact reference only when one was actually returned. For `invalid_cursor`, restart the same listing without its cursor, preserve filters and scope, and deduplicate previously processed items.

State-specific recovery keeps the original stable kind. OAuth state errors require a fresh authenticated flow; issuer/resource mismatches and unsupported PKCE methods require correcting the server or configuration without weakening validation. Stale enrichment suggestions and merge conflicts require regenerating against current state. Missing workspace configuration identifies `workspace.root`; `access_setup_required` means the durable access store is not set up, so nothing ran and retrying cannot help until the operator of the Labby server completes owner setup (browser owner setup in the web UI for installs with any OAuth provider; `labby setup --role server` on the server host followed by a restart of the serving process for bearer-token-only installs; `labby auth bootstrap consume` or `cleanup` when an owner bootstrap is pending); startup-mounted route conflicts require a coordinated service restart after inspecting staged configuration. `authority_changed` is a `policy` origin with `side_effects: possible`: the Agent session or Task attempt was fenced after it may have reached its provider, so the caller confirms current authority and inspects partial work before starting a new run rather than resuming the fenced one.

## Surface rules

### MCP tool results

Labby returns the same envelope in both text content and `structuredContent` for its own failures. Direct upstream `isError: true` results keep `content`, `structuredContent` and `_meta` exactly as the upstream sent them; Labby only attaches the contract under `_meta["ai.dinglebear.labby/error"]`. An upstream JSON-RPC error is returned as the same JSON-RPC error (code, message and data), not wrapped in an `isError` result; see `docs/dev/ERRORS.md` ("Proxied Upstream Errors").

A completed `isError: true` result never poisons upstream connection health.

### MCP protocol errors

Labby's own prompt, resource, and bridge errors keep the appropriate JSON-RPC error code and place this contract in `ErrorData.data`. An upstream's own JSON-RPC error passes through with its code, message and data; resource not-found uses `-32602` for 2026-07-28 sessions and `-32002` for legacy sessions.

### HTTP and OpenAPI

Non-2xx API responses serialize the canonical `ToolError` contract. The generated OpenAPI specification documents `AgentErrorResponse` and the meaningful 400, 401, 403, 409, 413, 422, 429, 500, 502, 503, and 504 classes.

### CLI JSON

When `--json` is active, failures are written to stderr as:

```json
{
  "ok": false,
  "command": "server auth status",
  "error": {
    "contract_version": 1,
    "kind": "oauth_needs_reauth",
    "message": "...",
    "origin": "policy",
    "recovery": {
      "action": "reauthenticate",
      "same_arguments": "never",
      "guidance": "..."
    },
    "side_effects": "none_expected"
  }
}
```

The process exit code remains nonzero.

### Code Mode

Code Mode extends this contract with sanitized MCP evidence and tool safety hints. Caught and uncaught JavaScript failures show the same object.

## Compatibility

Version 1 permits additive fields. Consumers must ignore fields they do not understand. A semantic change to a required field requires a new contract version.

## Source of truth

- Shared Rust metadata: `crates/labby-runtime/src/agent_error.rs`
- Canonical runtime error serialization: `crates/labby-runtime/src/error.rs`
- MCP upstream analyzer: `crates/labby-gateway/src/upstream/tool_error.rs`
- MCP protocol constructors: `crates/labby/src/mcp/agent_error.rs`
- JSON Schema: `docs/contracts/schemas/agent-error.schema.json`
