---
title: "Error Contract"
created: "2026-07-30"
updated: "2026-12-25"
---

# Error Contract

`labby_runtime::error::ToolError` is the canonical surface-neutral error type.
CLI, MCP, and HTTP must preserve its stable `kind` vocabulary and human-readable
`message` rather than inventing surface-specific error shapes.

## Agent Error Envelope

Every agent-facing error object carries the versioned recovery contract in
addition to `kind` and `message`. The required fields are:

- `contract_version` — currently `1`; additive changes keep the version.
- `kind` — stable machine-readable tag (this document's vocabulary).
- `message` — human/model-readable diagnosis, useful on its own.
- `origin` — where the failure arose: `validation`, `policy`, `budget`,
  `discovery`, `tool_execution`, `upstream_transport`, `bridge`, `code_mode`,
  or `runtime`.
- `recovery` — advice object with required `action` (`revise_and_retry`,
  `retry_later`, `reauthenticate`, `confirm`, `rediscover`, `reduce_work`,
  `start_dependency`, `inspect_and_escalate`, `do_not_retry`),
  `same_arguments` (`safe`, `conditional`, `discouraged`, `never`), and
  `guidance` (free text), plus optional `retry_after_ms`.
- `side_effects` — `none_expected`, `possible`, or `unknown`.

Optional context fields (`service`, `action`, `tool`, `upstream`, `command`,
`prompt`, `resource`, `cause`, `original_kind`, `safety`, `evidence`) are
additive.

The full normative contract, surface rules, and published JSON Schemas are
owned by [../contracts/agent-error-contract.md](../contracts/agent-error-contract.md)
and [../contracts/code-mode-tool-errors.md](../contracts/code-mode-tool-errors.md)
(schemas: `docs/contracts/schemas/agent-error.schema.json`,
`docs/contracts/schemas/code-mode-call-error.schema.json`). The shared Rust
implementation is `crates/labby-runtime/src/agent_error.rs`; drift between the
emitted values and the published schemas is locked by
`crates/labby-runtime/tests/agent_error_schema.rs` and
`crates/labby-codemode/tests/code_mode_error_schema.rs`.

### Quoting one error inside another

`ToolError`'s `Display` prints the whole serialized envelope. When one error or
report quotes another, use `user_message()`, so that `message` stays a plain
sentence. Keep the inner `kind` only where the outer error has a field for it.

### Unknown-kind catch-all

A `kind` outside the classification tables is still a valid envelope: it
classifies as `origin: runtime`, `side_effects: unknown`, and
`recovery.action: inspect_and_escalate` with `same_arguments: discouraged`.
Consumers must treat unknown kinds as opaque and fall back on `recovery` and
`message` rather than failing.

## Core Dispatcher Kinds

- `unknown_action`: action is not registered; includes valid choices and an
  optional hint.
- `missing_param`: required parameter is absent.
- `invalid_param`: parameter type or value is invalid.
- `unknown_instance`: named instance is not configured.
- `ambiguous_tool`: an upstream tool name requires qualification.
- `confirmation_required`: one of Labby's own destructive actions lacks
  explicit confirmation (for example a client without form elicitation; a Stash
  delete or grant then carries `approval_url` and `expires_in_seconds`), or an
  upstream kept returning `input_required` past Labby's input-round cap
  (including the 10-round cap when Labby answers `input_required` on a legacy
  session's behalf). Labby
  does not confirm proxied upstream tools, with one exception: with
  `[mcp.extensions.labels]` on, it is the answer to a Code Mode call that is
  marked as impossible to undo and that the user did not agree to. Nothing was
  sent, and `recovery.action` is `do_not_retry`. An app that cannot show that
  question gets the same kind with an `approval_url` and `expires_in_seconds`, or
  `input_required_unsupported` where Labby has no address to give.
- `conflict`: the requested identifier already exists.
- `forbidden`: caller lacks required scopes; includes `required_scopes`.

SDK and subsystem errors use `ToolError::Sdk` to promote their stable kind to
the same top-level envelope:

```json
{ "kind": "auth_failed", "message": "..." }
```

This is an abbreviated example of kind promotion, not a complete wire error;
real serialization includes the version, origin, recovery, and side-effect fields.

## Common Subsystem Kinds

Supported code may emit additional stable kinds, including:

- auth/OAuth: `auth_failed`, `auth_required`, `permission_denied`,
  `upstream_credential_missing` (an explicitly referenced upstream bearer
  credential is absent or empty; `origin: policy`, `side_effects: none_expected`,
  and `inspect_and_escalate` with `same_arguments: never`; the operator must
  restore the secret and reload the upstream, not bypass authentication),
  `oauth_needs_reauth`, `oauth_state_invalid`, `oauth_resource_mismatch`,
  `oauth_issuer_mismatch`, `oauth_unsupported_method`,
  `oauth_scope_upgrade_required`, `oauth_account_ambiguous`,
  `oauth_client_mismatch`, `oauth_shared_credential_protected`;
- routing/upstreams: `not_found`, `route_not_found` (no HTTP route is
  registered for the path/method — unlike `not_found`, rediscovery cannot help,
  because the owning feature slice may simply not be mounted; the startup logs
  name any skipped service), `unknown_upstream`, `unknown_tool`, `invalid_cursor`,
  `upstream_error`, `bad_gateway`, `network_error`,
  `service_unavailable`, `upstream_connect_error`, `not_connected`, `connection_error`, `dns_error`,
  `connection_refused` (the latter three come from `classify_upstream_error`'s
  upstream-health classification; see the classifier note below), `timeout`,
  `cancelled` (the upstream reported the proxied call was cancelled; not
  automatically retryable. The CLI also returns it, with `origin: policy` and
  `side_effects: none_expected`, when a person declines its confirmation prompt
  before anything was sent), `unexpected_response`;
- [agent host relay](../design/AGENT_HOST_RELAY.md): `relay_key_refused` (401) when
  the relay key of a joined machine is not good on this Labby any more. It is the
  only answer that ends the machine's link, so no other failure may use it; join
  again with a new code. `relay_key_missing` (401) when no relay key came with the
  request, which means that something in between removed or replaced the
  `Authorization` header; the machine goes on trying;
- MCP policy and dispatch: `route_scope_denied` when the loadout forbids the operation,
  `app_disabled` for reads of disabled owned apps, `feature_not_compiled` when the build
  lacks the requested feature, and `tool_error` for completed tool failures without a more specific kind;
- MCP client input: `input_required_unsupported` when a call needs client
  input the caller cannot give. For a legacy (`initialize`) session it is
  JSON-RPC `-32021` (`MissingRequiredClientCapability`) with
  `required_capability` (`elicitation.form`, `elicitation.url`, `sampling`,
  `sampling.tools`, or `roots`); legacy stateless HTTP always gets it, since no
  server-to-client request can reach that client. A 2026-07-28 request that does
  not declare the kind of question a connected server asks gets the same error,
  with the specification's `requiredCapabilities` beside it. `input_timeout` when the
  client did not answer a forwarded input request within the relay timeout.
  Both recover with `confirm`; see
  [Legacy Sessions And Client Input](../surfaces/MCP.md#legacy-sessions-and-client-input).
  A retry of a legacy upstream's parked question (a `requestState` starting
  `labby.relay-input.v1.`) fails with JSON-RPC `-32602` and `data.reason`
  `relay_input_state_unknown` (expired, used, or another caller's or
  target's: send the original request again without `requestState`) or
  `relay_input_responses_invalid` (answer every pending key; the question
  stays pending); see
  [Legacy upstreams that ask the client](../surfaces/MCP.md#legacy-upstreams-that-ask-the-client);
- CLI to daemon: `daemon_unavailable` (no Labby daemon answered at any address
  that the CLI tries by itself) and `service_unavailable` from the probe of a
  server that was named (the message gives the cause, such as a refused
  connection). Both come before the action is sent, so they carry
  `side_effects: none_expected` and say how to start Labby (`labby serve`);
- [browser page calls](../services/BROWSER.md#when-a-call-fails): `tool_failed`
  (the page tool threw, or the browser reported a kind Labby does not know;
  `origin: tool_execution`, `side_effects: possible`, `inspect_and_escalate`
  with `same_arguments: discouraged`), `stale_document`, `stale_catalog`, and
  `tool_not_found` (`rediscover`, `same_arguments: never`,
  `side_effects: unknown`), `webmcp_unavailable`,
  `browser_call_capacity_exhausted`, `renderer_crashed`, and `worker_crashed`.
  The paired browser reports the kind, so only this vocabulary plus
  `permission_denied`, `result_too_large`, and `cancelled` is accepted;
- relay/bridge: `bridge_transport_error` (the stdio bridge could not reach the
  canonical daemon), `relay_invalid_target`, `relay_forwarder_init_failed`;
- validation/security: `validation_failed`, `invalid_hint`, `ssrf_blocked`,
  `path_traversal`, `symlink_rejected`, `content_too_large`,
  `invalid_encoding`;
- payload limits: `response_too_large` — gateway cap on upstream MCP response
  bytes (distinct from `content_too_large`'s request/content limits);
- skills extension (SEP-2640): `skill_digest_mismatch` — fetched bytes disagree
  with the digest the skill's entry published; `skill_manifest_stale` — the
  current manifest no longer uniquely binds the requested resource, including
  an unlisted file, or the skill URI no longer resolves against the cached
  catalog and `skills/get` cannot confirm it. Both recover with `rediscover`,
  since the spec's prescribed response is to refresh the entry and proceed from
  the current `resources` set. `invalid_encoding` is used when a resource
  advertised as text verifies by digest but is not UTF-8. `missing_manifest` is
  an operator-visible ingest rejection reason, not a downstream wire error kind.
  See `docs/contracts/skills-extension.md`;
- Code Mode: `timeout` (wall-clock expiry — the historical
  `code_mode_timeout`/`code_mode_fuel_exhausted` kinds are retired and must not
  be reintroduced), `invalid_code_mode_id`, `call_budget_exceeded`,
  `internal_call_budget_exceeded`, `trace_budget_exceeded`,
  `snippet_budget_exceeded`, `snippet_resolve_limit`, `snippet_not_found`,
  `artifact_too_large`, `result_too_large`;
- providers/runtime: `provider_error` (a Skill provider completed with a
  provider/protocol failure), `provider_unavailable`, `provider_timeout`,
  `runtime_unavailable` (the gateway/provider runtime required for the request is
  not available), `invalid_provider_output`;
- execution: `unavailable` (a dependency the call needs is unconfigured or
  unreachable; retry after it recovers), `protocol_error` (a dependency
  returned bytes Labby cannot interpret as the expected contract; inspect
  before retrying), `authority_changed` (membership, policy, or credentials
  moved under a running call and the caller no longer holds the authority it
  started with; effects may already have happened, so confirm current authority
  and check partial work before starting a fresh run. A call that merely runs
  long, or runs while others change policy, returns its own result or error);
- execution: `run_interrupted` (the process that ran a Code Mode script ended
  first; `run` lists what finished and what is uncertain, and `side_effects`
  follows from those calls);
- concurrency/state: `rate_limited`, `queue_saturated`, `busy` (no capacity
  permit was free, so nothing was committed; `origin: budget`,
  `side_effects: none_expected`, `recovery.action: retry_later`),
  `budget_exceeded`,
  `quota_exceeded`, `restart_required`, `stale_suggestion`,
  `merge_write_conflict`;
- access lifecycle: `access_setup_required` (the durable access store is not set
  up, so no authority decision can be made; `origin: validation`,
  `side_effects: none_expected`, `recovery.action: start_dependency` with
  `same_arguments: never`. The operator of the Labby server completes owner
  setup before any retry: installs with any OAuth provider (including bearer
  plus OAuth) complete browser owner setup in the web UI, which takes effect
  without a restart; bearer-token-only installs run `labby setup --role server`
  on the server host, as the account that runs Labby and with its `LABBY_HOME`,
  and then restart the serving Labby process, because a running Labby only
  re-observes access setup at startup. A prepared-but-unconsumed owner
  bootstrap reports the same kind and is finished with
  `labby auth bootstrap consume` or removed with
  `labby auth bootstrap cleanup` while Labby is stopped. A store of an older
  schema reports the same kind too, and its message names
  `labby state access migrate` in place of owner setup. A blocked store
  (locked, corrupt, insecure, newer schema, read-only, unavailable) is a real
  outage and stays `service_unavailable`);
- internal failures: `internal_error`, `server_error`, `decode_error`;
- [interceptors](../services/INTERCEPTORS.md): `interceptor_refused` (one said
  no; 422) and `interceptor_failed` (one that has to run could not; 503).

The emitting subsystem owns the precise remediation text. New stable kinds require
API mapping tests and documentation.

### `oauth_needs_reauth` vs `auth_failed` — two classifier vocabularies

Two classifiers look at raw upstream transport failures, on purpose:

- `classify_upstream_error`
  (`crates/labby-gateway/src/upstream/pool/helpers.rs`) feeds the circuit
  breaker, backoff, and operator logs with `auth_failed` / `auth_required` /
  `timeout` / `response_too_large` / `dns_error` / `connection_refused` /
  `connection_error`. The response-limit kind is transport-neutral: HTTP/TCP
  and Unix-socket upstreams must preserve the same stable classification.
  A stdio command that is not installed is a `connection_error` whatever its
  name, so `oauth-proxy` or `token-server` does not get the longer
  authentication retry wait. A discovery timeout is a `timeout` whatever the
  server's address holds. The gateway's server warnings take their `code`
  from this classifier, except where they carry a dependency hint.
- `upstream_failure_kind` (`crates/labby/src/mcp/call_tool_upstream.rs`) runs
  on the live MCP call path and emits the model-facing kind.
  `oauth_needs_reauth` is a **deliberate refinement of `auth_failed`** there:
  an authorization-shaped transport failure (`401` as a standalone token,
  `unauthorized`, `invalid_token`, OAuth wording, …) becomes an envelope that
  carries `recovery.action: reauthenticate` and points the agent at
  `gateway.oauth.start` for that upstream instead of a generic auth failure.

An OAuth upstream called with the caller's own sign-in does not go through these
text classifiers. The pool reports `CapabilityCallError::SignInRequired` when no
connection could be made for want of a sign-in, or when the server refused the
request over HTTP (`401`, or `403` for a missing scope) before any MCP handler saw
it. That error has `side_effects: none_expected`, and the surfaces answer it with a
[sign-in link](../services/UPSTREAM.md#sign-in-links): in the app where it can show
one, else in the error as `sign_in_url`, `expires_in_seconds` and instructions. An
MCP error or tool result that talks about authentication is never read this way.

Keep the two auth heuristics aligned when either changes; both sites carry
cross-referencing comments.

## Proxied Upstream Errors

Labby is a faithful proxy for an upstream's own errors. Its envelopes are for
its own failures only: routing, exposure and authorization, upstream
unreachable or timed out, OAuth needs reauth, queue/size/cancellation limits.

- **JSON-RPC errors pass through.** When an upstream answers `tools/call`,
  `resources/read`, `prompts/get`, `completion/complete`, `tasks/get`,
  `tasks/update`, `tasks/cancel`, an extension request (`custom_request_*`) or
  `events/list`, `events/poll`, `events/subscribe` or `events/unsubscribe`
  with a JSON-RPC error, the client gets that error with the same `code`,
  `message` and `data` — on the relay, pooled and subject-scoped OAuth paths,
  and through the stdio bridge. A client can act on `-32602`, `-32021`
  (declare the capability), `-32042` (open the URL) and the rest. The pool
  keeps the raw `ErrorData` up to 256 KiB serialized
  (`UPSTREAM_ERROR_PASSTHROUGH_CAP_BYTES`). That retained copy is the
  upstream's own payload and is **not redacted**; only logs and health status
  use the bounded, redacted copy. A larger error falls back to that bounded
  copy. The final error of an `events/stream` passes through without the
  256 KiB cap.
  The shared rule lives in `crates/labby/src/mcp/upstream.rs`
  (`upstream_rpc_error`).
- **`-32020` header mismatch** reaches the client only after the pool's single
  header-refresh retry also failed; it then passes through.
- **`-32022` unsupported protocol version stays Labby's own** (`kind:
  upstream_error`). It concerns the version Labby negotiated with the
  upstream, not the client's session with Labby; passing it on would ask the
  client to renegotiate a session that works.
- **Labby-originated pool errors** (the pool's own exposure denial, which is a
  `-32601`) carry `data["ai.dinglebear.labby/origin"] = "gateway"` and keep
  Labby's envelope. The key is not stripped from upstream errors, so it marks
  a Labby error only on paths where the pool created the error.
- **Resource not-found** is re-expressed as `-32002` with the upstream's
  message and data, plus `data["ai.dinglebear.labby/resource_not_found"] =
  true` when `data` is an object or absent. rmcp then answers each session
  with its version's code: `-32602` on 2026-07-28 or later, `-32002` before.
  An upstream's `-32002`, and a `-32602` in the spec's not-found shape
  (`data.uri` plus a "not found" message), both count as not-found
  (`resource_errors::is_resource_not_found`). The stdio bridge applies the
  same reshaping to the daemon's answer for its own client.
- **Labby adds context only under Labby-namespaced keys inside `data`**, and
  never changes a passed-through code or message.
- **Project-exact routes keep redacted envelopes.** Tool, resource, prompt and
  completion calls routed through a tenant project (`tool_execution`,
  `resource_execution`, `prompt_execution`) still report only a stable kind
  and code, so one tenant's upstream text never reaches another caller.
- **Code Mode keeps its own envelope** for upstream errors
  (`mcp_error_data_kind`), with its own redaction.

## Circuit Breaker And Completed Tool Errors

A completed MCP result with `isError: true` proves the upstream protocol
connection worked. Such results come back with `content`, `structuredContent`
and `_meta` unchanged; Labby only adds its contract under
`_meta["ai.dinglebear.labby/error"]` (`tool_execution` origin) and the
[URI prefix](../services/UPSTREAM.md#addresses-of-resources) on resource blocks. They **never** count toward the upstream circuit
breaker or health state. The same holds for a valid JSON-RPC/MCP `ErrorData`
rejection (`CapabilityCallError::Mcp`): a well-formed protocol error proves the
peer is reachable, so the pool records a breaker **success** for it. Only a
transport-class failure — no completed result and no valid MCP error — records
a breaker failure, except an HTTP 429, which keeps the connection and records
a connect hold instead (see
[Rate limits](../services/UPSTREAM.md#rate-limits-http-429)). A relayed request
that a hold keeps from connecting was never sent. It fails as
`CapabilityCallError::RateLimited`, surfaced as `rate_limited` with the
`retry after N s` wait.

**The upstream pool owns health accounting.** `timed_capability_call`
(`crates/labby-gateway/src/upstream/pool/capability_call.rs`) and
`call_tool_relayed` (`.../pool/relay.rs`) record success/failure for every call
that reaches an upstream. Surfaces layered above them — notably the MCP
upstream proxy in `crates/labby/src/mcp/call_tool_upstream.rs` — must **not**
call `record_failure`/`record_success` for those outcomes: recording again
double-counts transport failures (halving the effective
`CIRCUIT_BREAKER_THRESHOLD`) and flaps a healthy upstream toward `Unhealthy` on
a caller mistake. The one exception is the pooled not-connected (`None`) arm,
where `acquire_peer` only logs and records nothing.

`CapabilityCallError` is also the kind-fidelity carrier: Code Mode and the MCP
proxy both classify a `Mcp` rejection through
`labby_gateway::upstream::tool_error::mcp_error_data_kind`, so an upstream
`invalid_params` surfaces as `invalid_param` on both surfaces rather than a
generic `upstream_error`. Transport-shaped classes keep the string classifier
so the `oauth_needs_reauth` refinement below is preserved.

## HTTP Mapping

`ApiError` is the local axum wrapper around `ToolError`. Broad mapping rules:

- `bad_request` (a protected MCP route got a body that is not JSON): 400;
- authentication failure, including `oauth_needs_reauth`: 401;
- `unknown_action`, `unknown_subaction`, `unknown_instance`, and
  `oauth_state_invalid`: 400;
- forbidden scope/action, including `oauth_scope_upgrade_required` and
  `permission_denied`: 403;
- unknown resource, including `tool_not_found`: 404;
- conflict/restart/stale/setup state, including `oauth_account_ambiguous`,
  `oauth_client_mismatch`, `oauth_shared_credential_protected`,
  `access_setup_required`, `stale_document`, `stale_catalog`,
  `browser_call_capacity_exhausted`, and `authority_changed`: 409;
- invalid input (including `invalid_cursor`), confirmation, SSRF, path validation,
  or a completed tool failure (`tool_error`, `tool_failed`): 422;
- payload limits, including `result_too_large`: 413;
- rate/queue limits: 429;
- upstream gateway failure, including `protocol_error`, `renderer_crashed`, and
  `worker_crashed`: 502;
- service unavailable, including `unavailable`, `webmcp_unavailable`, and
  `upstream_credential_missing`: 503;
- timeouts: 504;
- unknown/internal kind: 500.

A `/v1` request that Labby cannot read gets the same envelope: 422 with kind
`validation_failed` for malformed JSON, a missing or mistyped field, a missing
`Content-Type: application/json` or an unusable query string, and 413 with kind
`content_too_large` for a body over the route's limit. The extractors in
`crates/labby/src/api/extract.rs` do this; use them instead of the framework's
own, which answer in plain text.

MCP and CLI retain the same serialized error envelope even when HTTP assigns a
status code.

`permission_denied` and `result_too_large` are shared by several producers, and
the status is the same for each. `permission_denied` also comes from the Code
Mode `state` and `git` providers when they refuse a path (a symlink, a
credential-like name, Labby's own metadata) and from an upstream that names it
for its own tool; like `forbidden`, it is a terminal refusal, so it is 403 and
not a server fault. `result_too_large` also comes from a Code Mode call whose
result exceeds the per-call limit; like `response_too_large`, it is 413, and the
operation may already have completed.

The match in `crates/labby/src/api/error.rs` is authoritative: classification in
the shared recovery vocabulary does not automatically add an HTTP mapping.
For example, unmapped `auth_required`, `call_budget_exceeded`, and
`runner_settlement_timeout` currently fall through to 500. Do not infer an HTTP status
from a kind's wording or retry advice.

### Upstream HTTP errors during lifecycle discovery

The outbound HTTP adapter is a separate boundary from `ApiError`. For a failed
`server/discover` request, HTTP 401, 403, 429, and 5xx remain transport failures
and cannot trigger a legacy lifecycle downgrade, even if their JSON body looks
like a method-not-found error. Other eligible JSON error responses may have
their ID rebound to that discover request; ordinary RPC errors still require
the matching request ID. An HTTP 429 stays a transport failure for every method,
whatever its body, so that it can
[hold connects](../services/UPSTREAM.md#rate-limits-http-429). Existing authentication and session-expiry handling
remains ahead of this fallback. Non-protocol error bodies are reduced to
sanitized transport diagnostics rather than echoed. See
`crates/labby-gateway/src/upstream/http_client.rs` and `pool/lifecycle_compat.rs`.

### Upstream HTTP 400/422 on ordinary requests

An HTTP 400 or 422 answering an ordinary request (anything but `initialize`,
`server/discover`, and notifications) means the upstream refused that request,
typically because the arguments do not match the tool's input schema. The HTTP
adapter turns it into a JSON-RPC `invalid_params` error for the pending request
instead of a transport failure, so it surfaces as `invalid_param` with
`revise_and_retry`, records a breaker success, and does not evict a
subject-scoped connection. A JSON-RPC error body with a null or absent `id` is
re-correlated with its own code and message; any other JSON body contributes
only a sanitized, bounded `error.message`/`message`/`detail` string, and
non-JSON bodies are never echoed. Bodies carrying a session or lifecycle hint
(for example `no valid session id`) keep the transport-failure shape so session
recovery and compatibility negotiation still see them.

## Logging And Redaction

Caller-fixable errors log at WARN. Internal failures requiring operator action log
at ERROR. Error messages must not include bearer tokens, OAuth codes, provider
credentials, full secret environment values, or unredacted sensitive paths.

Upstream-controlled error text is sanitized (control/bidi characters stripped,
prompt-injection markers removed, secret-like segments redacted, length
bounded) before it enters any envelope, log, or the Code Mode sandbox; capped
text ends with a ` …[truncated]` marker. See
`labby_runtime::agent_error::sanitize_error_text`.

## Removed Error Vocabularies

Error kinds used only by ACP, Registry installers, Marketplace artifacts,
Fleet/node transport, Deploy-product, or retired Stash surfaces must be removed with those
features, including stale status-mapping tests. Their historical definitions
remain in Git history.
