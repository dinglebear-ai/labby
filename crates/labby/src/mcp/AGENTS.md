# mcp/ — MCP protocol surface

This directory adapts shared product dispatch and reusable gateway/runtime behavior to the MCP protocol. It owns protocol dispatch, envelopes, resources, elicitation, and catalog projection, not product operation semantics. The pure setup/doctor SDK is one dependency, not the universal backend for every MCP service.

## One descriptor builder, two consumers

`PermanentToolRegistry` in `permanent_tools.rs` is the sole construction site
for Labby-owned descriptors. These two consumers must expose identical metadata:

- `handlers_tools.rs::list_tools_impl` — what goes on the wire.
- `peer_contract.rs::visible_tool_descriptors` — what feeds
  `descriptor_contract_hash`, which drives `tools/list_changed`.

Divergence between them is silent: the hash says the catalog changed when the
wire content did not, or vice versa. Do not edit one site alone. Route descriptor
construction through a shared per-tool builder and change that.

The wire handler orders the full visible descriptor set before paging it. Compare the peer contract against all pages collected from the same catalog generation.

Note the visibility gates are spelled differently at the two sites
(`server_logs_app_visible` vs `self.audience.admin_apps_visible`) but resolve to
the same predicate on the live path, because production `PeerContract`s are built
by `peer_contract_for_request`. `PeerCatalogAudience::default()` hardcodes
`admin_apps_visible: true` and must never reach a real `tools/list` response.

## MCP tool annotations

MCP `ToolAnnotations` are **per tool**; `ActionSpec.destructive` is **per action**;
and one Labby tool fronts a whole service. A tool-level hint is therefore the
least-safe **union** of that service's actions — `setup` advertising
`destructiveHint: true` means "at least one action here is destructive", not
"this call is destructive".

Do not confuse the two mechanisms. `ActionSpec.destructive` is the authorization
gate for local dispatch (elicitation, CLI confirmation). `ToolAnnotations` are
advertised metadata — but not inert: in a labby → labby chain the next hop
derives its own `destructive` judgement from them, so accuracy is load-bearing.

Upstream annotations pass through **verbatim**. Never normalize, enrich, or
overwrite them.

Maintenance rule: annotations must stay a pure function of the static catalogs —
never per-peer, per-request, or time-dependent, or the contract hash churns.
Do not memoize them in a process-global keyed by service name; different
registries (`build_default_registry`, `build_docs_registry`, test registries)
produce different service sets. A new service needs a reviewed hint row; a
`readOnly` claim asserts every action is non-mutating, which is stronger than
"has no destructive actions" and cannot be derived from `ActionSpec`.

Current annotation and safety-hint behavior is documented in `docs/surfaces/MCP.md`.

## Router and atomic projections

The registry defaults to router projection: a service tool uses `action` +
`params`. `ToolProjectionMode` also models atomic and combined publication.
Atomic names and flat per-action schemas come from the same `ActionSpec` via
`PermanentToolRegistry`; do not maintain a second authorization or schema
catalog. Keep listing, exact resolution, output schemas, and peer-contract
hashing synchronized for every supported projection. Registration lives in
`crates/labby/src/registry.rs`; the MCP registry module is a compatibility alias.

## Dispatch pattern

Keep action routing, catalog metadata, parameter validation, and client resolution in each service's shared dispatch module and helpers. Follow the existing service layout; these concerns can live in sibling helper files or a single module. See `crates/labby/src/dispatch/AGENTS.md` for ownership and verification rules.

`mcp/services/` is now an exception layer, not the default adapter surface. Keep a module there only when it owns MCP-specific behavior that cannot live in shared dispatch. Current examples:

- `fs` filters `fs.preview` out of MCP discovery and execution.
- Code Mode is registered directly in the MCP layer and bypasses both
  `dispatch/` and `mcp/services/`. The public surface is intentionally split:
  `codemode` has no static app descriptor but may return dynamic `_meta.ui`
  when an upstream call launches a nested MCP App. `codemode_ui` shares the
  same execution backend and owns the Code Mode inspector metadata. `mcp_app`
  is the always-available root-gateway control tool for the manager UI,
  inspector, Skill Library, Gateway Status, Server Logs, Add Server, and Settings surfaces; it
  supports per-app and `all` `status|enable|disable` operations. Its own manager
  UI is opt-in by default, while the text-only control tool remains available. App mutations require `lab:admin`, are gateway-scoped, and schedule
  coalesced
  `tools/list_changed` plus `resources/list_changed` notifications after the
  open tool turn drains. `server_logs` keeps its text/service capability when
  its UI is hidden; `codemode` likewise remains text-only and executable when
  only the inspector is disabled.
  Shared Code Mode execution belongs in the extracted gateway/Code Mode
  runtimes and product dispatch wiring, so the CLI does not route through MCP.
  Do not recreate the removed product-local `dispatch/gateway/code_mode.rs`.

