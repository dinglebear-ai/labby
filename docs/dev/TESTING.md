---
title: "Testing"
created: "2026-07-30"
updated: "2026-12-25"
---

# Testing

This document is the canonical testing contract for Labby.

It defines:

- which layer owns which tests
- that implementation work must follow TDD
- the minimum required test coverage for new services
- what must be verified locally before claiming work complete
- what belongs in CI-safe tests versus live verification

## Goal

Testing must prove:

- shared behavior is correct
- surface adapters are aligned
- public contracts stay stable
- service integrations are observable and diagnosable
- destructive operations are not casually exercised

## MCP specification oracles

The dated MCP inventory under `tools/verification/conformance/mcp-spec-*.json` separates four
things: immutable specification sources, extracted normative requirements,
reviewed product applicability, and executable test oracles. An oracle is an
independent expected outcome checked against the implementation; extracting a
requirement or registering a test is not execution evidence.

`mcp-spec-sources.json` pins the upstream Git revision and source hashes.
`mcp-spec-requirements.json` is mechanically regenerated; do not edit its
wording or inferred metadata. `mcp-spec-schema.json` separately inventories
structural JSON Schema constraints, definitions, and local references. Both
extractors verify the pinned Git blobs, not merely the checkout's HEAD. The
current denominator contains 927 prose entries and 1,296 structural entries;
these are coverage obligations to review, not a count of unique protocol
features or passing tests. Product applicability belongs in
`mcp-spec-dispositions.json`, bound to each extracted requirement's hash.
`mcp-spec-oracles.json` maps exact tests to requirements and declares their
role, transport, and evidence level. A client unit test does not qualify a
server wire or actual-host requirement.

Given a checkout of the specification revision pinned in the source manifest:

```bash
just mcp-spec-check /path/to/specification
just mcp-spec-oracles /path/to/specification
just mcp-spec-compliance /path/to/specification
```

The first command checks extraction and reporter integrity. The second gates
all registered executable oracles while retaining uncovered requirements as
gaps. The third is the strict full-compliance gate: unreviewed applicability,
missing oracles, insufficient evidence scope, failed tests, and stale receipts
all prevent success. The current inventory is not fully mapped; a green
registered-oracle gate must not be described as full MCP compliance.

Receipts and reports live under `target/mcp-spec-compliance/`. They bind the
catalogs, actual worktree bytes, resolved Cargo dependencies (including dirty
external path dependencies), and Rust toolchain. CI prepares the complete
locked dependency graph with `cargo fetch --locked` before the reporter binds
it using offline Cargo metadata. Python oracles must execute
exactly one non-skipped unittest; Cargo oracles use exact nextest selectors
with zero tests treated as failure. Tests own fixture cleanup; the runner
additionally terminates the test process group on timeout. A receipt is local
test evidence, not a signed attestation or proof of all possible behavior.

## TDD Rule

Implementation work must follow test-driven development.

Rules:

- write or update the failing test first for the behavior being added, fixed, or refactored
- make the smallest implementation change that makes the test pass
- refactor only after the behavior is covered
- if true test-first sequencing is not possible, document the reason explicitly in the task or review note

This applies to:

- new service endpoints
- shared contract changes
- bug fixes
- refactors that change observable behavior

Pure docs changes are excluded.

## Test Layers

The test layers follow the owning implementation.

### 1. SDK Tests

Owned by `labby-apis`.

Purpose:

- request construction
- response decoding
- transport error mapping
- service client behavior

Rules:

- use mock HTTP where practical
- do not depend on real external services in CI-safe tests
- test shared HTTP behavior in `labby-apis`

### 2. Extracted Runtime Tests

`labby-gateway`, `labby-codemode`, `labby-runtime`, `labby-auth`, and the other
extracted crates own tests for their runtime contracts. Gateway pagination,
cancellation, OAuth lifecycle fencing, runner isolation, and shared error
serialization must be tested at those owners rather than only through product
dispatch. Use the owning crate's feature configuration and relevant regressions.

### 3. Shared Dispatch-Layer Tests

Owned by `crates/labby/src/dispatch`.

Purpose:

- operation matching
- param validation
- shared schema behavior
- client / instance resolution
- shared `ToolError` behavior

Rules:

- these tests must not require CLI, MCP, or HTTP protocol setup
- they must be the primary place to test shared product-surface orchestration

### 4. Surface Adapter Tests

Owned by `crates/labby/src/cli`, `crates/labby/src/mcp`, and `crates/labby/src/api`.

Purpose:

