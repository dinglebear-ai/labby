---
title: "RMCP"
created: "2026-07-30"
updated: "2027-01-02"
---

# RMCP

`rmcp` is the official Rust library for MCP. This page says which parts of it Labby uses, and the rules for code that uses it.

This document defines the integration contract between Labby and the official Rust Model Context Protocol SDK, `rmcp`.

It is the source of truth for:

- which `rmcp` features Labby relies on
- how Labby structures its MCP server around `rmcp`
- which RMCP capabilities Labby offers
- where auth, transport, schema, and handler ownership live
- what patterns are allowed or disallowed when adding RMCP-related code

This document is normative for future work even where the codebase is still converging.

The reproducible production rmcp Git revision, pinned upstream rmcp `3.7.0`
conformance fixture, and MCP `2026-07-28` validation matrix are
documented in [MCP_CONFORMANCE.md](./MCP_CONFORMANCE.md).

## Fork compatibility

Labby and `labby-auth` pin the same fork revision: stock rmcp `3.17.1` plus four
patches. The 3.9.0 fork history stays reachable from `main` and on
`backup/main-rmcp-3.9.0`. Skills use the SDK’s native methods. The dated stock
conformance fixture has its own pin. See the [conformance matrix](./MCP_CONFORMANCE.md)
for both revisions.

The fork carries only what stock 3.17.1 still lacks and Labby can't do from
outside the SDK:

| Patch | Why Labby needs it | Upstream |
| --- | --- | --- |
| `SseRetryPolicy::retry_with_server_hint` | `BoundedSseReconnect` declines an excessive server `retry:` hint instead of sleeping past its budget. | Drafted, not yet opened |
| Extension fields on the `subscriptions/listen` filter | `SubscriptionFilter` carries flattened extension keys, and `SubscriptionSink::send_extension` delivers an extension notification for an accepted key. Labby's SEP-3415 `eventsListChanged` listen filter depends on it. | Not yet proposed |
| Extra keys on `ToolAnnotations` | Stock rmcp drops annotation keys it does not know, such as `io.modelcontextprotocol/action-metadata`. Labby reads and passes on [tool and data labels](./MCP.md) that servers put there. | Not yet proposed |

The fork also carries a patch for repeated `WWW-Authenticate` fields in rmcp's
`UnixSocketHttpClient`, which Labby no longer uses. Drop the fork once the
patches above land upstream.

These used to be fork patches and now live in Labby on stock rmcp:

| Former patch | Where it lives now |
| --- | --- |
| JWT client-credentials future is `Send` | `labby-auth/src/upstream/machine_grants.rs` runs the exchange on a blocking task with its own runtime handle. |
| Strict `Origin` validation | `labby/src/mcp/origin_guard.rs` rejects repeated or malformed Origin values before rmcp's check, and allowlist entries carry an explicit port so a portless origin matches only the default port. |
| `enterprise::JwtBearerGrantRequest` | `labby-auth/src/upstream/machine_jwt_bearer.rs` builds the RFC 7523 grant for `machine_workload.rs`. |
| Repeated `WWW-Authenticate` fields | `labby-gateway/src/upstream/http_client.rs`, since Labby's own reqwest client handles HTTP and Unix-socket upstreams. |