**No product business logic in `mcp/`.** Transport adaptation stays here; operation semantics, upstream HTTP, validation, and retry policy belong in shared dispatch or the owning extracted runtime. Do not create an arbitrary SDK service module merely to move code out of this adapter.

## Structured error envelopes

`ToolError` is defined in `labby-runtime/src/error.rs` and re-exported through product dispatch and `envelope.rs`. Preserve its structured fields across MCP/API/CLI. The abbreviated core fields below are examples, not complete current wire payloads: real errors also carry the agent-error version, origin, recovery, and side-effect metadata, with the appropriate adapter envelope.

These envelopes are for Labby's own failures. A proxied upstream's JSON-RPC error goes back with the same code, message and data, and its `isError` result keeps `content`, `structuredContent` and `_meta` unchanged (Labby adds only Labby-namespaced keys); see `docs/dev/ERRORS.md` ("Proxied Upstream Errors") and `upstream::upstream_rpc_error`.

```jsonc
{ "kind": "missing_param", "message": "missing required parameter `query`", "param": "query" }
{ "kind": "unknown_action", "message": "...", "valid": ["movie.list", ...], "hint": null }
{ "kind": "auth_failed",    "message": "authentication failed" }   // SDK pass-through
```

Dispatcher-layer kinds:

| `kind` | When |
|--------|------|
| `unknown_action` | action not in the service's action table. Include `valid: [...]` and fuzzy `hint`. |
| `unknown_subaction` | subaction segment invalid. |
| `missing_param` | required param absent. Include `param` name. |
| `invalid_param` | param present but wrong type/value. |
| `unknown_instance` | multi-instance label not found. Include `valid: [...]`. |
| `ambiguous_tool` | multiple visible tools match. Includes qualified candidates. |
| `confirmation_required` | the requested operation requires confirmation. |
| `conflict` | an operation conflicts with existing state. |
| `forbidden` | the caller lacks a required grant or scope. |

MCP also preserves policy kinds such as `route_scope_denied`, `app_disabled`,
and `feature_not_compiled`, execution failures such as `tool_error`, and
specific budget kinds. The shared classifier is documented in
[the error contract](../../../../docs/dev/ERRORS.md).

SDK-layer kinds pass through from `ApiError::kind()` via `From<SdkError> for ToolError`: `auth_failed`, `not_found`, `rate_limited`, `validation_failed`, `network_error`, `server_error`, `decode_error`, `internal_error`.

### Serialization contract

`ToolError` uses a **custom `Serialize`** (not `#[derive(Serialize)]`) so that the `Sdk` variant promotes its `sdk_kind` field to the top-level `kind` field. The result is byte-identical across MCP and HTTP — never `{"kind":"sdk","sdk_kind":"auth_failed"}`.

- `Display` delegates to `serde_json::to_string(&self)` — output is always valid JSON.
- The HTTP adapter in `api/error.rs` derives status from the shared kind and preserves refined metadata; do not invent a transport-specific error taxonomy.
- Envelope tests and `labby-runtime/src/error.rs` / `agent_error.rs` tests lock in serialization and metadata preservation.

### Wiring per service

Each service dispatcher must:
1. Return `Result<Value, ToolError>` (not `anyhow::Result`).
2. Implement `From<ServiceError> for ToolError` mapping via `ApiError::kind()`.
3. Use `ToolError::MissingParam` / `UnknownAction` for dispatcher-layer errors.
4. Never use `anyhow::bail!` or `anyhow::anyhow!` inside a dispatch function.

## Elicitation for destructive ops

This gate is for Labby's **own** actions only. Labby never confirms a proxied
upstream tool on any path (raw, relay, pooled, subject-scoped, widget callback,
Code Mode): an upstream that wants confirmation returns its own MRTR
`input_required`, and the proxy forwards the client's retry, with the upstream's
`requestState` and `inputResponses`, verbatim. Do not reintroduce a Labby-side
confirmation for upstream tools; the upstream tool's derived `destructive` flag
is for authorization (read/execute ceiling, `destructive_permitted`, the MCP App
destructive-callback scope check) only.

When an action's `ActionSpec.destructive == true`, the 2026-07-28 protocol
handler **must** return an MRTR `input_required` result containing form
elicitation in `inputRequests`. The client retries the original request with
`inputResponses`; do not send an in-flight `elicitation/create` RPC. Labby also
issues the protocol-standard opaque `requestState` and consumes it exactly once
on the retry. That state is server-owned, short-lived, and bound to the
canonical action, normalized params, authenticated caller, transport/session,
route, and action-catalog security metadata. Do not replace it with a custom
parameter, header, or client-asserted confirmation token.

