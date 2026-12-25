---
title: "Serialization"
created: "2026-07-30"
updated: "2026-12-25"
---

# Serialization

This document is the serialization contract for Labby-owned product actions.
Native upstream MCP responses retain their upstream protocol shapes; they are
not universally wrapped in the product dispatch envelope below.

It defines:

- which layer owns wire types and presentation
- the stable envelope shapes for MCP and HTTP
- output-format responsibilities
- naming and serde expectations

Error envelopes additionally carry the versioned agent recovery contract
(`contract_version`, `origin`, `recovery`, `side_effects`). Its normative
definition and published JSON Schemas live in
[../contracts/agent-error-contract.md](../contracts/agent-error-contract.md)
and [../contracts/code-mode-tool-errors.md](../contracts/code-mode-tool-errors.md);
the kind vocabulary stays owned by [../dev/ERRORS.md](../dev/ERRORS.md).

## Goal

Serialization rules should keep the project consistent across:

- upstream API request and response bodies
- MCP tool input and output
- API input and output
- CLI human and machine output

The main boundary is simple:

- `labby-apis` owns SDK contracts for core, setup, doctor, and artifact control;
  extracted runtime crates own their respective transport and domain models
- `labby` owns product-surface envelopes and presentation formats

## Ownership

### `labby-apis`

`labby-apis` owns:

- request and response structs for its supported SDK contracts
- serde derives and field mappings for those contracts
- typed SDK data returned to the binary

`labby-apis` does not own:

- table rendering
- CLI presentation wrappers
- MCP envelope construction
- HTTP error envelope construction

### `labby`

`labby` owns:

- MCP success and error envelopes
- HTTP request/response envelope shaping for the product API
- CLI human and JSON output behavior

## SDK Type Rules

For SDK types in `labby-apis`:

- use `serde` derives on wire-facing types
- model the upstream API as faithfully as practical
- keep presentation concerns out of SDK structs
- prefer explicit field mappings when upstream naming is non-idiomatic

If naming transformations are needed, use serde attributes intentionally rather than relying on hidden conventions.

## Surface Envelope Rules

### MCP Success Envelope

Canonical success shape:

```json
{
  "ok": true,
  "service": "gateway",
  "action": "gateway.list",
  "data": []
}
```

Rules:

- `ok`, `service`, `action`, and `data` are required
- optional `meta` may be added when needed
- the envelope should remain stable across services

### MCP Error Envelope

Abbreviated error shape (the required versioned recovery fields are omitted
here; use the linked agent-error contract for the complete wire schema):

```json
{
  "ok": false,
  "service": "gateway",
  "action": "gateway.get",
  "error": {
    "kind": "invalid_param",
    "message": "invalid gateway params: missing field `name`"
  }
}
```

The error payload follows [ERRORS.md](../dev/ERRORS.md).

### HTTP Product API

HTTP handlers should mirror the MCP dispatch input model:

- one action-based request shape
- one structured JSON error shape
- shared semantic behavior across transports

MCP wraps successful action data in the MCP success envelope. HTTP action
routes return the action data directly on success and use the shared structured
error shape on failure. When HTTP and MCP both expose the same action surface,
they should not drift in input fields or error semantics.

## CLI Output Rules

The CLI supports:

- human-readable terminal rendering
- JSON

Rules:

- human-readable rendering is built in `labby`, not shared SDK types
- machine-readable output serializes the underlying SDK data or surface envelope shape
- `labby-apis` types must remain presentation-free

If a command needs special display rows, define them in `labby`, not in a shared SDK crate.

## Naming Rules

Field naming should be explicit.

Rules:

- use serde attributes when upstream APIs require a specific field name or case
- do not rely on accidental naming matches when the upstream contract is unstable or unclear
- keep external wire names and internal Rust names distinct when that improves clarity

For product-surface envelopes, keep the established field names stable:

- `ok`
- `service`
- `action`
- `data`
- `error`
- `kind`
- `message`

## Null And Optional Data

Rules:

- use `Option<T>` when the upstream field is genuinely optional
- do not serialize placeholder empty strings or sentinel values to fake optionality
- treat missing and null according to the upstream contract rather than preference

## Product Input Shapes

For service-router MCP tools and HTTP action dispatch:

- `action` is the stable operation selector
- `params` is the action-specific object; absent and `null` mean no params, and
  any other type is refused with `invalid_param`

Atomic MCP projections instead expose the selected action's parameter schema
directly. Both forms derive from shared action metadata and reach the same
dispatcher; atomic callers do not send an extra `action`/`params` wrapper.

Do not invent service-specific top-level request shapes that bypass the shared dispatcher model.

## Redaction And Safety

Serialization must respect the security rules:

- do not serialize secrets into logs
- do not serialize secret env values into prompts or doctor output
- do not accidentally expose auth headers, cookies, or tokens in debug output

Observability-specific logging rules live in [OBSERVABILITY.md](../dev/OBSERVABILITY.md).

## Verification Requirements

At minimum, verify:

1. upstream request/response types deserialize and serialize correctly
2. MCP success and error envelopes match the documented shape
3. HTTP JSON error shape matches the documented shape
4. CLI JSON output serializes the intended data rather than presentation wrappers unless that wrapper is the contract

## Related Docs

- [ERRORS.md](../dev/ERRORS.md)
- [OBSERVABILITY.md](../dev/OBSERVABILITY.md)
- [MCP.md](../surfaces/MCP.md)
- [CLI.md](../surfaces/CLI.md)
- [CONVENTIONS.md](../CONVENTIONS.md)
