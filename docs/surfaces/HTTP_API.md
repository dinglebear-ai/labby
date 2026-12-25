---
title: "HTTP API Surface"
created: "2026-08-27"
updated: "2026-12-25"
---

# HTTP API

The generated route inventory is in [`../generated/api-routes.md`](../generated/api-routes.md). This document records hand-authored transport contracts that are not evident from the route list.

## Action requests

Service action routes accept `{"action": "service.action", "params": {}}`.
`params` is a JSON object and can be left out or `null`. Any other type returns
HTTP 422 with `kind: "invalid_param"` and `param: "params"` before the action
runs.

## Palette capability routes

Authenticated callers browse compact entries through `GET /v1/palette/catalog` or explicit `GET /v1/palette/search?q=...&limit=...`. Search rows contain a `contractHash` but omit schemas.

Search queries in the full `labby:<service>::<action>` or `mcp:<upstream>::<tool>`
form select that exact caller-visible entry from the published snapshot. They do
not connect upstreams or inspect unrelated tool catalogs, and missing or hidden
entries return an empty result. Full IDs are case-sensitive, including the
`labby:` / `mcp:` prefix: differently cased full IDs return an empty result, not
a fuzzy match. Other queries retain case-insensitive fuzzy search behavior.

`GET /v1/palette/descriptor?id=mcp:<upstream>::<tool>` returns the caller-visible live MCP capability contract: identity, bounded description, input/output schemas, the four typed MCP annotation hints, authoritative destructive classification, catalog revision, and SHA-256 contract hash. It accepts MCP IDs only. Schemas are limited to 64 KiB and depth 64; the full descriptor is limited to 160 KiB. Unsupported descriptors fail with `descriptor_unsupported` rather than silently omitting a schema.

`POST /v1/palette/execute` requires `expectedContractHash`. Labby re-resolves and checks the exact subject-bound peer before validation and dispatch. Contract drift returns HTTP 409 with `contract_changed` and no expected side effects. Successful responses include a redacted receipt containing only request ID, tool ID, authoritative hash, catalog revision, and truncation state.

OAuth callers require `mcp:read` to browse. Execution requires `mcp:write` and an exact `gateway:<upstream>` grant. `gateway:*` is not accepted. `lab:admin` remains an operator shortcut. Non-admin callers cannot execute destructive tools or Labby administrative actions.

## Agent notice publication

Gateway builds expose `POST /v1/notifications/agent` for an authenticated operator
or trusted integration with `lab:admin`. The existing V1 middleware enforces
caller authorization, master-route restriction, and CSRF for
browser sessions. The JSON body supplies the consumer's opaque `inbox_id`,
`source`, `level`, `message`, `dedupe_key`, and optional `ttl_seconds`; it cannot
supply producer authority. An inbox address alone grants no publication access.

The endpoint returns the notice `id` and `duplicate` flag. Publication is
idempotent for the same producer, inbox, key, and payload until expiry; changing
the payload with that key produces a conflict. Notices are delivered through
subsequent eligible Code Mode results and remain retryable until acknowledged or
expired. This endpoint does not send a push notification or wake an assistant.
The existing `GET /v1/notifications` operator feed remains separate.

See [Agent Notifications](../dev/AGENT_NOTIFICATIONS.md) for quotas, typed failure
handling, storage recovery, and consumer isolation. The
[canonical Code Mode reference](../../plugins/labby/.apm/skills/using-codemode/references/code-mode.md#response-notification-contract)
contains publication and acknowledgment examples.