- CLI parsing and output behavior
- MCP envelope shape, help, schema, and elicitation behavior
- HTTP request extraction, status mapping, and response shape

Rules:

- do not re-test shared operation semantics here unless the transport changes them
- keep these tests focused on adapter behavior

### 5. Live Verification

Owned by the implementation task for the service or feature.

Purpose:

- confirm real integration behavior against a running service
- verify observability and operator-facing behavior
- catch mismatches between upstream docs and the real system

Rules:

- live verification is opt-in and environment-dependent
- destructive actions must not be exercised unless explicitly intended and safe

## CI-Safe Versus Live

### CI-Safe Tests Must Cover

- SDK behavior with mocks
- shared dispatch validation and error behavior
- MCP and HTTP envelope shape
- CLI parsing and machine-readable output behavior
- contract-level serialization and error shape tests

### Saved-snippet fixture tests

`labby snippet test <name>` and `--all` use offline sibling `.test.json`
fixtures by default. Missing fixtures fail; they never select live execution.
`--fixture` supplies a local JSON fixture, while the shared `snippets.test`
action accepts its contents as `fixture`. Real upstream execution requires
explicit `--live` / `live: true`.

The harness runs the production parser and isolated QuickJS subprocess with
synthetic `callTool` responses and native `codemode.batch`. It has no live
gateway or credentials. Tests check rule consumption, result assertions or
snapshots, and wall-clock/call/raw-output budgets; the CLI exits nonzero for a
failing report while preserving structured stdout under `--json`.

Coverage lives in `crates/labby-codemode/src/snippet/harness/tests.rs` and product
targets `snippet_fixture_runtime`, `snippet_harness`,
`snippet_harness_regressions`, and `snippet_triage_v2_regressions`. These are
CI-safe process-boundary checks, not proof of live schema compatibility or
upstream health. See [Snippet development and testing](SNIPPET_TESTING.md).

### Tests that need an operator's setup

A test that CI cannot run says so: it carries `#[ignore = "reason"]`, shows as
ignored in every report, and fails, not passes, when it is run without what it
needs. A test may return early for a missing variable only if a workflow, a
`scripts/ci` script or another test sets that variable.
`scripts/ci/test_environment_gated_tests.py` checks this for `LABBY_*` variables
in the repository-contract job.

`just test-integration` runs every ignored test, including those that another
test starts as a subprocess, so without each one's setup it fails. Run the one you
need by name. CI runs neither of these two:

**The browser extension's WebMCP lifecycle.** It installs `apps/chrome` in a real
Chromium, pairs it with a real gateway and calls page tools through it. The
extension needs access to all sites, which Chrome gives only on a person's click,
so no hosted runner can prepare it. Make the browser profile once, on a machine
with a display, from the checkout the test will run in (an unpacked extension's
identity depends on its path):

```bash
pnpm --dir apps/web install --frozen-lockfile
pnpm --dir apps/web exec playwright install chromium
cd apps/web
node -e '
  const {chromium} = require("playwright");
  const extension = require("node:path").resolve("../chrome");
  chromium.launchPersistentContext(process.argv[1], {channel: "chromium", headless: false,
    args: [`--disable-extensions-except=${extension}`, `--load-extension=${extension}`]});
' /absolute/path/to/profile
```

In that window open the extension's popup, enter `http://127.0.0.1:8765`, choose
**All eligible tabs**, save, allow the access Chrome asks about, and close the
browser. The test works on a copy of the profile:

```bash
LABBY_Q4_CHROMIUM_PROFILE_TEMPLATE=/absolute/path/to/profile \
  cargo nextest run -p labby --all-features --test webmcp_browser_qualification \
  --run-ignored ignored-only -E 'test(=installed_chromium_extension_qualifies_webmcp_lifecycle)'
```

`LABBY_NODE_BIN` names another `node`. Evidence goes to `target/q4-webmcp/`, or
to `artifacts/q4-webmcp` under `LABBY_E2E_RUN_ROOT`.

**A real ACP v2 agent.** The other ACP v2 tests use a scripted agent. This one
takes any script for `node` that serves ACP v2 on stdio, needs no further
arguments and asks one permission during its turn. The repository pins no such
agent, since v2 is a draft:

```bash
LABBY_TEST_ACP_V2_AGENT=/absolute/path/to/agent.js \
  cargo nextest run -p labby-agent-host --all-features --run-ignored ignored-only \
  -E 'test(a_real_v2_agent_completes_a_turn)'
```

### Live Verification Must Cover When Available

