---
title: "MCP 2026-07-28 Conformance"
created: "2026-07-30"
updated: "2027-01-02"
---

# MCP 2026-07-28 Conformance

This page shows how well Labby follows the MCP specification, and how that is tested.

Labby targets the `2026-07-28` MCP protocol through the immutable rmcp Git
revision recorded in `Cargo.toml` and `Cargo.lock`.
The gate verifies that production dependency exactly, exercises Labby's real
authenticated `/mcp` boundary, runs the matching upstream rmcp fixture, and
covers Labby-native gateway and multi-hop scenarios. Dated protocol, extension,
and native-product results are reported separately so fixture coverage cannot
hide a product regression or inflate the dated-protocol score.

Labby has simultaneous protocol roles, and the evidence keeps them distinct:

- over Streamable HTTP, Labby is an MCP protected resource and runs an inbound
  OAuth authorization server for clients such as ChatGPT;
- as a gateway, Labby is an OAuth client of protected HTTP upstream MCP
  servers;
- over stdio, downstream credentials come from the local environment or the
  already configured gateway runtime. Stdio is not itself an HTTP OAuth
  transport, although `labby mcp` may start OAuth for an HTTP upstream and
  receive its callback on a process-local loopback listener.

An assertion about one role is not accepted as evidence for another role.

## Reproducible Pins