A legacy (`initialize`) session is the one place Labby sends an in-flight
`elicitation/create`: see "Legacy sessions" below. A client without form elicitation receives `confirmation_required` before destructive dispatch. Declined or invalid retries also fail closed. An action-specific payload requirement such as `gateway.oauth.google_revoke`’s `confirm=true` still applies after MCP confirmation.

## Upstream MRTR forwarding

The above is Labby's own destructive-action elicitation. For an upstream MCP
server, the gateway preserves an `input_required` tool response for the
downstream client and adds no confirmation of its own.
`mcp/call_tool_upstream.rs`, `mcp/handlers_prompts.rs`, and
`mcp/resource_proxy.rs` route proxied `call_tool`, `get_prompt`, and
`read_resource` requests through the corresponding `UpstreamPool::*_relayed`
method. Those methods use a dedicated connection served with
`RelayClientHandler` (see `crates/labby-gateway/src/upstream/pool/relay.rs`) instead of the
ordinary pooled connection. Both proxy branches do this automatically: the raw
branch passes `subject = None`, while the OAuth branch forwards
`oauth_subject`. The relay preserves request-scoped capabilities, MRTR input exchanges,
progress, and cancellation; it never fulfills client input inside Labby.

Relay connections are cached per `(upstream, session_id, subject, capability_fingerprint)`; capability generations may coexist while requests remain in flight. `session_id`
is minted per `LabMcpServer`. A persistent stdio server can reuse a matching connection across calls. Stateless HTTP constructs a fresh server per request, giving each request a distinct relay session ID. The OAuth subject also participates in the cache key.
Use the current request capability snapshot, including an honest empty snapshot when metadata is absent; never borrow capability history from an earlier request.

**Legacy sessions.** rmcp refuses to send `input_required` to a pre-2026-07-28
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

**Deadline and cancellation.** A relayed request can block on a *human*
answering forwarded elicitation, so `call_tool`, `get_prompt`, and
`read_resource` are bounded by the pool's `relay_timeout`
(`upstream_relay_timeout_ms`, default 5 min) instead of the 30s
`upstream_request_timeout_ms` the pooled path uses — otherwise a confirmation
dialog left open would abort the upstream request. Each path also passes the
current request cancellation token and request ID into the relay. See
`config.rs` (`upstream_relay_timeout`) and
`crates/labby-gateway/src/upstream/pool/relay.rs`.

**Scope and capability exposure.** Relay handling covers proxied `call_tool`,
`get_prompt`, and `read_resource`; discovery operations such as `list_prompts`
and `list_resources` remain on the ordinary pool. The relay receives only the
capability snapshot attached to the current request. Even when modern request
metadata is absent, `forwardable_client_capabilities` supplies an honest empty
capability set and uses a relay connection so request-scoped progress and
cancellation still work. It never reuses capability history from an earlier
request or another downstream session.

## Upstream extension passthrough

`extension_proxy.rs` passes upstream MCP extensions and `experimental` keys
through generically (contract: `docs/surfaces/MCP.md#upstream-extensions`).
Keep these invariants:

- Labby-owned methods (Skills, Events, relay cancellation, Tasks, Apps) are
  matched in `on_custom_request` **before** `route_extension_request`; never move
  generic routing ahead of them, and never add an owned key to the upstream
  aggregation (`LABBY_OWNED_EXTENSIONS` in the gateway crate).
- Aggregation and routing see only upstreams `route_scope.allows_upstream`
  admits. Do not widen that to the pool's full declaration list.
- An unknown method that no visible upstream declared stays `-32601`; core MCP
  namespaces are never routed generically.
- Legacy sessions forward their `initialize` extension and `experimental` keys
  through `legacy_input::declared_input_capabilities`; the bridge forwards
  extension requests to the daemon and relays extension notifications to its
  persistent client only. rmcp moves a received notification's `_meta` into the
  context's extensions; use `restore_notification_meta` before forwarding.

## Built-in actions

Every tool automatically supports `help` and `schema` without the service declaring them. The dispatcher intercepts these before the action match.

## Catalog ownership

`crates/labby/src/catalog.rs::build_catalog` owns shared product catalog data
used by MCP discovery/resources and generated service/action inventories.
Extend that builder rather than duplicating catalog semantics. Operator CLI
help and completion come from the Clap command graph, not this MCP catalog;
changes to that graph require their own generated-help and completion checks.