- at least one successful read-only path
- at least one failing path with the expected stable `kind`
- observability evidence for the path
- docs/coverage alignment with the actual implementation

## Required Minimums For New Services

A new service is not fully online until all of the following exist:

1. Tests at the owning runtime or SDK boundary for core behavior; local product
   services do not need an artificial `labby-apis` client
2. shared dispatch-layer tests for operation matching and validation
3. MCP registry and shared-dispatch tests for envelope and schema behavior
4. API adapter tests for status and JSON shape
5. CLI tests for parsing and machine-readable output where the service exposes CLI behavior
6. non-destructive live verification for CLI and MCP when a real instance is available
7. observability verification according to [OBSERVABILITY.md](./OBSERVABILITY.md)

## Required Minimums For Non-Service Refactors

If a change affects shared contracts such as:

- observability
- errors
- serialization
- dispatch
- CLI behavior
- MCP behavior
- API behavior

then the change must add or update tests at the layer where the contract actually lives.

Those tests must be introduced before or alongside the implementation change, not added as cleanup afterward.

## Destructive-Operation Rule

Destructive operations must be tested differently from read-only operations.

Rules:

- destructive behavior may be covered by unit tests or mocked integration tests
- destructive live verification is not required by default
- if destructive live verification is performed, it must be intentional, documented, and safe
- non-destructive paths must still be live-tested when the user asked for real verification

## Contract Tests

The following contracts must have focused tests:

- error kind stability
- MCP success and error envelope shape
- HTTP JSON error shape and status mapping
- shared operation schema projection
- observability field presence

These tests must be narrow and stable. They exist to prevent silent contract drift.

## Verification Before Completion

Before claiming work complete, run the smallest set of commands that proves the touched contract still holds.

Minimum expectation:

- the change followed the TDD rule above unless explicitly documented otherwise
- targeted tests for the touched files or contract
- crate-level tests for the touched crate when the change is non-trivial
- broader verification when the change affects shared infrastructure
- `just docs-check` when changing registry entries, action catalogs,
  `PluginMeta`, API route metadata, Cargo features, onboarding audit checks, or
  generated docs artifacts
- `just rustdoc-check` when changing public Rust APIs, Rustdoc, crate/module
  structure, examples, binaries, or anything referenced by intra-doc links
- `just rustdoc-audit` when reviewing public API documentation coverage; this
  reports historical missing-prose debt without blocking the strict correctness gate

Preferred runner:

- use `cargo nextest run` for crate-level verification
- use `cargo test` only when nextest is unavailable or you need a narrow one-off command that nextest does not cover cleanly
- for this repo, `cargo nextest run --manifest-path crates/labby/Cargo.toml --all-features` is the standard full-crate verification command

CI splits `crates/labby/tests/*.rs` across `labby-int-*` target shards. Many of
those binaries embed the same `live_labby` process-supervision harness. Shards
de-duplicate those internal support tests and execute them once through the
`live_process_harness` target. The CI nextest profile also reserves all local
test slots for process-owning integration binaries, so separate daemon/browser
fixtures cannot consume one another's readiness, cleanup, or timeout budgets.
This preserves the product deadlines the tests prove without trading flakiness
for inflated timeouts.

If tests were not run, say so explicitly.

## Agent host conformance

`crates/labby/tests/agent_host_conformance.rs` runs the official AHP client
against a real `labby serve` with scripted agents. Its roster names every
request, client action, notification and channel of the protocol version in use.
What Labby cannot do yet is a line in `agent_host_conformance/known-gaps.json`:
the case and words its failure has to contain. The test fails when a gap starts
to pass, so the change that closes a gap also takes out its line.

```bash
cargo nextest run -p labby --all-features --test agent_host_conformance \
  -E 'not test(live_labby::)'
```

CI runs it in a `labby-int-*` shard and prints the gaps that are left. One is
left, and only a change of AHP can close it: see "Settings that differ from
those the agent named before" in the [agent host's contract](../services/AGENT_HOST.md#contract).

## Command Guidance

Common commands:

```bash
just check
just docs-check
just rustdoc-check
just rustdoc-audit
just test
just lint
cargo nextest run --manifest-path crates/labby/Cargo.toml --all-features
cargo test -p labby-apis
cargo test --manifest-path crates/labby/Cargo.toml
```

Use narrower commands first when iterating, then broaden before completion.

## Coverage And Verification

Coverage is established by executable tests, generated contract checks, and explicit live verification where a change crosses a runtime boundary. Historical per-service coverage ledgers are not maintained as a parallel documentation surface because they drifted from the code they were meant to describe.