| Component | Pin |
|---|---|
| MCP protocol | `2026-07-28` |
| Labby rmcp dependency | fork `3.17.1`, Git revision [`0f8da88f5df36ae3c32d2f8d42f4b45569bae11b`](https://github.com/dinglebear-ai/rust-sdk/commit/0f8da88f5df36ae3c32d2f8d42f4b45569bae11b) |
| rmcp conformance fixture | stock upstream `3.7.0` |
| rmcp fixture tag commit | `5d6a11f2ae022f513aec0f6e0f10f89a57891a7f` |
| MCP conformance package | `0.2.0` |

The stock upstream fixture and Labby's fork are intentionally distinct pins.
The 3.7.0 fixture does not read `STATELESS`; its default legacy-session support
is not evidence for Labby's stateless HTTP boundary. The real-product HTTP
oracles separately exercise Labby's request-scoped cancellation and validation.

Run the complete gate locally with:

```bash
scripts/ci/mcp-conformance.sh
```

The script verifies the exact production Cargo dependency and matching upstream
fixture tag commit, installs the JavaScript conformance dependency once, builds
a fresh Labby binary, and then runs:

1. a Labby-native client -> root Labby -> middle Labby -> synthetic leaf chain
2. authenticated stateless Labby HTTP checks, with a durable fixture owner
3. official tool ordering, cache hints, and Skills server scenarios against Labby
4. frozen `--requirements 2026-07-28` server and client runs
5. expanded server and client suites for that wire version, including new schema checks
6. Tasks and Skills server extension scenarios against the stock fixture
7. legacy `2025-11-25` session lifecycle and SSE retry scenarios
8. client authorization extensions against the stock SDK client
9. client authorization extensions against the exact production fork, with a strict baseline of the scenarios stock rmcp also fails
10. official Skills client scenarios against Labby's production gateway
11. the direct stdio proxy probe

The frozen requirement runs report optional and post-release failures without
failing their exit status. Separate expanded and extension runs enforce those
results with strict baselines. This prevents a frozen release score from hiding
new regressions.

The official CLI has no server authorization-header option. A task-local,
loopback-only HTTP relay adds the fixture bearer credential; requests still
cross Labby's production authentication and access middleware. It forwards
protocol headers and error responses without interpreting MCP results. The
relay bounds request/response sizes and deadlines and stops when the checks end.

The Skills client driver connects a real Labby stdio gateway to the official
HTTP fixture. Listing must not fetch files. The three negative cases attempt to
load a manifest with an invalid digest, size, or frontmatter, then request a
supporting file only if Labby accepts the manifest. Verification stays in the
production provider; the driver contains no duplicate verification logic.

Skills server checks use Labby's populated embedded catalog. A wholly skipped
listing, manifest, or directory scenario fails the native evidence gate. The
native fixture must run all six directory assertions and both manifest
metadata assertions successfully. Native Skills manifests appear in
`resources/list` with their authored names and descriptions; listing does not
cold-discover Skills-only upstreams. Resource cursors recheck the current caller,
Team, project, route, and visible manifest URI set before replaying a snapshot.

Directory support is conditional: modern discovery advertises it only when
Skills and Resources are offered and no enabled, route-visible upstream proxies
Skills. Each request rechecks that guarantee. Native directory pages use the
captured authorized manifest, with bounded direct children and cursors bound to
visibility and manifest contents. Proxied Skills remain listed and readable;
the route does not advertise directory support for those namespaces.

Reports are written under `target/mcp-conformance/`. Known dated fixture gaps
use the strict `tools/verification/conformance/expected-failures-dated.yaml` baseline, while
experimental extension gaps use
`tools/verification/conformance/expected-failures-extensions.yaml`. An unexpected failure or an
expected failure that starts passing both fail CI.

## Labby-Native Multi-Hop Matrix

The `mcp_multihop_conformance` driver launches production Labby transports
with isolated configuration:

```text
MCP client -> root Labby (stdio) -> middle Labby (authenticated HTTP) -> leaf MCP server (stdio)
```

Middle and root are warmed through Labby's real `gateway.reload` lifecycle,
not by test-only pool mutation. Each child process sets an absolute
`LABBY_HOME` to its isolated temporary root; the working directory does not
participate in configuration discovery and cannot shadow the fixture. The leaf publishes more than one page
of every catalog family so the chain proves ownership and pagination beyond the
first page.

| Scenario | Multi-hop assertion |
|---|---|
| Discovery | Root negotiates `2026-07-28` and identifies itself as Labby |
| Tools | 75 late-page tools plus an MRTR tool survive both gateways |
| Tool calls | A late-page tool runs through root and middle with its arguments intact |
| MRTR | `input_required` remains first-class through both gateways |
| Tasks | Create, get, update, and cancel route through both gateways; gateway IDs remain stable and task-status notifications are translated and delivered before an overtaking response can tear the request down |
| Progress | Progress tokens and messages survive both gateway hops in upstream wire order; the driver observes order at the raw client transport rather than concurrent callback completion order |
| Cancellation | A downstream cancellation traverses root -> middle -> leaf, where the leaf observes it |
| Prompts | 70 prompts aggregate; a late-page prompt can be fetched |
| Resources | 70 resources aggregate; nested gateway URIs remain routable on read |
| Resource templates | 70 templates aggregate without flattening nested gateway namespaces |
| Completion | Completion against a nested resource template reaches the leaf |
| Subscriptions | Tool, prompt, and resource list changes plus an exact resource update cross both gateways; listing again shows the dynamically added catalog entries |
| Provenance | Labby stamps the responding server while preserving leaf identity and custom metadata |

The driver discovered and now guards a critical namespace rule: an upstream
resource URI is opaque. If middle returns
`lab://upstream/leaf/fixture://resource/069`, root shows
`lab://upstream/middle/lab://upstream/leaf/fixture://resource/069`. Each
hop removes only its own outer prefix. Flattening the inner prefix makes the URI
unroutable.

## Labby Product Contract

| Area | Labby posture | Regression evidence |
|---|---|---|
| Protocol lifecycle | Modern clients use stateless `server/discover`; legacy `initialize` is adapted only at the transport edge | discovery tests, bridge tests, and the multi-hop driver |
| Stateless HTTP | No `Mcp-Session-Id`; `NeverSessionManager`; JSON responses | HTTP lifecycle tests and rmcp dated suite |
| Unix-socket upstreams | the HTTP upstreams' client over a Unix socket; origin-form request targets; bounded JSON/SSE responses; HTTP-equivalent auth, lifecycle, cancellation, and graceful degradation | Labby adapter/connect/cancellation regressions |
| SEP-2243 headers | rmcp validates method/name headers before dispatch; Labby's HTTP and Unix adapters defensively replace stale method/name mirrors at the wire boundary | HTTP method/name header tests plus Unix adapter/wire tests |
| Request envelopes | Metadata, input responses, request state, cancellation, and progress association survive proxy routes | request-envelope tests and relay module |
| Cache hints | Merged lists carry the shortest `ttlMs` of the connected servers behind them (at most 30 seconds, 0 when one gives none); passed-on reads keep the server's `ttlMs`; other Labby lists and reads emit `ttlMs: 0`; always private scope; immutable embedded contracts use 60 seconds, private scope | tool, prompt, resource, and server serialization tests |
| MRTR | Tool, prompt, and resource intermediate results remain first-class; legacy sessions get them as legacy server-to-client requests, gated on declared capabilities | relay tests, multi-hop driver, and `mcp/legacy_input_tests.rs` |
| Legacy upstream client requests | A legacy upstream's `elicitation/create`, `sampling/createMessage` and `roots/list` during a relayed request become MRTR `input_required` rounds (single-use, caller-bound, expiring `requestState`) for 2026-07-28 clients and are forwarded to live legacy sessions; only servable capabilities are advertised, the rest get `method_not_found` (`-32602` for sampling with tools); pooled connections advertise and serve none | `labby-gateway` `pool/relay_input_tests.rs`, `pool/legacy_pooled_events_tests.rs` |
| Tasks | Upstream tasks use durable handles; Code Mode tool tasks (`labby:tooltask:`) are a second kind, whose run ends with its process and whose record does not; Code Mode waits for tasks of the servers it calls; current owner/route authorization on get/cancel; retained upstream relay still required | task routing, durable-store, registration-race, and relay task-status regressions |
| Subscriptions | Labby consumes upstream listen streams, and a legacy upstream's notifications and `resources/subscribe` on its pooled connection, and forwards subscribed list/resource notifications, to modern listeners and to persistent legacy sessions | upstream subscription, peer fanout, legacy session and `pool/legacy_pooled_events_tests.rs` tests |
| Resource subscriptions | Labby acknowledges only exact URIs an upstream accepted, its own live documents such as `lab://gateway/status`, and well-formed File Stash addresses over HTTP; a Stash listener hears only of files it can read, or could until the change | subscription filter tests, `mcp/file_stash/changes_tests.rs` |
| Progress and cancellation | Request IDs and progress tokens are translated per relay connection; a Code Mode call on a shared pooled connection hears only its own progress (see [Progress during a run](../dev/CODE_MODE.md#progress-during-a-run)); cancellation targets the actual upstream request | relay connector/route tests plus the multi-hop driver |
| Provenance | Ordinary results identify Labby and preserve distinct upstream server identity under `ai.dinglebear.labby/upstreamServerInfo` | provenance unit test and multi-hop driver |
| Error fidelity | Tool error classification is observational; `isError` content, structured content, and metadata pass through unchanged (Labby adds only `_meta["ai.dinglebear.labby/error"]` and the URI prefix below); upstream JSON-RPC errors on tools, resources, prompts, completion and Tasks keep code, message and data; `-32022` and Labby's own routing/limit failures keep Labby envelopes | upstream normalization tests, `call_tool_upstream` proxy tests, `mcp/upstream_error_passthrough_tests.rs`, routed task tests |
| Resource links | `resource_link` and embedded `resource` URIs in upstream tool results, prompts and completed tasks get the prefix `resources/list` uses, so a client can read them; `ui://`, web and `data:` URIs, and ones no caller could read, stay as sent | `mcp/upstream_resource_links_tests.rs`, `labby-gateway` `pool/resource_links_tests.rs`, completed-task delivery test |
| Resource not-found | `-32602` on 2026-07-28 sessions, `-32002` on legacy sessions, for Labby's own and an upstream's not-found alike; the stdio bridge reshapes for its own client | `mcp/upstream_error_passthrough_tests.rs`, `resource_errors` and bridge tests |
| Upstream extensions | Visible upstreams' extension and `experimental` keys are advertised (route-scoped, agreed settings only, Labby-owned keys win); client keys reach upstreams on relay and pooled paths; non-Labby methods route to the single declaring upstream or need `_meta["ai.dinglebear.labby/upstream"]`; extension notifications reach only clients that declared the extension, tagged with the upstream | `labby-gateway` `pool/extensions_tests.rs`, `mcp/extension_proxy_tests.rs` (HTTP, relay, pooled, bridge) |
| Events list changes | The root route declares Events `listChanged: true`, accepts the `eventsListChanged` listen filter only where it offers Events, and sends `notifications/events/list_changed` when a shared-connection upstream declaring Events connects, goes away or announces a change; the stdio bridge relays it | `mcp/agent_events.rs` (`events_list_changed_reaches_modern_listeners_that_opt_in`), `labby-gateway` `pool/events_tests.rs`, `mcp/bridge.rs` tests |
| Auth and scope step-up | Labby owns inbound OAuth 2.1 policy, CIMD, RFC 9207 issuer binding, revocation, client credentials, ID-JAG exchange, and RFC 9728 challenges | dated client suite plus Labby auth contract tests |

### Lifecycle compatibility

Labby's internal contract is stateless `2026-07-28` discovery. A legacy
`initialize` request is accepted as an edge adapter for existing hosts: Labby
records the peer information and returns the negotiated legacy version without
changing internal request handling or creating a resumable session.

A legacy session on a persistent transport (standalone stdio, the stdio bridge)
receives `notifications/*/list_changed` through the same fan-out as modern
subscribers, and standalone stdio also serves `resources/subscribe`. Stateless
HTTP withholds every push capability from legacy sessions. A legacy session
that hits MRTR `input_required` is answered through `elicitation/create`,
`sampling/createMessage` or `roots/list` on the session and the request is
retried with `inputResponses` and `requestState`; without the declared
capability the call fails with `-32021`. A legacy upstream that asks its
client mid-request is answered the other way round: see
[Legacy upstreams that ask the client](./MCP.md#legacy-upstreams-that-ask-the-client). See
[Resource Subscriptions](./MCP.md#resource-subscriptions) and
[Legacy Sessions And Client Input](./MCP.md#legacy-sessions-and-client-input).

### MRTR and tasks

Labby's own destructive actions return an MRTR `input_required` result with an
elicitation form. The client resubmits normal MCP input responses; Labby does
not replace this with a private confirmation protocol. Proxied upstream tools
get no Labby confirmation; see [MCP.md](./MCP.md#destructive-actions).

Code Mode tool tasks are of a second kind. A
tasks-negotiated `codemode` run that outlives `code_mode.task_after_ms` is
moved into rmcp's in-process `TaskManager` and returned as a
`labby:tooltask:<uuid>` handle bound to the creating credential and route.
The run cannot outlive the process, but its record is written before the handle
is returned: after a restart, deploy, or crash, `tasks/get` returns the finished
result, or a `run_interrupted` tool error that tells finished calls from
uncertain ones. Nothing is sent again. They advertise a 10-minute TTL; see
[Code Mode](../dev/CODE_MODE.md#after-a-restart). When an upstream
tool inside the run returns `input_required`, the prompt is forwarded to the
caller: as task `input_required` answered with `tasks/update` for
tasks-capable clients, or as an inline `input_required` result with an opaque
`requestState` for other `2026-07-28` clients. See
[Upstream input requests](../dev/CODE_MODE.md#upstream-input-requests). The rest of this
section describes upstream task handles.

For upstream tasks, Labby does not create a second task scheduler. An upstream task receives an
opaque, UUIDv4-backed gateway handle. Before returning `CreateTaskResult`, Labby
commits its native-task mapping and authorization metadata to
`$LABBY_HOME/task-routes.db`, then installs the live relay companion. Native-to-public
ID translation and early task notifications are published only after both routes
are ready. Missing storage, failed commits, expired metadata, and unusable owner
bindings prevent acknowledgement. This rejection does not prove that work already
accepted by the upstream was cancelled.

Every `tasks/get`, `tasks/update`, and `tasks/cancel` operation resolves the durable
record and checks the caller, route snapshot, allowed upstreams, expiry, and
creating configuration fingerprint. Wrong callers and stale route bindings receive
the same not-found response. The store contains native/public IDs, upstream and
OAuth-subject references, owner/route metadata, timestamps, a SHA-256 configuration
fingerprint, and TTL/poll hints. It contains no peers, access-token fields, task
results, or serialized upstream configuration. SQLite uses WAL, `synchronous=FULL`,
and owner-only file protection; malformed or unsupported schemas fail closed.

TTL is measured from the upstream task creation timestamp, not gateway
registration time. A null TTL remains unlimited. Changed retention hints must
commit before a successful poll advertises them. Admission is bounded to 4,096
routes globally, 256 per caller (including the unattributed caller group), and
32 pending store operations. Capacity exhaustion rejects new acknowledgements
rather than evicting unexpired tasks. Admission cleans at most 256 expired rows
per transaction. There is no task-route idle timeout or LRU eviction. If startup
cannot open the store, `task_routes_unavailable` appears in subsystem health:
synchronous gateway work can continue, but task creation has no in-memory fallback.

**Reconnect boundary for issue #771:** authenticated task peers are reacquired
from current trusted upstream configuration after pool replacement or process
restart. Recovery sends the original native task ID; it never replays task
creation. Each call supplies its current client capabilities, cancellation,
and deadline budget. Durable owner/route/configuration checks fence submission
and response publication. Credential revocation and configuration replacement
delete affected mappings, including routes with no live companion; same-owner
credential refresh retains mappings while retiring old peers. Shared Google
callbacks validate the client, signed ID token, verified email and configured
account before replacement can revoke routes. Epoch and generation authority
are rechecked under the lifecycle writer and provider persistence lock. Rejected
identity or stale authority performs no callback-owned credential replacement or
task revocation.
Failed durable
revocation reports an error and quarantines further task routing in that store.
Revocation intent is persisted before credential or configuration replacement.
On restart, pending intent is replayed before routes become available; reopening
fails if deletion still cannot complete. A successful rollback completes the
prepared revocation durably: affected mappings stay revoked, and unaffected task
routing becomes available. Failed rollback restoration or revocation cleanup
reports that failure and keeps task routing quarantined until successful
reconciliation or restart. Task
route schema version 3 migrates versions 1 and 2 without discarding unaffected routes;
older binaries reject the new schema rather than reopening it unsafely.
Before upgrading, retain a SQLite-consistent backup and check schema version,
`PRAGMA integrity_check`, route counts, and pending revocation counts. Prefer a
forward fix when rolling back code: restoring an old database after credential
revocation or configuration replacement can restore obsolete task authority. A
restore requires reconciling those changes before serving routes.

Task input requests and terminal payloads remain upstream-owned and are fetched
through the same authorized route after restart. Reconnectable task subscriptions,
terminal-state garbage collection, and the full issue #771 transport matrix remain
outstanding. The task subscription draft requires task-ID subscription APIs absent
from the pinned RMCP revision and is not part of this reconnect implementation.

Focused checks, run from the repository root with its pinned Rust toolchain:

```bash
cargo test -p labby-gateway upstream::pool::task
cargo nextest run -p labby-gateway --all-features
cargo clippy -p labby-gateway --all-features --all-targets -- -D warnings
```

Request-scoped relay connections intercept progress and task-status
notifications at the upstream transport's sequential receive boundary and
commit them to one bounded FIFO before any later response can be returned to
rmcp. This is intentionally below `ClientHandler` callbacks: rmcp may cancel and
re-poll `Transport::receive()` and may run notification callbacks concurrently.
Queuing immediately after wire consumption makes delivery cancellation-safe,
preserves progress wire order, and prevents a task response from closing the
downstream request while an earlier `Working` notification is still in flight.

### Cache and subscriptions

Catalog-derived responses are dynamic and private:

```json
{
  "ttlMs": 0,
  "cacheScope": "private"
}
```

Labby establishes upstream `subscriptions/listen` streams, consumes list and
resource updates, and publishes normalized events to downstream subscription
sinks. Downstream acknowledgement is filtered to notification categories and
resource URIs Labby can actually deliver. Protected-route scope remains applied
when notifications fan out. A tool-list change first re-lists the exact named
upstream and atomically replaces that upstream's cached tools before peer-visible
contracts are evaluated. Both long-lived subscription streams and request-scoped
relay connections publish through this refresh path.

### Multi-hop cancellation

Stateless HTTP sessions cannot use transport-local request IDs to correlate a
cancellation reliably across gateway hops. Labby therefore attaches an opaque
relay token to the proxied request and sends an acknowledgement-bearing custom
JSON-RPC request using `MCP_RELAY_CANCELLATION_REQUEST_METHOD`. A negative
acknowledgement is retried within a bounded delivery window after the upstream
request ID is published. Standard MCP cancellation remains the compatibility
fallback for peers that do not understand the relay request.

### OAuth extensions and scope step-up

Labby's inbound authorization server supports authorization-code flow,
refresh-token rotation and revocation, and the optional MCP OAuth client
credentials extension. Machine clients are preregistered out of band and may
authenticate with `client_secret_basic` or RFC 7523 `private_key_jwt`;
assertions are audience-bound to `/token` and replay-protected.

For an upstream URL with a path, protected-resource discovery tries the three
MCP candidates in this order: `/.well-known/oauth-protected-resource/<path>`,
`/<path>/.well-known/oauth-protected-resource`, then the origin-root
`/.well-known/oauth-protected-resource`. Authorization-server discovery keeps
the selected issuer path and tries RFC 8414 metadata, path-scoped OIDC metadata,
then the issuer-path OIDC form. Published `issuer` values are compared exactly;
address origins must match the issuer origin or explicitly configured
`additional_endpoint_origins` (including split-origin providers such as Google).

Trusted enterprise issuers may be configured for enterprise-managed
authorization. Labby validates `oauth-id-jag+jwt` assertions against pinned
inline or HTTPS JWKS and enforces issuer, audience, client, resource, scope,
expiry, and one-time `jti`.

The expected-failure entries for enterprise-managed authorization, DPoP,
DPoP nonce, and WIF JWT-bearer belong only to the independent stock upstream
fixture. Its client rejects these scenario names before sending OAuth requests.
A separate production-fork extension gate runs all six authorization extensions
against `expected-failures-production.yaml`, which lists `auth/dpop`,
`auth/dpop-nonce` and `auth/wif-jwt-bearer`. It builds the client from the exact production SDK Git
revision and runs after the stock client, preserving the stock server fixture
and reporting both implementations separately.

The fork is stock 3.17.1 plus [four patches](./RMCP.md#fork-compatibility),
none of them for authorization, so its conformance client
fails `auth/wif-jwt-bearer` like stock does. Labby builds workload JWT-bearer
grants itself in `machine_jwt_bearer.rs`. Labby also does DPoP itself, for both
directions, in `labby-auth`'s `dpop.rs` and `upstream/dpop.rs`, so the SDK client
keeps failing `auth/dpop` and `auth/dpop-nonce`. There they
test the SDK; `scripts/ci/mcp_dpop_conformance.py` runs them against Labby. See
[DPoP conformance](#dpop-conformance).
Labby offers workload grants through its existing unattended, caller-scoped
credential lifecycle. Labby's gateway OAuth client is a bearer client unless the experimental DPoP
setting is on. These outbound
fixtures do not qualify Labby's inbound authorization server.

### DPoP conformance

`scripts/ci/mcp_dpop_conformance.py --labby <binary> --output <dir>` grades a
production `labby serve` with `[mcp.extensions.dpop]` on. Every check must pass.

| Scenario | What it grades |
| --- | --- |
| `auth/dpop`, `auth/dpop-nonce` | Labby signs in to the runner's server and calls its tool from Code Mode, with and without nonces |
| `auth/dpop-server-validation` | How `/mcp` checks bound tokens and proofs. Labby asks for no nonce, so that check is skipped |

The runner is conformance pull request 395, pinned in `extensions/pins.json`
with `extensions/dpop-runner.patch`. The patch puts the runner's authorization
server on the address of its MCP server, because Labby refuses one on another
loopback address, and gives the tokens it mints the claims Labby requires. The
runner signs them with the key of the Labby under test, which the script made.

The runner's authorization-server scenario needs a person to sign in with a real
login provider, so CI does not run it. `labby-auth`'s `dpop/server_tests.rs`
covers what it checks.

### Authorization requirement denominator

[`tools/verification/conformance/auth-requirements.json`](../../tools/verification/conformance/auth-requirements.json)
is the concise requirement-family summary for MCP `2026-07-28` authorization
and the OpenAI plugin authentication requirements used by ChatGPT. The fixed,
exhaustive denominators are maintained separately in the MCP and OpenAI
normative matrices described below. Each summary row records an authoritative
URL, paraphrase, applicability, implementation evidence, stable test ID, and
status. `scripts/ci/test_auth_spec_matrix.py` rejects missing, duplicate,
unevidenced, or non-authoritative rows. `gap` and `partial` are explicit
follow-ups, not passing conformance claims.

OpenAI rows use `scripts/ci/openai-auth-conformance.sh OAI-AUTH-NNN` as their
requirement-specific executable evidence. Running the script without an ID
runs the complete OpenAI authentication denominator in CI; `--list` prints the
stable IDs. The focused checks cover discovery and authorization-server
metadata, tool descriptor security declarations and their compatibility
mirror, MCP result challenges, per-request token validation, public-route
401/403 challenges, DCR advertisement parity, and refresh/revocation drills.
`OAI-AUTH-011` derives its denominator from the generated HTTP route inventory
and the live registered MCP services/actions. Every mounted customer-specific
or write HTTP route is probed behind the shared authentication layer;
runtime-conditional entries must remain explicitly classified. Every MCP
service advertises the canonical OAuth scope, and every action's admin
requirement is checked against its `ActionSpec` before dispatch. A newly
inventoried route, registered service, or action therefore fails CI until its
authentication exposure is explicitly classified.

[`openai-auth-normative.json`](../../tools/verification/conformance/openai-auth-normative.json)
records the reviewed 2026-11-26 guide digest and 36 stable clause dispositions.
The original 21 clause IDs retain their evidence. Thirteen additional
multi-account/profile clauses are explicitly conditional: Labby does not
designate a built-in tool with `_meta["openai/profile"]: true`, so their profile
identity, schema, declaration and response obligations are marked not applicable,
rather than passing implementation claims. The guide allows multiple connections
without a profile tool; this optional feature is not required for OAuth linking.
If Labby designates such a tool later, those dispositions must be reconsidered
and backed by behavioral evidence for credential scoping and stable identity.
The reviewed source contains 42,643 bytes; all earlier excerpts remain
present. No hash-verified previous capture was available, so this review does
not claim an exact historical text diff. The lifetime clause covers persisted
public DCR client reuse across database reopen and expired-token cleanup; these
registrations issue no client secret. The issuer-identity clause requires the
authorization-server metadata `issuer` and every protected resource
`authorization_servers` entry to be the same exact string, because hosts compare
them without normalization; both documents derive it from one helper, and tests
compare the published documents directly. Default mode advertises
RFC 9207 issuer binding and returns the exact issuer. Explicit Codex issuer
compatibility mode disables that advertisement and omits the response issuer;
it does not claim stable-callback eligibility through issuer identification.
`refresh_openai_auth_denominator.py --check` fetches the live guide in the
nightly and manually dispatched CI runs. It fails when any retained clause
excerpt is missing; a digest change with every excerpt intact (an added example
or formatting edit) is a workflow warning that asks for a re-review and
re-capture, so routine guide edits do not fail the nightly. `--strict` also
fails on digest-only drift. Pull requests and main pushes skip that fetch, because an
upstream edit to the guide is not caused by the change under review; they still
run the requirement-specific OpenAI auth suites. `--source-file <captured-guide>`
applies the same checks offline to reviewed bytes; it does not establish that the
live guide is unchanged or run the requirement-specific auth suites.

The independently generated
[`tools/verification/conformance/mcp-auth-normative.json`](../../tools/verification/conformance/mcp-auth-normative.json)
preserves every normative-keyword occurrence in the official Authorization,
Authorization Server Discovery, Client Registration, and Authorization
Security Considerations Markdown pages. At the 2026-08-30 refresh this is 132
requirements: 82 `MUST`, 11 `MUST NOT`, 37 `SHOULD`, and 2 `SHOULD NOT`.
`scripts/ci/refresh_mcp_auth_denominator.py` refreshes that snapshot directly
from the four official primary-source URLs; the structural CI test prevents a
summary matrix from silently becoming the standards denominator.

The canonical disposition is 128 applicable passing rows and four explicit
product-boundary exclusions. Client Registration rows 004–007 describe an MCP
OAuth client that elects CIMD and hosts its own HTTPS client metadata; Labby is
the authorization/resource server validating inbound CIMD, not such a client.
`scripts/ci/mcp_auth_normative_conformance.py` resolves every stable row ID to
one or more called focused assertions. Direct rows name exact behavioral tests.
Broad summary clauses instead use `subordinate_row_ids`: an explicit, acyclic
aggregate-evidence graph whose leaves are direct tests or justified
not-applicable role branches. Aggregate rows may not also claim direct tests,
and CI rejects unknown, duplicate, self-referential, cyclic, or unresolved
subordinate mappings.
`scripts/ci/publish_mcp_auth_disposition.py` reproducibly publishes the reviewed
row mappings from `tools/verification/conformance/mcp-auth-coverage-manifest.json` without changing
the frozen primary-source denominator. Every manifest entry binds the extracted
source-clause digest, asserted obligation, executable assertions, and evidence;
the publisher contains no numeric-range promotion logic.

`scripts/ci/refresh_mcp_auth_denominator.py --check` re-downloads the four frozen
official pages and verifies their digests and extracted clauses. SDK-level auth
and custom-response tests run against Cargo's exact immutable rmcp Git checkout,
resolved from locked workspace metadata. Labby therefore keeps no copied rmcp
source tree or parallel vendor-provenance policy in this repository.

### Rollout and Inspector verification

Before an auth change is rolled out, run the normative and OpenAI denominators,
the repository auth gates, and the backup/restore drill documented above. In a
staged instance, verify unauthenticated discovery, a `lab:read` challenge and
catalog read, execution step-up, refresh, revocation, and a denied destructive
call from a client without elicitation. Use the Code Mode Inspector only as an
admin observability aid: it may confirm the authenticated subject's visible
catalog and structured failures, but it is not a substitute for the executable
wire assertions and must never display bearer tokens, OAuth codes, or provider
credentials.

### Event stores and disconnect

The hosted Labby address is intentionally stateless. It uses
`NeverSessionManager`, so there is no server-side resume cursor or disconnect
cleanup contract. Event-store examples remain validated by the pinned rmcp SDK
harness; a durable event-store deployment would be a separate mode.

## Extension Scenarios: Events, Server Cards, File Uploads

The released conformance package does not ship scenarios for MCP Events
(SEP-3415), Server Cards (SEP-2127) or File Uploads (SEP-3635) yet. The
official scenarios live in open `modelcontextprotocol/conformance` pull
requests, and `tools/verification/conformance/extensions/pins.json` pins each
runner to a commit: Events from #541 (which carries #521's server suites),
Server Cards from #605, and File Uploads from #635.

Run the gate locally after building Labby with all features:

```bash
python3 scripts/ci/mcp_extension_conformance.py --labby target/debug/labby \
  --output target/mcp-extension-conformance
```

The driver builds each runner at its commit and starts the official reference
upstreams:

- the MCP TypeScript SDK's own Events conformance fixture, vendored unchanged
  in `extensions/events-fixture/events.ts` (its `SOURCE` file records the
  commit), with its `events_conformance_*` control tools;
- the File Uploads fixture that ships with the files runner.

A production `labby serve --mcp-events` proxies both, with `LABBY_PUBLIC_URL`
on a loopback relay that adds the bearer credential and streams responses as
Labby writes them, so push streams and the Server Card's `remotes` behave as
they would for a real client. Every scenario runs against Labby's root `/mcp`.

The comparison is per check, not per scenario, against
`extensions/expected-failures.json`: an unlisted failure fails CI, a listed
check that starts passing fails CI as a stale entry, and every entry states why
it fails. The current entries fall into six groups:

| Group | Why the check cannot pass here |
|---|---|
| Labby's own event types | The scenarios grade the first type offering a mode, `labby.notification.created`, which the fixture's controls cannot drive |
| Gateway naming | Labby lists upstream types as `{upstream}/{name}`, while the fixture's controls speak the upstream's own names |
| Missing `Mcp-Name` | Labby accepts a missing header on its own `events/*` requests on purpose, because current rmcp clients omit it |
| Webhooks | Labby delivers only to `https` addresses on public addresses, and the runner's receiver is loopback `http`, so no webhook delivery check is graded here; webhook delivery is covered only by Labby's own tests |
| Silent upstream changes | The fixture adds an event type without declaring `listChanged`, so Labby, which relays an upstream's own list changes, never hears of it |
| File Uploads | The pinned runner reads upload requests only in the older `upload_required` shape, while Labby answers in the current draft's `input_required` shape |

Server Cards pass every check, including the card-versus-`server/discover`
consistency checks, which is why Labby's `serverInfo` carries the same title,
description and website as its card.

Move a runner to the released package once its scenarios ship there.

## Written Scenarios: Filesystems

The Filesystems draft has no runnable suite, only written steps for write conflicts
(`conformance/resource-operations-conflicts.md` at `386ba00`).
[`filesystem_conflict_conformance`](../../crates/labby/tests/filesystem_conflict_conformance.rs)
runs all three, `RO-CONFLICT-1` to `RO-CONFLICT-3`, with two connections to a real
Labby. Each runs against the Stash, and again through a second Labby that has the first
as a connected server. Replace it with the official suite once there is one.

## CI and Maintenance

The `MCP 2026-07-28 conformance` job is part of `ci-gate`. It runs as two
lanes, `auth` and `protocol`, on pull requests that change MCP, auth,
transport, Runtime, upstream, or pinned conformance inputs, and on every main
push and nightly run that changes Rust (see
[CI/CD: pull-request scope](../runtime/CICD.md#pull-request-scope-and-extended-suites)). JavaScript
dependency installation is serialized before scenarios start. The production
rmcp dependency and upstream fixture remain explicit pins even when they match;
adopt version changes together only after reviewing the dated fixture baseline,
and review the Labby-native matrix plus dated and extension baselines on every
update.

The separate `MCP upstream drift` workflow reports changes in the specification,
rmcp and every extension Labby follows since their pinned revisions. See
[CI/CD](../runtime/CICD.md) for where the pins live and when to move one.

Primary references:

- <https://modelcontextprotocol.io/specification/2026-07-28>
- <https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization>
- <https://developers.openai.com/plugins/build/auth>
- <https://developers.openai.com/plugins/reference>
- <https://github.com/modelcontextprotocol/rust-sdk/releases/tag/rmcp-v3.7.0>
- <https://github.com/modelcontextprotocol/conformance>