## Resources

- `lab://<service>/actions` — per-service action catalog (name, description, destructive, params).
- `lab://catalog` — the full cross-service catalog.

Resources are read-only. Do not use them for mutations.

### `ui://` resources (MCP Apps / mcp-ui)

`read_resource_impl` splits the `ui://` namespace:

- `ui://lab/code-mode/*` — Lab's own Code Mode app resources, served locally
  from bundled HTML (`read_code_mode_app_resource_impl`). The app descriptors
  bind only to `codemode_ui`; disabling the app hides that tool and these
  resources, and direct reads return `app_disabled`. Labby-owned app UIs are opt-in;
  a disabled surface must not remain reachable through a cached URI.
- `ui://lab/apps/manage` — the opt-in UI for the always-available `mcp_app`
  control tool. Disabling this manager UI strips its tool metadata and resource
  but does not remove the text-only control tool needed to restore app surfaces.
- `ui://lab/gateway/add-server` — the admin-only Add Server app bound to the
  synthetic `add_server` tool. Its `test` and `create` callbacks delegate to
  `gateway.test` and `gateway.add`; do not duplicate gateway persistence logic.
- `ui://lab/gateway/status` — the admin-only live gateway connection and
  capability app bound to the synthetic `gateway_status` tool.
- `ui://lab/settings/editor` — the admin-only schema-backed settings app bound
  to the synthetic `settings` tool. Its callbacks delegate to the canonical
  `setup settings.*` dispatch actions; do not add a second configuration model.
- any other `ui://<upstream>/…` — an upstream MCP App widget resource. Owners may
  bind through standard `ui.resourceUri` or OpenAI `openai/outputTemplate`; the
  native URI is preserved. An owner passes through only when the route allows
  its upstream, both `proxy_resources` and the operator trust flag `proxy_apps`
  are enabled, and the exact binding passes `expose_resources`. Every widget
  shares Labby's one connection, so Labby-owned tools that no Labby widget
  calls back must stay `visibility: ["model"]` (`permanent_tools.rs`
  `model_only_tool`); add a service to `APP_CALLBACK_SERVICES` only when a
  Labby widget calls it. Hosts `lab`/`labby` are reserved
  (`is_reserved_labby_ui_uri`). Callback-only metadata is accepted
  only when the same upstream has an exposed owner, ambiguous tool names are
  omitted, and destructive app tools require execute scope. OAuth app discovery
  and native `ui://` reads stay on the same subject-scoped cached connection; a
  subject resource denial must never fall through to a global peer. Keep
  `handlers_tools.rs` and `peer_contract.rs` on the single combined app-catalog
  helper so the advertised descriptor set and `tools/list_changed` hash cannot
  drift. See `resource_proxy.rs::read_upstream_ui_resource_impl`.

## Transport auth for fs

The optional `fs` service reads workspace files. HTTP includes `fs.list`
and byte-streaming `fs.preview`; MCP deliberately omits `fs.preview` from
both discovery and execution. `registry.rs` registers the MCP-filtered
service whenever the `fs` feature is compiled, independently of the
browser UI auth setting.

Existing hard checks (enforced in code):

- `api/router.rs` delegates `/v1/fs` mounting to
  `WorkspaceRuntime::should_mount_http_routes`: refuse only when browser
  UI auth is disabled and API authentication is not configured. A configured
  bearer/OAuth path still protects `/v1` and `/mcp` when
  `LABBY_WEB_UI_AUTH_DISABLED=true`; that flag does not bypass their auth
  middleware. See `api::router::tests::web_ui_auth_disabled_does_not_bypass_v1_auth`.
- `cli/serve.rs` refuses a non-loopback HTTP bind without configured
  authentication. Unix-socket serving also requires a supported auth path.
  Browser UI settings and transport authentication are separate controls.

Operator-side (not enforced in code) — must be ensured before exposing
a server that has the `fs` feature enabled:

- `labby serve` (HTTP transport, the default): require
  `LABBY_MCP_HTTP_TOKEN` or `LABBY_AUTH_MODE=oauth`. Do not relax this
  while `fs` is feature-enabled.
- `labby mcp`: stdio has no transport-level auth. Ensure
  the process is not reachable by untrusted callers — do not expose it
  through a network proxy without front-side auth.

HTTP mount policy and MCP registration remain separate. Do not infer that
hiding the browser UI or an HTTP route removes the MCP service. Preserve the
transport policy in `cli/serve.rs` and `api/router.rs`; use
[Runtime configuration](../../../../docs/runtime/CONFIG.md) and
[HTTP API](../../../../docs/surfaces/HTTP_API.md) for the owning contracts.