Rules:

- tests and generated catalogs must reflect the real implementation surface
- docs must not claim live-tested status unless that testing actually happened
- implementation counts and file references must stay aligned with code

## Live End-to-End Qualification

The catalog-driven product suite is separate from MCP protocol conformance. CI
runs the PR tier on every push to main and the nightly tier weekly; pull
requests do not run it, so dispatch the `Live E2E` workflow on a branch when a
change needs this evidence before merge. Run the bounded hermetic PR tier
locally with:

```bash
just live-e2e pr 1
```

The Bash supervisor and its process-group orchestration tests are Unix-only.
Native Windows process-tree containment is verified separately through the
required Windows Job Object tests. The Unix checks do not replace those tests
or make them advisory.

The PR tier includes the one-worker native live browser lane, including snippet
replay, retained history, and exact artifact downloads. On Linux it also runs
both guided Add Server canaries using the real stdio executables. Each checks the
server-side rejection and retry of a missing source, saves its upstream, and
asserts the discovered schema and authenticated Code Mode search and invocation.
After a real daemon restart and page reload, both must still pass discovery and
invocation. The CLI fixture returns a fixed greeting. The OpenAPI fixture
verifies adapter rejection of an empty path parameter before DNS; the
adapter's loopback suite separately covers a successful HTTP response. The
automatic canaries do not need public network access. For a manual positive
browser check, set `LABBY_LIVE_BROWSER_OPENAPI_PETSTORE=1` on the local
`live_browser_supervisor` invocation (with the same built binaries and browser
assets). It sends a read-only GET to the public Swagger Petstore before and
after daemon restart and verifies the structured Code Mode response. It sends no
credentials or user data. `nightly` adds fault
qualification and the mobile browser checks. `collision` runs two isolated
copies of the stateful HTTP/CLI/API shard, and `repeat10` executes the hermetic
PR tier ten times with seeds 1 through 10.
`manual` is the credential-free operator tier. External-provider probes remain
informational and require their own explicitly supplied credentials.

Every run writes a schema-versioned coverage report that joins every registered
action and route to its classification, scenario, surfaces, minimum evidence,
and explicit exclusions. Each declared shard must produce a run-bound content
hash bound to the run seed and binary identity; aggregation recomputes every
hash from its bounded owned log, and missing shard output fails. Primary,
cleanup, and evidence-retention failures are reported independently.

Release qualification requires `LABBY_RELEASE_BINARY` to name an absolute,
executable packaged binary. Its version and SHA-256 identity are recorded; the
release tier does not substitute `cargo run` for the packaged product identity.
Reproduction commands contain placeholders rather than credentials. Run roots,
browser state, traces, logs, and reports are disposable, permission-restricted,
and bounded. Each live fixture scans its actual generated credentials and seeded
secret canaries before deleting its owned root. The outer CI supervisor also
injects a run-specific scan-only secret and recursively scans every retained
file for that value before publishing evidence; symlinks and oversized retained
files fail the evidence audit.

The live browser job consumes prebuilt Gateway Admin assets and a supervisor-
created `LABBY_LIVE_BROWSER_DESCRIPTOR`; Playwright owns Chromium only. The
outer supervisor owns Labby, loopback ports, browser-session storage state,
fixtures, evidence roots, and teardown.

The browser journey has a 90-second absolute deadline and a one-second bounded
drain grace. Cancellation closes its owned browser and defers later cleanup
mutations to the outer supervisor. Failure screenshots are captured as bytes
before a bounded write; traces are discarded because Playwright cannot cancel a
trace-file write. Retained events and artifact scans have explicit count and byte
limits, and cleanup directory enumeration is bounded before entries are queued.

The outer runner supervises every shard, including the ordinary sequential tier.
`LABBY_E2E_SHARD_TIMEOUT_SECONDS` defaults to 900 and
`LABBY_E2E_RUN_TIMEOUT_SECONDS` defaults to 7200. Cleanup helpers use private
process groups; when supervised, they must register through the run-owned
admission gate before executing recovery or artifact scanning. Cancellation
closes admission before collecting helper groups, then terminates and verifies
owned groups within bounded grace periods. Each launch has a unique admission
directory with atomically published PID/start identity and admission-bound status;
retained records from reused PIDs cannot complete a newer helper. Outer adoption
rejects more than 8,192 admission entries rather than silently truncating the scan.
Helper stderr is captured through a bounded nonblocking pipe; errors expose only
fixed diagnostic categories and a fingerprint, not raw subprocess output.
A helper leader exiting successfully
does not release ownership of its surviving descendants: a registered guardian
retains the command's exit status until the group is reaped. Playwright's detached
Chromium launcher uses the same admission gate, so a wedged Node parent does not
hide the browser group from outer cancellation. The cancellation regression uses
the real Playwright launcher with a listener-owning executable fixture; the live
browser journey separately exercises Chromium. Credential revocation requires
verified revocation plus explicit, fallible absence evidence rather than
forgetting ledger rows.