rmcp 3.16 discards stored tokens whose recorded issuer doesn't match the
authorization server ([#1677](https://github.com/modelcontextprotocol/rust-sdk/pull/1677)).
Rows saved before the bump have no issuer, so each interactive
(`authorization_code_pkce`) upstream needs one fresh sign-in after upgrading.
Unattended grants (`client_credentials`, `enterprise_managed`,
`workload_identity_federation`) load through Labby's own grant store instead:
an old row keeps serving until it expires, then the grant re-exchanges by
itself and records the issuer. `SqliteCredentialStore::clear` fences that discard
like any other credential removal. Google provider upstreams pin
`https://accounts.google.com` with `set_expected_issuer`.

rmcp 3.17 finishes an interactive sign-in only if the saved authorization state
names the token endpoint the sign-in started with. `upstream_oauth_state` keeps
it, with the redirect URI, since auth schema v23. A round-trip test compares
every field of `StoredAuthorizationState`, so a field that a later rmcp adds
fails there instead of in a live sign-in. A sign-in that is open during the
upgrade has to be started again.

rmcp 3.17 also refuses a callback without `iss` (RFC 9207) when the
authorization endpoint is on another origin than the issuer. Labby already
refuses such a server unless the admin lists the origin in
`oauth.additional_endpoint_origins`, so a server with such a list may still
answer without `iss`. An `iss` that is present must always match.

Two more codes differ since 3.17. A connected server that asks for sampling with
`tools` or `toolChoice` while `sampling.tools` is not declared gets `-32602` from
rmcp, not `method_not_found`. A `-32002` from `tools/call` reaches 2026-07-28
clients as `-32602`.

rmcp 3.17 also accepts unknown fields and a repeated `event`, `id` or `retry` in
an SSE event. Labby's HTTP client parses the stream itself, so
`labby-gateway/src/upstream/sse_fields.rs` does the same for it.

Upstream now covers what the 3.9.0 fork used to patch: the `events` capability
lives in `ServerCapabilities::extra`. DPoP was dropped
from the fork because Labby did not use it. Labby's own DPoP support is built on
rmcp's HTTP client traits and needs no fork change.

Upstream's Origin fixes are [PR #1192](https://github.com/modelcontextprotocol/rust-sdk/pull/1192)
and [PR #1270](https://github.com/modelcontextprotocol/rust-sdk/pull/1270).
The fork keeps upstream's newer lifecycle, cancellation, header, redirect, and
OAuth changes when applying the remaining compatibility patches. Handler
configuration uses `ServerConfig` and `ClientConfig`, replacing the deprecated
`ServerInfo` and `ClientInfo` aliases.

Discovery remains bootstrap-neutral after [upstream PR #1248](https://github.com/modelcontextprotocol/rust-sdk/pull/1248).
A modern client can finish `server/discover` before the server's `serve()`
returns. In-process fixtures must retain the server task independently and let
the client send its first application request before waiting for server startup.
The bridge harness owns that task and aborts it when the fixture is dropped.

The release tag establishes the SDK version; test results must come from the
current candidate. Updating these pins does not certify full MCP compliance.

## SDK integration policies

Initial OAuth sign-in uses explicit configured scopes when they are nonempty.
Otherwise, Labby selects scopes from the resource challenge, then protected
resource metadata. It does not use authorization-server-wide scopes as a
fallback. Automatic selection rechecks resource metadata for each interactive
sign-in, including when authorization-server metadata is cached. Shared Google
credentials retain their required scope policy.

A rejected refresh token removes only the credential generation used by that
refresh. The callback queues runtime invalidation without waiting for the OAuth
writer lock. At the next connection boundary, the existing invalidation
coordinator removes the affected cached clients, peers, and task routes. A
newer authorization makes an older queued rejection inapplicable. Shared Google
credentials invalidate upstreams that use the same resolved provider account.

rmcp 3.12 gives every client peer a response cache for list, discover, and
resource-read results. Labby disables it on each pooled upstream peer, so
heartbeats, reprobes, and catalog refreshes always reach the upstream.
Labby's catalog owns freshness and partial-failure diagnostics.

Labby's tool cancellation guards remain necessary. The SDK convenience methods
use best-effort cancellation delivery; Labby also requires bounded delivery,
request isolation, and typed extension responses. Prompt and resource operations
use the SDK cancellation behavior. Legacy handshake negotiation uses
`ProtocolVersion::LATEST_WITH_INITIALIZE`; modern discovery selects its protocol
version explicitly.

The local stdio server and daemon bridge use `stdio_pipes`. On Linux, pipe-based
clients use private non-blocking descriptors. Inherited standard-stream flags
remain unchanged. Other supported stream types and platforms use the SDK fallback.
Upstream stdio framing sets the SDK line limit to Labby's configured payload
budget plus its framing newline, rather than the SDK's smaller default limit.

Upstream HTTP clients follow only same-origin 307 and 308 redirects, with a
maximum of ten redirects. A different scheme, host, or port, URL credentials,
and redirect statuses that can rewrite POST requests are rejected. Request
headers, POST bodies, and response-size enforcement remain in effect across
accepted redirects. This policy preserves the configured upstream network
boundary; it does not add DNS pinning or prohibit administrator-configured local
network servers. Protected routes that proxy to a `backend_url` or a named
upstream follow the same redirect policy.

### Additional SDK auth and HTTP policies

- HTTP and Unix-socket workers derive ordinary POST concurrency from the pool's
  configured call limit. Control requests retain the SDK's separate reserved
  slot; their timeout is bounded by the request and cancellation-delivery budgets.
  Session recovery uses the request and discovery budgets, and SSE events use the
  configured transport response cap. Session-expired recovery remains single-shot;
  unfinished requests with uncertain effects are not replayed.
- Unattended grants use SDK client-credentials or enterprise exchange APIs through
  the existing bounded OAuth HTTP adapter and encrypted credential lifecycle.
  Secret references stay in configuration; secret values stay out of responses.
- Interactive scope upgrades require an observed, caller-bound insufficient-scope
  challenge and explicit consent through the existing PKCE state/callback path.
  No failed operation is replayed automatically.

### Native protocol adoption

- SSE subscriptions allow three consecutive failed reconnect GETs. Successful
  GET establishment resets that budget. Retry delays use jitter per address and
  stay within 15 seconds and one third of the request timeout. A server retry
  hint above that cap stops reconnection; Labby never reconnects earlier than
  a server hint or replays an uncertain POST.
- Long `codemode` runs can become process-scoped, non-durable `labby:tooltask:`
  MCP Tasks for clients declaring the Tasks extension. They are backed by rmcp's
  `TaskManager` (see Code Mode).
- Immutable embedded contract resources carry a 60-second private cache lifetime.
  Dynamic catalogs, application resources, and authorization-dependent state keep
  their existing cache policy.
- Native tool, resource, and prompt descriptors have stable display titles. Each
  native tool carries its own small PNG icon; resources and prompts use the
  server icon supplied once in the initialization response. The embedded icons
  work offline. Upstream titles and icons pass through unchanged.
- Destructive confirmation uses the SDK signed request-state format alongside
  the existing bounded, expiring single-use store and caller/request binding.
  Signing keys are process-local; restarting the process invalidates pending
  confirmations. State contains only an opaque nonce, not credentials.

## Scope

Labby has one MCP server product surface.

That surface may be offered through multiple transports and may filter which services are visible at runtime, but it is still one server with one shared catalog, one shared dispatch model, and one shared contract.

Rules:

- do not model Labby as many unrelated mini-servers
- do not let stdio and hosted Streamable HTTP drift in behavior
- do not let transport choice change catalog, schemas, envelopes, or destructive-op policy
- do not let RMCP-specific code become a second business-logic layer

## Server Shape

Labby uses `rmcp` as a transport and protocol adapter over the shared dispatch/catalog layer.

The intended shape is:

1. shared dispatch/catalog ownership remains in Labby
2. a reusable MCP server module adapts that shared layer into `rmcp::ServerHandler`
3. stdio, HTTP/TCP, and HTTP/Unix transports wrap the same server core
4. CLI, MCP, and HTTP API continue to share the same service/action model

Rules:

- business logic stays out of RMCP handlers
- `rmcp` handlers call shared dispatch code; they do not reimplement service operations
- the same runtime registry determines what tools, prompts, and resources are offered
- HTTP MCP and the existing Axum API must be able to coexist in one process

## Required RMCP Posture

Labby is a server-first RMCP application.

The baseline posture is:

| RMCP feature | Posture | Notes |
|---|---|---|
| `server` | required | primary MCP server functionality |
| `macros` | required | handler/router glue only |
| `transport-io` | required | stdio transport |
| `transport-streamable-http-server` | required | HTTP MCP transport |
| `elicitation` | required | destructive confirmation and future interactive flows |
| `request-state` | required | signed, caller-bound destructive continuation state |
| `schemars` | required in practice | all RMCP-facing input types should have schema support |
| `client` | required in practice | Labby must be able to act as an outbound MCP client and gateway |
| `auth` | required | needed for outbound OAuth MCP clients and protected HTTP MCP deployments |
| `transport-streamable-http-client` | required in practice | required for outbound MCP gateway/client work over HTTP |
| per-request logging | not advertised | 2026-07-28 removes `logging/setLevel`; Labby relies on server-side tracing |

Notes:

- the `server` feature already pulls in `schemars` support upstream, but Labby should still treat JSON Schema generation as a hard requirement for RMCP-facing types
- Labby deliberately uses both server and client RMCP surfaces, so outbound features are part of the intended product shape rather than speculative extras
- server-side OAuth for Labby's HTTP MCP endpoint is still enforced by Axum middleware and surrounding HTTP infrastructure even when RMCP `auth` support is enabled

## Transport Contract

Labby supports three MCP transports:

- `stdio`
- streamable HTTP over TCP
- streamable HTTP over a Unix-domain socket

Rules:

- all transports offer the same MCP server behavior
- `labby serve` defaults to HTTP/TCP unless CLI, env, or config selects stdio or `unix_socket`
- stdio remains available for explicit local child-process sessions through `labby mcp`
- hosted Streamable HTTP is mounted inside the Axum application under a dedicated MCP path such as `/mcp`
- the Axum API continues to own non-MCP routes such as `/health`, `/ready`, and `/v1/...` for both TCP and Unix listeners
- transport configuration must not fork the catalog or discovery model
- Unix listeners may use bearer/OAuth or Linux kernel peer credentials; client-supplied identity headers never substitute for peer credentials

The hosted transport contract above is distinct from the gateway's outbound
Unix-socket upstream client. Outbound Unix MCP connections use the same
`BodyCappedHttpClient` as HTTP/TCP ones, over a reqwest client that connects to
the socket. Normal upstream RPCs and the relay-cancellation side channel must
share it rather than add a second message client.

Hosted Streamable HTTP-specific rules:

- use RMCP's streamable HTTP server transport, not a custom protocol
- mount it as a Tower service inside Axum
- use the 2026-07-28 stateless lifecycle; do not issue or require
  `Mcp-Session-Id`
- preserve the RC request metadata and HTTP method headers through Axum
- respect RMCP host-header protections unless there is an explicit deployment override

Axum route-boundary rules:

- `/mcp` is protected by bearer/OAuth token auth when server auth is configured; it does not accept browser sessions.
- `/v1/*` is protected by bearer/OAuth token auth and, where allowed by the API router, browser sessions. Static web UI auth-disable settings must not bypass `/v1` auth when server auth exists.
- Static web asset serving is an SPA fallback, not an API auth policy. Browser UI auth-disable mode only affects browser-session endpoints and UI behavior.
- `/dev/*` routes are development preview routes mounted before the SPA fallback. They share the same auth middleware whenever server auth is configured; no-auth `/dev/*` is only for explicit local development with no bearer/OAuth auth configured.

## Capability Contract

Labby intends to offer these RMCP capability families:

- tools
- prompts
- resources
- elicitation

Other capabilities may be added later, but these are the baseline contract.

Rules:

- tools remain the primary operation surface
- prompts are for guided usage, workflows, summaries, and agent-facing composition, not for leaking secrets or replacing structured tool outputs
- resources are for stable discovery and read-oriented contextual data, not for mirroring every tool call as a fake resource
- elicitation is used when the server must explicitly ask the client for confirmation or input

Router projection (`action` plus `params`) remains the default. The registry also
models atomic and combined projections; eligible atomic descriptors derive from
the same `ActionSpec`, including its output schema, rather than a second catalog.

Rules:

- keep the compact one-tool-per-service model plus the explicit gateway and control-plane tools owned by the root MCP surface
- continue to dispatch service operations through `action` + `params`
- do not create a separately maintained per-endpoint or per-action catalog
- prompts and resources may be richer than tools, but they must still derive from the same shared catalog and dispatch ownership model

Prompt and resource operations must carry the same observability posture as tool
dispatch:

- structured dispatch logs for list/read/get operations
- stable error-kind handling where applicable
- request correlation preserved through the surrounding caller context

## Handler and Macro Contract

Labby uses explicit `ServerHandler` implementations.

Rules:

- prefer explicit `impl ServerHandler for ...`
- use `#[tool_handler]`, `#[prompt_handler]`, and `#[task_handler]` as glue on that explicit handler impl when those capabilities are present
- do not rely on `#[tool_router(server_handler)]` for the main Labby server
- reserve `#[tool_router(server_handler)]` for tools-only examples or very small standalone servers

Rationale:

- Labby is one mixed-capability server, not a tools-only demo
- Labby needs control over `get_info()`, capability composition, metadata, and shared ownership boundaries
- explicit handler impls make it easier to keep prompts, resources, and future capabilities aligned

Allowed RMCP macro usage:

- `#[tool]` on individual tool handlers
- `#[tool_router]` to build tool routers
- `#[prompt]` on individual prompt handlers
- `#[prompt_router]` to build prompt routers
- `#[tool_handler]`, `#[prompt_handler]`, `#[task_handler]` on explicit `impl ServerHandler`

Disallowed patterns:

- hiding the main server shape behind tools-only shortcut macros
- duplicating handler logic between stdio, TCP, and Unix adapters
- placing business logic directly inside macro-heavy handler bodies when it should live in shared dispatch code

## Schema Contract

RMCP-facing definitions must be schema-first.

Rules:

- all RMCP-facing parameter structs should derive `JsonSchema`
- prefer typed parameter structs over ad-hoc `serde_json::Value` where practical
- use explicit schema overrides only when the inferred schema is not the contract you want
- keep input names, descriptions, and optionality accurate because they shape agent behavior
- do not let tool schemas drift from the shared action catalog

Guidance:

- typed schemas are mandatory for prompts and tools intended for agent consumption
- resource payloads do not need to pretend to be tool schemas, but resource descriptors should still be stable and predictable

## Auth Contract

Auth ownership is split deliberately.

### Protecting Labby as an MCP server

This is owned by Labby's HTTP surface and middleware stack, with RMCP auth support used where needed for protocol-compatible protected-resource behavior.

Rules:

- HTTP MCP auth happens before requests reach the RMCP Tower service
- bearer token validation, OAuth enforcement, and request scoping belong in Axum middleware and app state
- RMCP `auth` support is part of the server contract when Labby offers OAuth-protected HTTP MCP, but it does not replace the surrounding HTTP auth boundary
- RMCP handlers may read authenticated request context from injected HTTP request parts or extensions, but they do not own auth enforcement

### Using Labby as an MCP client

This is also a required part of Labby's target architecture.

Rules:

- outbound RMCP client and auth support are first-class capabilities because Labby must connect to and proxy other MCP servers
- if outbound MCP clients are added, their credentials and token lifecycle must still follow Labby's own config and secret-handling rules

## Logging Contract

Labby does not advertise the removed legacy logging capability and does not
accept `logging/setLevel`. Local structured tracing remains required and uses
the same action/service/upstream context and redaction rules.

Current implementation notes:

- prompt/resource/tool read paths do not recompute catalog snapshots or fan out
  list-changed notifications on every request
- gateway-driven upstream catalog changes are propagated through the dedicated
  peer notifier instead of piggybacking on ordinary request traffic

## Resource and Prompt Ownership

Prompts and resources must stay aligned with the rest of Labby's model.

Rules:

- prompt/resource definitions belong to the `labby` product crate
- prompt/resource content may call into shared dispatch and catalog layers, but must not duplicate service behavior definitions by hand
- prompts must not bypass structured tools for mutating operations
- resources should be generated from canonical catalog or service-owned read models where possible
- prompts and resources must obey the same redaction and secret-handling rules as every other surface

## Elicitation Contract

MRTR elicitation is a required part of the RMCP posture.

Rules:

- destructive operations continue to derive confirmation behavior from shared action metadata
- return `resultType: "input_required"` and retry with `inputResponses`; do
  not send an in-flight `elicitation/create` request
- RMCP elicitation must not become a second confirmation policy independent of `ActionSpec.destructive`
- when elicitation is unavailable, fallback behavior must remain explicit and consistent with the owning surface contract
- elicitation prompts must be short, structured, and safe to parse by both humans and agents

## HTTP Mounting Contract

The preferred HTTP MCP integration model is:

1. build the reusable Labby RMCP server core
2. create RMCP's streamable HTTP Tower service from that core
3. mount it under Axum with `nest_service("/mcp", ...)`
4. place auth, request ID, tracing, timeout, and CORS in the surrounding Axum/Tower stack

Rules:

- do not fork a separate HTTP-only MCP server binary unless there is a compelling operational need
- do not special-case HTTP MCP discovery or envelopes relative to stdio
- HTTP middleware may enrich request context, but RMCP remains the MCP protocol owner

## Relationship to `rmcp-openapi`

[`rmcp-openapi`](https://gitlab.com/lx-industries/rmcp-openapi) is useful as a reference project, not as Labby's architectural template.

What is useful:

- OpenAPI-to-MCP schema generation ideas
- output-schema handling patterns
- auth passthrough and proxy-boundary thinking
- response transformation ideas for LLM-facing payload shaping

What does not fit Labby:

- one-tool-per-endpoint generation
- treating the MCP layer as a generic REST proxy
- expanding the tool surface to mirror every upstream API operation directly

Labby already has a typed client layer and a one-tool-per-service product model.

Rules:

- borrow ideas from `rmcp-openapi`, not its product shape
- do not replace Labby's typed service clients with OpenAPI-generated MCP proxy behavior
- do not let OpenAPI-style tool explosion undo the compact Labby catalog

## Review Checklist

Any RMCP-related PR should be reviewable against this checklist:

- Are stdio, HTTP/TCP, and HTTP/Unix MCP using the same server core?
- Does the change preserve one-tool-per-service?
- Are prompts/resources/elicitation aligned with shared catalog and action metadata?
- Is auth owned in the correct layer?
- Are schemas typed and intentional?
- Is the main server using explicit handler impls rather than tools-only shortcuts?
- Does the change avoid putting business logic into RMCP adapters?
- Does the change preserve both protected-server and outbound-client RMCP auth requirements?
