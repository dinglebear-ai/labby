---
title: "HTTP API Surface"
created: "2026-08-27"
updated: "2027-01-02"
---

# HTTP API

Programs and the web console talk to Labby over HTTP. This page explains what the list of addresses alone doesn't tell you.

The generated route inventory is in [`../generated/api-routes.md`](../generated/api-routes.md). This document records hand-authored transport contracts that are not evident from the route list.

## Web console response headers

These headers apply to the web console, whether it is embedded or served from
`LABBY_WEB_ASSETS_DIR`, and to the standalone `/apps`, `/apps/server-logs` and
`/dev/mockup` pages:

| Response | Header | Effect |
| --- | --- | --- |
| Every HTML page | `Content-Security-Policy: frame-ancestors 'none'; object-src 'none'` | No page, on the same origin or another, can show the console in a frame. The page cannot load `<object>` or `<embed>` content. |
| Every page and asset | `X-Content-Type-Options: nosniff` | A browser uses the declared content type and does not guess another. |

The policy sets no limit on scripts, styles, images, fonts, connections, frames,
forms or the `<base>` element. The static export starts from inline scripts that
differ on every page, and `srcdoc` and `blob:` frames inherit the policy of the
page that opens them: a script limit on the console page would also stop the
inline scripts of an MCP App shown in the Code Mode inspector. Such a frame
inherits the `object-src` limit; `frame-ancestors` does not apply to it. Console
pages declare the `no-referrer` policy in their own markup.

A reverse proxy can add a stricter policy. Browsers enforce every policy they receive, so a proxy cannot loosen this one by
adding another; it would have to replace the header.

## API reference page

`GET /v1/docs` shows the spec that `GET /v1/openapi.json` returns as one page for
reading: every operation, parameter, response and schema. The page is generated
by the running binary. It has no script and loads nothing, from this server or
any other, and its `Content-Security-Policy` (`default-src 'none'`) refuses
both. To send requests from an API client, import `/v1/openapi.json` into it.

## Action discovery

`GET /v1/catalog` lists every enabled service with its actions, and
`GET /v1/{service}/actions` lists the actions of one. An action that only this
API runs carries `"http_only": true`: MCP and the CLI do not list it. The ones
that exist are steps of the setup pages (`clients.session.*`, `readiness.*`, and
`mcp.verification.*` of `setup`). They act for the signed-in person, and the web
console's command palette leaves them out.

## Action requests

Service action routes accept `{"action": "service.action", "params": {}}`.
`params` is a JSON object and can be left out or `null`. Any other type returns
HTTP 422 with `kind: "invalid_param"` and `param: "params"` before the action
runs.

## Addresses without a console page

The console is mounted as the final fallback of the listener, so it also
receives requests for API and protocol routes that do not exist. The host keeps
an exact list of console page addresses (`WEB_PAGES` in
`crates/labby/src/api/web.rs`, including each page under `/settings/`); a page
that is added, moved or removed changes that list, and a test compares the two.
Any other address that is not a file of the export answers `404 Not Found`:

| Request | Body |
| --- | --- |
| `GET` or `HEAD` whose `Accept` names `text/html`, as a browser opening a page sends | The console's not-found page (`404.html` of the export) with a link to Home, the headers above and `Cache-Control: no-store` |
| Any other request, including `Accept: */*` | Empty |

Both kinds of answer to `GET` and `HEAD` carry `Vary: Accept`. An `Accept` with
`text/html;q=0` does not count as naming it. Clients must decide on the status,
not on the body. An export without `404.html` answers with an empty body in both
cases.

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

OAuth callers require `mcp:read` to browse. Execution requires `mcp:write` and an exact `gateway:<upstream>` grant. `gateway:*` is not accepted. `lab:admin` remains a shortcut for the person who runs Labby. Non-admin callers cannot run destructive tools or Labby administrative actions.

`labby:` entries for the `gateway`, `snippets` and `artifacts` services run through the same handler as `/v1/<service>`, so the palette applies that service's caller policy, including the `x-labby-team-id` selection for gateway Loadouts and protected routes.

## Agent notice publication

Gateway builds offer `POST /v1/notifications/agent` for an authenticated admin
or trusted integration with `lab:admin`. The existing V1 middleware enforces
caller authorization, master-route restriction, and CSRF for
browser sessions. The JSON body supplies the consumer's opaque `inbox_id`,
`source`, `level`, `message`, `dedupe_key`, and optional `ttl_seconds`; it cannot
supply producer authority. An inbox address alone grants no publication access.

The endpoint returns the notice `id` and `duplicate` flag. Publication is
idempotent for the same producer, inbox, key, and payload until expiry; changing
the payload with that key produces a conflict. Notices are delivered through
later eligible Code Mode results and remain retryable until acknowledged or
expired. This endpoint does not send a push notification or wake an assistant.
The existing `GET /v1/notifications` admin feed remains separate.

See [Agent Notifications](../dev/AGENT_NOTIFICATIONS.md) for quotas, typed failure
handling, storage recovery, and consumer isolation. The
[canonical Code Mode reference](../../plugins/labby/.apm/skills/using-codemode/references/code-mode.md#response-notification-contract)
contains publication and acknowledgment examples.