Initial and restarted Labby daemons use the same admission gate under the outer
runner. Their guardian keeps a verifiable group leader alive and reaps the group
when the real daemon exits. The ownership ledger distinguishes its owned child
leader (`pid`), optional `guardian_pid`, and actual `daemon_pid` with a separate
daemon start identity; successful readiness verifies the daemon's membership in
the owned group. Real-server regressions abort the owner after readiness and kill
it after restart, then require both actual daemon absence and listener release.
These checks do not depend on Rust `Drop` running after abrupt owner termination.
The guardian also reaps its verified group if publishing child identity or helper
completion metadata fails after spawning; a metadata failure cannot orphan work.
Unix cleanup observes child exit without reaping the leader until its group is
empty. This reserves the leader's identity while surviving group members are
re-signaled within the unchanged one-second kill/reap grace; only then is the
leader finally reaped. Native Windows continues to use Job Object containment.
Process-table probes use a nonblocking, 1 MiB-capped pipe and reserve direct probe
reaping time within that same absolute cleanup deadline. Probe failures cannot
be interpreted as empty process groups, and cleanup attempts the owned group
kill before failing closed on an inventory error.
Start-identity probes use the fixed native process utility with a 128-byte bound
and fixed locale. Missing, empty, malformed, and failed observations never count
as ownership evidence, even when both observations fail identically. Startup and
restart settle the retained child/job if identity capture or ownership-ledger
publication fails. Readiness and graceful stopping also retain Unix leaders until
the shared group drain completes; diagnostics share one bounded inventory budget.
Identity capture and readiness consume the same absolute startup/restart deadline.
Diagnostic observations never grant group-signaling authority, and no group is
signaled or re-checked for settlement after its retained leader is finally reaped.
Drop artifact and retained-evidence scans share its existing absolute deadline
and one byte budget instead of starting fresh scan windows after process cleanup.
If helper kill/reap verification cannot complete, the disposable test owner still
aborts; bounded direct-stderr diagnostics retain the terminal reason and owned
PID/group evidence even when libtest's captured output cannot be flushed.

The Bash supervisor and its process-group orchestration tests are Unix-only.
Native Windows process-tree containment is verified separately through required
Windows Job Object tests; the Unix gates do not replace or make those tests
advisory. Generic helper timeout, revocation, and failure-cleanup tests use the
portable compiled process fixture rather than assuming a POSIX shell exists.

## Test-only environment hooks

These variables exist for the live end-to-end harness. They are compiled only
with the `proxy-testkit` cargo feature, which is test support and never a
product slice. None of them affect product builds; setting them there has no
effect. They are intentionally absent from the generated environment reference
because that catalog describes product configuration.

- `LABBY_E2E_TEAM_ID` supplied the Team context for Team-scoped gateway actions
  in older harness runs. The CLI `--team-id` flag replaces it; `proxy-testkit`
  builds still honor the variable only as a fallback for that flag.
- `LABBY_E2E_BOOTSTRAP_STATIC_OWNER=1` makes `labby serve` bootstrap a durable
  access-control owner behind the static bearer credential, so hermetic live
  tests exercise the real authority paths of the API, MCP, and CLI adapters.
  Production OAuth owner setup uses the authenticated browser flow; bearer-only
  installations also support server-host `labby setup` and the explicit local
  bootstrap lifecycle. The test hook does not replace those production paths.

## Ownership Summary

- `labby-apis` owns SDK tests
- `crates/labby/src/dispatch` owns shared dispatch tests
- `cli`, `mcp`, and `api` own adapter tests
- implementation tasks own live verification

## Related Docs

- [OBSERVABILITY.md](./OBSERVABILITY.md)
- [ERRORS.md](./ERRORS.md)
- [design/SERIALIZATION.md](../design/SERIALIZATION.md)
- [DISPATCH.md](./DISPATCH.md)
- [SERVICE_ONBOARDING.md](./SERVICE_ONBOARDING.md)
- [RUSTDOC.md](./RUSTDOC.md)
- [OPERATIONS.md](../OPERATIONS.md)
