---
title: "CI/CD"
created: "2026-07-30"
updated: "2027-01-01"
---

# CI/CD

Last updated: 2027-01-01

This document is the authoritative contract for CI, release, and artifact delivery in Labby. All pipeline implementations must conform to this spec.

## CI Path Routing

The docs-check job also runs the pure-Python Microsandbox implementation skill
receipt tests and its path-routing regression. Every file under
`plugins/labby/.apm/skills/implement-in-microsandbox/` routes to that job, including
scripts, tests, locks, and descriptors. These checks do not launch a microVM
on CI.

The required docs-check job directly executes
`python3 crates/labby/tests/fixtures/snippets/worktree-identity.test.py`. Its disposable Git/SQLite
fixtures exercise the real Python readers independently of the snippet's mocked
Bash responses. Changes to either reader or the test file route to this job;
a suite failure fails docs-check and the required aggregate.

The incubating verification toolkit has a separate path-triggered advisory
workflow, `.github/workflows/verification.yml`. It runs isolated compilation,
workspace boundary tests, core tests (including generated-schema freshness),
Clippy, formatting, and a pinned cargo-deny audit of its own lockfile/policy on
`ubuntu-24.04` within 15 minutes. It never regenerates
schemas to hide drift. Both `tools/verification/**` and the design-schema mirror are
inputs, along with `crates/labby-model/**` and `tools/verification/formal/**`. Its broad toolkit
checks remain advisory; failures are visible, not swallowed. The pure
`verify-core`/`verify-scenario` leaves and their inherited workspace manifest
also route product Rust checks because the dev-facing `labby-model` consumes
them. Runner/backend/host sources do not enter the product dependency graph.

Corpus adoption adds the unconditional reusable `verification-t0.yml` call in
`ci.yml`, required by `ci-gate` even on documentation-only and fork PRs. It
audits the isolated lockfile with pinned cargo-deny, builds the isolated
`labby-verify` host with a separate 12-minute build cap,
then runs catalog validation, golden-coverage checks and scenario replay under
a 60-second external timeout (5-second kill grace; 20-minute job cap including
setup/upload margin). Evidence
contains the source revision/dirty state, binary SHA-256 and model replay JSON.
Missing required golden coverage, invalid input, timeout or active mismatch
fails T0. This is model-only evidence, not backend proof or product conformance.

The unconditional reusable `verification-t1.yml` call runs bounded Stateright
search outside `ci-gate` while runtime stability is established. It audits the
same isolated lockfile, gives compilation 12 minutes separately, and caps model
execution and then the bounded Loom lifecycle schedules at 290 seconds plus five
seconds of kill grace each, inside a 30-minute job.
An incomplete/error/falsified result fails that advisory job; it is never
converted to a successful bounded result. T0 and T1 retain evidence-separated
JSON, text, Markdown and HTML reports and publish a job summary without changing
the original execution status. The separate `verification-report.yml` PR-comment
publisher is opt-in, disabled by default, fork-excluding and does not execute
checkout code with its write token. No current caller enables publication.

The `verification-conformance.yml` call is required by `ci-gate` whenever it
is routed: on pull requests that change its `lifecycle_conformance` inputs
(the conformance test target, `labby-model`, its evidence validators and
workflow, or the verification toolkit outside
`tools/verification/conformance/`), and on every main push and nightly run that
changes Rust. Product sources such as the browser bridge, the HTTP/WebSocket
API, and `labby-gateway` route it only through `extended`: the
`lifecycle_conformance` target itself already runs in the pull-request `test`
shards, so the lane adds only its separate build, evidence capture, and
incident replay.
Cargo builds the real product alongside the lifecycle integration test.
The job checks that the CLI is executable and builds the isolated verifier
under the same 20-minute build cap, then runs the controlled HTTP/WebSocket/owned-audit
conformance suite under a five-minute process timeout with five-second kill
grace (35-minute total job cap, including setup, incident replay, validation,
and upload margin). Nine required case artifacts cover the terminal outcomes, cancellation
before and after dispatch, replacement ownership, and a deliberately divergent
real adapter. Validation binds every trace hash and per-step observation to
independently captured source/binary identity, requires successful cleanup, and
retains the negative adapter's actual divergence instead of calling it product
success. Missing cases, incomplete observations, failed cleanup or mismatched
provenance fail the required lane. Artifacts are retained for 14 days, including
on failure; this lane does not substitute for the wider Q1–Q6 qualification.
The same job also builds the isolated incident host, captures its separate
binary digest, and runs the nine real daemon lifecycle prefixes through incident
reduction, replay and bounded Stateright exploration under a 200-second process
cap. Each observed prefix must map to applied model transitions with canonical
identifiers. These controlled traces are explicitly unreproduced incidents, not
claims of discovering or reproducing a production incident.
The unconditional workflow-policy job also runs the conformance and incident
evidence validators' negative unit tests using repository-root module discovery.
Those tests supplement, but do not replace, the real-process evidence lane.

The shared Linux Rust setup installs `libcap-ng-dev` and probes `libcap-ng`
through pkg-config so all-feature Microsandbox SDK links have their native
capability library before compilation.
The host provisioning package floor includes `libcap-ng0` so the all-feature CLI
can load the capability library.

`ci.yml` starts with a `changes` job that runs `scripts/ci/changed_paths.py`.
The classifier runs on every event, including fork pull requests, on
credentialless hosted workers. Category routing controls compile/test jobs;
fork and same-repository Rust changes run the same sharded hosted `test`
matrix. `ci-gate` requires the classifier to succeed and every routed `test`
shard to pass.
Independent policy, repository-contract, protected-docs and unconditional
verification workflows also run.
That classifier maps the changed file list into stable routing categories:
`all`, `docs`, `docs_check`, `native_plugins`, `workflow`, `rust_compile`,
`rust_test`, `web`, `browser_extension`, `npm`, `security`,
`javascript_advisories`, `release`, `unraid`, `verification`, `rust_api`,
`rust_features`, `codemode`, `mcp_conformance`, `lifecycle_conformance`,
`installer`, and `extended`. Scheduled and manual runs enable every category so
periodic/manual validation stays broad. So does a run whose changed-file list
cannot be read or is empty.

The list holds every path the change adds, edits, or removes, spelled exactly as
Git stores it. A moved file counts under both its old and its new path, so moving
a file out of a routed tree runs that tree's jobs just as deleting it does. Names
with non-ASCII or special characters route like any other name.

The npm launcher package ships copies of the root `README.md` and `LICENSE*`
files. Editing, removing, or renaming either enables `npm`, as changes to
`packages/labby-mcp/` and `server.json` do, so a stale copy fails the change that
caused it. Refresh the copies with
`node packages/labby-mcp/scripts/sync-readme.js`. The script only copies: after
removing or renaming a root license file, also delete its old copy from the
package.

Rust sources also include some files from outside `crates/`, or read them in a
test: the root `README.md`, a few guides and contracts under `docs/`, installer
scripts, and the web console's action clients and page directories. An edit to one
of them can fail a Rust test, so `RUST_TEST_INPUTS` in `changed_paths.py` lists them
and enables `rust_test`. Other prose keeps its light routing. When you add an
`include_str!` or `include_bytes!` of a file outside `crates/`, add the file there;
`crates/labby/tests/ci_changed_paths.rs` compares the list with the macros and names
any file that is missing. Two groups need only `docs_check`: files under
`docs/generated/`, which that job compares with the Rust sources, and the workflows
and CI scripts that `ci_changed_paths.rs` itself reads, because the job runs it.

The independent `tools/verification/` Cargo workspace has its own build, lint, test,
and dependency-audit job. Changes under that tree enable `verification` without
enabling the product Rust matrix. Its inherited `rust-toolchain.toml`,
`clippy.toml`, `.cargo/` configuration, and `Justfile` recipes also enable the
job. Ordinary product Rust source changes do not build the toolkit.

On pull requests the `changes` job runs the classifier from the pull request's
**base commit** rather than the branch's own copy. Be precise about what that
buys. GitHub runs the workflow file itself from the merge ref, so on a
same-repo pull request the gate expressions, this job's `outputs:` block, and
the tests that police them are all branch-controlled. Pinning the classifier
stops a branch from *accidentally* rerouting its own CI while editing path
rules; it is not a control against a branch that sets out to. The controls for
that are branch protection and review on `.github/**` and `scripts/ci/**`.

The workflow-policy and repository-contract checks run locally on
GitHub-hosted runners. The repository contract still checks out its immutable
implementation from the pinned workflows revision, but the validation job
itself does not depend on the self-hosted fleet. Keeping these checks in the
caller makes the runner boundary visible and testable in this repository.
The caller checkout lives in `caller/`, not `target/` or `vendor/`: the pinned
checker excludes Cargo manifests beneath those build/dependency directory names.

The repository-contract job first runs `scripts/ci/test_environment_gated_tests.py`:
a Rust test that waits for a `LABBY_*` variable nobody sets has to be `#[ignore]`d
(see [Testing](../dev/TESTING.md#tests-that-need-an-operators-setup)). It then runs `scripts/ci/check_repository_contract.py`
against that immutable fleet implementation. The adapter verifies the checker
SHA-256 before loading it, executes the complete fleet check driver, and retains
every finding except the two exact legacy symlink-direction diagnostics. It
replaces those with strict Git-index checks requiring regular nonempty UTF-8
`AGENTS.md` sources and mode-120000 `CLAUDE.md` / `GEMINI.md` aliases targeting
exactly `AGENTS.md`. Private instruction files must not be tracked. This is the
explicit AGENTS-first policy, not a skipped check or an alternate checkout:
unknown diagnostics, other fleet failures, malformed index entries, and a
changed upstream checker all fail. The adapter likewise replaces the fleet's
exact `channel must equal "1.97.1"` finding with a local toolchain floor:
`rust-toolchain.toml` must name an exact `x.y.z` release no lower than 1.97.1,
the ADR-0001 LLVM miscompilation floor. Other toolchain findings, such as
missing components, still fail. The job runs the adapter regression suite
before validation, and the `Repository Contract` aggregate still requires the
contract job to succeed.

The same job runs `scripts/ci/check_installer_pin.py` on the installer commit
that the README install command pins. The pinned commit must be in main's
history, its installer must choose the newest stable release over a newer
prerelease, and it may be at most one revision behind: a change to
`scripts/install.sh` moves the pin to the main commit that last changed it.
A commit cannot pin itself, so after such a change merges, main reports a
warning until a follow-up moves the pin to the new revision.

Pinning the classifier to the base commit leaves a window: `ci.yml` always comes
from the merge ref, so a pull request that adds a routing key gates on a key the
trusted classifier cannot emit, and every already-open pull request against an
older base hits it too.

That window must fail **open**. An unknown output evaluates to the empty
string, and `'' == 'true'` is false — so without reconciliation the gated job
skips, and `ci-gate` accepts the skip as intentional. The `classify` step
therefore reconciles what the classifier emitted against two key sets it reads
back out of `ci.yml`:

- `needs.changes.outputs.<key>` — what other jobs gate on.
- `steps.classify.outputs.<key>` — what the `changes` job forwards as a job
  output.

A gated key the trusted classifier did not emit — or emitted with a value other
than `true`/`false`, which fails `== 'true'` just as an absent key does — is
forced to `true`, so the job runs. Those keys are annotated as warnings and
exported as the `gate_key_drift` output, which `ci-gate` reports. Drift clears
on its own once the base branch carries the new key.

Everything else in that step fails **closed**, because it cannot be repaired by
running more jobs:

- A gate with no matching `steps.classify.outputs.<key>` forward reads as the
  empty string no matter what the classifier emits. That is an authoring bug,
  so the step fails the build and names the key.
- If key enumeration itself fails — `ci.yml` unreadable, moved, or no longer
  matching the expression form — the step fails rather than quietly
  reconciling nothing and reporting an all-clear.
- `ci-gate` turns drift into an **error** on non-`pull_request` events, where
  the classifier comes from the same commit as `ci.yml`: there, drift means the
  two genuinely disagree.

Three rules keep this contract honest:

- Never gate a job on a key that is not declared in the `changes` job's
  `outputs:` block, and keep each declaration forwarding the identically-named
  classify output (`unraid: ${{ steps.classify.outputs.unraid }}`). A typo on
  either side reads as the empty string.
  `crates/labby/tests/ci_changed_paths.rs` and the classify step itself both
  fail the build on that mistake.
- Every declared `changes` output must be emitted by `changed_paths.py`, except
  the runtime-only `gate_key_drift`.
- `ci-gate` requires `changes` to conclude `success` on every event. A skipped or cancelled
  `changes` job leaves every gate expression empty, which would skip every
  gated job and turn the whole run vacuously green.

Pinning the classifier also pins its path → category **mappings**, which lag
the same way key names do: a branch that routes a new directory into an
existing category gets a well-formed `false` from the base commit's classifier,
and the gated job skips for real — no empty string, nothing for the drift
reconciliation to notice. The classify step therefore re-runs the branch's own
`scripts/ci/changed_paths.py` over the **trusted changed-file list** and unions
the result: a `false` the branch raises to `true` is taken, and nothing else is.
A value it lowers, a key it invents, and the changed-file list itself are all
ignored, so a branch can broaden its own CI but never narrow it. Broadened keys
are annotated on the run. If the branch classifier cannot run, routing degrades
to the trusted classifier alone with a warning rather than failing.

`scripts/ci/changed_paths.py` is the only place the routing key list lives. The
fallback classifier used when the base commit predates that script emits no
keys at all and lets reconciliation force every gated key to `true`, so it is
not a second copy of the list.

Branch protection on `main` requires `Repository Contract`, `Protected docs guard`,
and `ci-gate`.
The latter is the stable aggregate for branch-controlled CI jobs: heavy jobs
may skip when their category is false, while failed or cancelled dependencies
fail the aggregate. The classifier runs on every event, including fork PRs,
without repository credentials. CI runs on Linux and macOS only; there are no
Windows lanes or manual Windows selection inputs.
The gate still rejects a skipped required fork product lane when its category
was routed.

Protected historical work products are enforced separately by
`.github/workflows/protected-docs.yml`. It runs on `pull_request_target`, checks
out only the trusted base revision, and queries the pull request file list
through the read-only GitHub token. Any change below `docs/sessions/` or
`docs/superpowers/`, including moving a file into, within, or out of them, fails
`Protected docs guard` unless a maintainer explicitly applies the
`protected-docs-approved` label. The guard also fails when it cannot read the
complete file list: an unusable GitHub answer, a file entry without a valid
path, or a pull request at GitHub's 3,000-file listing limit. Label and unlabel
events rerun the guard. The guard is a separate required branch-protection
context because it must remain anchored to the base workflow rather than the
pull request's branch-controlled `ci.yml`.

If you add another normal CI job that must block merges, wire it into `ci-gate`
rather than adding another required context. Separate required contexts are
reserved for controls, like the protected-docs guard and repository contract,
that intentionally execute from a trusted workflow boundary.

The rmcp dependency is constrained by exact version and immutable Git revision
in Cargo metadata, so the ordinary manifest, lockfile, security, and conformance checks cover SDK
changes without a copied vendor tree or a separate vendor-approval workflow.

## Pull-request scope and extended suites

Pull requests run the checks that catch most regressions at the lowest cost.
Duplicated or slow suites run on the merge path instead. The `extended` routing
key is `true` for pushes to main, the nightly schedule, and manual dispatch,
and `false` for pull requests. Extended Rust jobs also require their ordinary
Rust category, so a documentation-only push to main does not rerun them.

| Suite | Pull request | Main push, nightly, dispatch |
|-------|--------------|-----------------------------|
| Gateway-only runtime shards | `gateway-slice-check` compiles every gateway-only target | full thirteen-shard suite |
| MCP focused regressions | covered by the `test` shards that already contain every filter | six shards group tests by Cargo target and features. The focused route-tools suite runs on `unit-2` with the compiled Labby CLI |
| Feature and extracted-crate slices, MSRV | only when a Cargo manifest, `.cargo/`, `clippy.toml`, the toolchain pin, or the slice script changes (`rust_features`) | every Rust change |
| macOS installer contracts | only for installer, updater, and recovery inputs (`installer`) | every Rust change |
| MCP conformance (`auth`, `openai-auth`, `protocol`) | only for pinned evidence, denominators, conformance harness scripts, and the product modules the extension scenarios grade: `dispatch/agent_events`, `mcp/agent_events`, `mcp/extension_proxy`, `mcp/files_extension`, `mcp/files_relay`, the Server Card routes, and the gateway's `files_transfer`, `pool/events*` and `pool/extensions*` (`mcp_conformance`); other product MCP, auth, and transport tests run in the `test` shards | every Rust change |
| Lifecycle implementation conformance | only for the conformance harness, validators, and verification model (`lifecycle_conformance`); the `lifecycle_conformance` target runs in the `test` shards | every Rust change |
| Code Mode runner smoke | only for `crates/labby-codemode/`, `crates/labby-js-heap/` and the CLI Code Mode host (`codemode`); `codemode_qualification` runs in the `test` shards | every Rust change |
| Cargo and JavaScript advisories | block only on advisories the change introduces; advisories already locked on the base branch warn | every advisory blocks |
| Rustdoc and generated docs | Rust library, binary, example, and build-script sources plus manifests (`rust_api`); integration-test-only changes skip both | same routing |

A failure in an extended suite after merge blocks Release Please exactly as
before, because the main-push CI run is still the one it waits for. The
`merge-path-failures.yml` workflow makes those failures visible: when a push
or scheduled run of `CI`, `Live E2E`, `Rust coverage`, the ARM64 package
smoke, `CodeQL`, or `MCP upstream drift` fails on main, it opens one issue per workflow (marked
`<!-- merge-path-failure:<workflow id> -->`), comments on it for each further
failure, and closes it when a later main-branch run passes. It runs from the
default branch with `actions: read` and `issues: write`, and never checks out
code.

Every workflow that keeps such an alert issue (this one, the release publish
reminder, and its release incident) reuses, comments on,
or closes only an open issue that `github-actions[bot]` opened. An issue anyone
else opened with the same title or marker is left alone, and the workflow opens
its own.

To run the extended set for a pull request before merge, dispatch `CI` on its branch:

```bash
gh workflow run ci.yml --ref <branch>
```

Dispatched runs enable every routing category and report their checks on the
branch head commit.

Live E2E, the ARM64 package smoke, Rust coverage, and the Rust CodeQL scan
are separate workflows with the same split: see the table below.

## CI Checks

Every push and pull request must pass `ci-gate`, which covers the following
jobs when their changed-path category is enabled:

| Check | Category | Command |
|-------|----------|---------|
| Unraid plugin checksums | `unraid` | When `unraid/labby.plg` is present, the job runs `scripts/ci/unraid-plugin-checksums.sh` and fails on companion-file checksum drift. The currently tracked tree has no plugin assets, so the routed job reports their absence and skips the retired plugin checks. The `--tag`/`--tarball` form remains a manual tool, not a CI gate. |
| Protected docs guard | separate required `pull_request_target` workflow | blocks `docs/sessions/**` and `docs/superpowers/**` changes unless a maintainer applies `protected-docs-approved` |
| Workflow lint | `workflow` | `actionlint` over `.github/workflows/` |
| Frontend assets and checks | `rust_compile`, `rust_test`, `docs_check`, `web`, or `release` | `frontend-assets` builds the export while `frontend-checks` runs installer and unit tests and type-checks the app. Both must pass |
| Gateway Admin browser tests | `web` | frozen install, pinned Playwright Chromium provisioning, and `pnpm test:browser`; explicitly aggregated by `ci-gate` |
| Browser extension | `browser_extension` | frozen npm install, Node tests, and TypeScript type-check for extension and shared Browser Bridge protocol changes; explicitly aggregated by `ci-gate` |
| npm launcher | `npm` | `npm test`, `npm run check`, and `npm pack --dry-run` for `packages/labby-mcp`; the check compares the packaged README and license files with the root copies; aggregated by `ci-gate` |
| Generated client plugins | `native_plugins` | runs `scripts/generate-native-plugins.py` and fails when the output differs from the checked-in plugin files |
| Verification workspace | `verification` or `workflow` | `just verify-lint`, `just verify-check`, `just verify-test`, and pinned `cargo deny` for `tools/verification/` |
| MSRV | `rust_features`, or `extended` with `rust_compile` | `cargo +1.99.1 check --workspace --all-features --all-targets --locked`; the pin is the MSRV, so on ordinary pull requests Clippy's all-target passes compile the same code with the same compiler |
| Feature slices | `rust_features`, or `extended` with `rust_compile` | required by `ci-gate` when routed; warm `labby` lib/bins at normal concurrency, then run `cargo check -p labby --no-default-features --features <slice> --all-targets --locked` for `gateway`, `gateway-host`, `integrated-gateway`, `skills`, and `openapi-mcp` at the same concurrency so the heavy normal library is reused; skills retains focused runtime tests |
| Gateway-only compile | `rust_compile` | required by `ci-gate`; `cargo check -p labby --no-default-features --features gateway,proxy-testkit --all-targets --locked` after a product-only warm-up |
| Gateway-only runtime suite | `extended` with `rust_compile` | required by `ci-gate` when routed; four unit partitions and nine binary and integration slices consume the two `gateway,proxy-testkit` archives; shared embedded harness tests run once in their dedicated target |
| Extracted crate slices | `rust_features`, or `extended` with `rust_compile` | crate-specific `cargo check` commands for extracted runtime crates |
| Generated docs freshness | `docs_check` (documentation paths, `rust_api`, `.github/workflows/`, the ACP client disposition checker, or `client-requirements.json`) | `just docs-check`; the job also runs `python3 -m unittest scripts/ci/test_acp_client_conformance.py`, which keeps the ACP client dispositions in step with the agent host's tests |
| Rustdoc | `rust_api` | strict `just rustdoc` build; doctests run in the `doctests` job |
| Format | `rust_compile` | `cargo fmt --all -- --check` |
| Lint | `rust_compile` | warm `labby` lib/bins first (which warms normal gateway dependencies), lint extracted workspace all-targets, then run `cargo clippy -p labby --all-features --all-targets --locked -- -D warnings` at unchanged Cargo concurrency; this is also the all-feature workspace compile check |
| Deny | `security` | `cargo deny check` on pushes, nightly, and dispatch; on pull requests `check bans licenses sources` plus `check advisories` compared against the base commit by `scripts/ci/cargo_deny_advisory_delta.py` |
| JavaScript advisories | `javascript_advisories` | lockfile-aware `npm audit`/`pnpm audit` across every committed JavaScript dependency graph, with a checked, expiring exception policy; on pull requests a failing audit is rerun with `--baseline-root` against the base commit so only introduced advisories and audit errors block |
| Live E2E | separate push-to-main, weekly, or manual workflow | hermetic browser/product shards and evidence uploads run beside required CI; pull requests do not run it, and a manual dispatch on a branch qualifies one before merge |
| Rust coverage | separate nightly or manual workflow | LCOV run with project and critical auth/gateway/dispatch/config floors; its own workflow reports failures without delaying the main CI run that triggers Release Please |
| CodeQL | separate advanced-setup workflow | `actions`, `go`, `javascript-typescript`, and `python` on every pull request and main push; `rust` on main pushes, weekly, and manual dispatch only. Default setup must stay disabled because GitHub rejects advanced-setup uploads while it is enabled |
| Test archives | `rust_test` | Three parallel `cargo nextest archive` jobs select Labby's library, the other workspace libraries, and all binaries and integration targets. Each uses `--locked --all-features` and has a separate runner with 4 GB of best-effort swap headroom |
| Tests (Linux) | `rust_test` | Each shard extracts its archive into the checkout to preserve `CARGO_BIN_EXE_*` paths. Each library archive has four hash partitions. Nine nextest slices partition Labby's binary and integration tests. A separate shard runs the remaining workspace binary and integration tests. All 18 shards gate merges, including fork pull requests |
| Workspace doctests | `rust_test` | required by `ci-gate`; `scripts/ci/run-test-shard.sh doctests` |
| macOS updater lifecycle | `installer`, or `extended` with `rust_test` | three parallel native macOS runners cover self-update, installer contracts and gateway recovery. All three must pass |
| MCP conformance | `mcp_conformance`, or `extended` with `rust_test` | three lanes, `auth` (Labby auth core and MCP authorization), `openai-auth` (OpenAI authentication) and `protocol` (specification oracles, dated suites, and the Events, Server Cards and File Uploads extension scenarios); each suite keeps running when another suite in its lane fails. Covers Labby's revision-pinned rmcp authenticated boundary, frozen `2026-07-28` requirements, expanded official suites, legacy transport checks, native Skills server/client scenarios, and the checked MCP/OpenAI auth denominator in `tools/verification/conformance/auth-requirements.json` |
| MCP upstream drift | weekly/manual separate workflow | compares pinned MCP spec and rmcp commits, maps upstream changes to Labby code and required tests, and opens or extends one pull request |
| Release metadata contract | `release` or `workflow` | required by `ci-gate`; version and Rust toolchain lockstep plus executable release hardening and seeded N-1 fixture permission tests before tagging; also checks the pinned `labby setup --provision` downloads in `.config/provision/`; release builds do not run in PR CI |

Every distributable or deployable Labby binary must include the `skills`
feature. The Cargo feature graph makes `gateway` depend on `skills`, so the
default `gateway-host`, the sealed `integrated-gateway`, and `all` profiles all
include it. Featureless and non-gateway slices exist only to verify dependency
boundaries. Release binaries run a packaged-artifact smoke.
The standalone Skills job runs the `skills::` test filter, covering shared
registry/provider behavior as well as MCP adapters without gateway support.
The `test` shards run every `skills_mcp_e2e` case on pull requests, and the
extended focused MCP job runs the cases prefixed `skills_` by name:
real Labby processes serve and federate native Skills over HTTP and stdio,
using legacy initialization and modern discovery. The HTTP cases exercise
the production body-capped client, including its OAuth wrapper. A controlled
authorization-server case drives the production OAuth manager through metadata
discovery, code exchange, PKCE verifier validation, and proactive token refresh
before reading Skills from a real Labby server without a static client bearer.
Consent is simulated; this is not browser or external-provider acceptance.
These cases check list/get/read, entrypoint digests,
unknown-skill errors, and process cleanup. Live trust-policy cases also verify
that disabled Skills proxying and restrictive allowlists block both native
skill lookup and direct resource reads without hiding the gateway's own skill.

Clippy runs with `-D warnings` — zero warnings are permitted. Feature-slice,
Clippy, test-archive, and focused MCP regression jobs keep job-wide
`CARGO_BUILD_JOBS` unset. On extended Rust builds the gateway archive job also
builds Labby's library and its binary and integration targets separately
with `--no-default-features --features gateway,proxy-testkit`. The unit
shards use the CLI from the matching integration build. The
target for a typical Rust PR with warm dependency caches is ten minutes from
queue to `ci-gate`. Labby's library test harness, the gateway harness and the
regular Labby binary compile on separate runners to avoid memory contention.
Nextest uses Zstandard long-distance matching across linked test binaries.
In both integration suites four slices share the six long lifecycle waits.
Five slices run the complementary set with the same harness exclusions.
The macOS updater step reports peak memory with `/usr/bin/time -l`.
The CI web export uses a build ID derived from the web sources, Markdown
docs and installer script. This keeps the embedded assets stable across
backend-only commits. Only main writes the export and Turbopack caches.
An exact Node version and build ID match reuses the static export and reruns
the installer and postbuild checks. Changed inputs run the full build with
Turbopack's compilation cache keyed by Node and the pnpm lockfile. Route types
are generated for the independent TypeScript check. Release builds still use
their Git revision and bypass both caches.
The integration build runs the Code Mode smoke test when routed and shares
its all-feature `target/debug/labby` executable with the four Labby unit
shards and generated docs. The offline snippet harness runs in parallel.
Integration builds start alongside the web export so asset changes do not
invalidate every linked integration binary. The live daemon tests use the
downloaded export on disk and check its index before and after restart.
Library archives still embed the export and require both the index and
installer. Each shard waits for its archive producers and frontend assets.
The workspace integration archive also supplies
the extracted crate integration tests. Each builder uploads Cargo's HTML
timing report for seven days under `cargo-timings-<suite>-<archive>`.
Precompiled shards install the pinned Rust toolchain directly. Native build
packages are needed only on the archive builders.
The root manifest selects the `ring` TLS provider;
the former `aws-lc-sys` build is not the current rationale for the policy.

The required workspace integration shards run `ci_changed_paths` whenever
`rust_test` is enabled. On a `docs_check` run without workspace tests,
the docs job runs that target directly, which also builds the CLI.
In both cases CI passes the resulting executable to
`just --set docs_cli target/debug/labby docs-check`. Local `just docs-check`
still builds and runs the CLI with Cargo.

The frontend build is required because the Rust binary embeds the exported
Labby assets. CI runs an explicit TypeScript check as well as the production
build. Run `pnpm test` in `apps/web` for the frontend unit and
install-script test contract.

The required lifecycle-analysis job parses every shipped POSIX/Bash lifecycle
script with its declared shell and runs ShellCheck at warning severity. Analyzer
setup, parse failures, warnings, and errors all fail the stable `ci-gate`.

Live E2E precompiles the all-feature CLI, the separate OpenAPI MCP executable,
and every shard/coverage test target
under a separate 35-minute build cap. Local non-prebuilt runs warm the same
all-feature browser test targets before recording executable digests.
Qualification uses those artifacts with
an explicit 1,800-second harness deadline and unchanged 900-second shard caps.
The qualification step allows 31 minutes, including cleanup and coverage
report generation; the 75-minute job cap leaves setup and evidence-upload
margin outside both bounded phases. The aggregate deadline is stricter than
the local harness default and applies to every hosted tier. A failed or timed-out shard fails the run;
this budget separation does not waive any declared shard or evidence check.

MCP conformance details, exact reproducibility pins, and the strict extension
gap baseline are documented in
[MCP_CONFORMANCE.md](../surfaces/MCP_CONFORMANCE.md).
The protocol lane shares npm's download cache across the dated and extension
suites. The two fixture lockfiles and pinned runner revisions key the cache.
Each fixture still runs `npm ci --prefer-offline` in its own directory.
On same-repository PRs the protocol lane also reads the Linux all-feature
integration manifest anonymously. It never publishes compiler outputs. The
auth lanes and forks do not use this MinIO cache.

That job also checks the complete dated specification inventory against the
immutable source revision in `tools/verification/conformance/mcp-spec-sources.json`, then executes
the registered oracles with `mcp_spec_compliance.py run --gate oracles`.
The `mcp-spec-compliance` artifact retains receipts and explicit coverage gaps.
This is a regression gate for the registered oracles, not a claim of full
protocol compliance; the strict full-compliance command still fails while
requirements remain unreviewed or uncovered. See
[Testing: MCP specification oracles](../dev/TESTING.md#mcp-specification-oracles).

The advisory `MCP upstream drift` workflow checks every Monday whether a
specification Labby follows has changed since Labby was last checked against it:
the dated MCP specification, later releases and candidates, rmcp, each extension, and the
proposals that are still open pull requests. The official conformance package and
the scenarios kept beside an extension are followed too. Only the specification text, a
release or a proposal's status counts; other commits in those repositories do
not. `scripts/ci/mcp_upstream_drift.py` reads the pins from three places:

- an extension with a setting of its own: `spec` and `revision` of its
  `ExtensionSpec` in `crates/labby-runtime/src/mcp_extensions.rs`. A new
  extension there is followed without further work;
- rmcp: its version in `Cargo.toml`;
- everything else: `tools/verification/conformance/upstream-baseline.json`.

When something changed, the workflow opens one pull request that moves the pins
and lists what changed. It contains no code changes: push those to the same
branch. Merging it says that the changes were dealt with. While it is open,
later changes are added to it as commits and announced in a comment, and nothing
is force-pushed. Auto-merge is turned off first if it was on. Closing it unmerged brings the same changes back with the next
check. The pull request is opened with `RELEASE_PLEASE_TOKEN` so that CI runs on
it, and announced by `github-actions[bot]` so that the token's owner is notified.

For rmcp and the conformance package, `reviewed_release` in the baseline records
the newest release that was looked at. The version in use stays in `Cargo.toml`
and `mcp-conformance.sh`.

A pin that cannot be compared is listed as unknown, does not hide changes in the
others, and fails the run, which `merge-path-failures.yml` reports. Run the
workflow by hand with `dry_run` to see the report and the new pins only.

Move a pin in the PR that adopts the change, or that records why Labby needs
nothing. Never move one merely to silence the check.

## CI Platform

- **Provider:** GitHub Actions
- **Manual runs:** `CI` supports `workflow_dispatch`
- **Scheduled runs:** `CI` runs nightly at 09:23 UTC with every routing
  category, including the extended suites, so dependency/advisory visibility
  stays fresh and every duplicated suite runs at least daily
- **Job split:**
  - `changes` classifies paths first and exports category booleans, forcing any gated key the trusted base-branch classifier cannot emit to `true`
  - Rust jobs consume the current run's `apps/web/out` artifact as soon as the export finishes, independently of frontend checks.
  - Every artifact download uses the single reviewed `actions/download-artifact` revision enforced by `scripts/ci/check_workflow_policy.py`
  - Gateway Admin declares Node `22.x` in its package manifest; the shared build action consumes Node 22 and `scripts/ci/check_node_toolchain_sync.py` rejects drift
  - Required fast jobs run only when their category is enabled on GitHub-hosted runners; `ci-gate` is the stable required check for branch protection
  - CI uses Linux and macOS runners only, with no manual Windows lanes
  - Heavy release work starts from an immutable stable or dev version tag while the
    matching GitHub release is still draft
  - Release Linux jobs use GitHub-hosted x86_64 and ARM64 runners; native macOS artifacts use GitHub-hosted Apple Silicon runners

The pinned fleet policy and repository contract set `allow-arm64: true` for
Labby. This removes the former fleet-wide ARM64 token rejection while keeping
the shared workflows' default x86_64-only for callers that do not opt in. The
release matrix builds Linux ARM64 natively on `ubuntu-24.04-arm`.
The `arm64-package-smoke.yml` workflow checks out the exact pull-request head
(or the current main commit) on the same native runner, builds the frontend and release
binary, verifies the archive checksum and contents, and executes the extracted
binary's Code Mode and Skill CLI smoke. It retains the archive, checksum, and a
source-head/digest receipt for seven days. This qualification has read-only
repository permissions and never publishes a tag, release, or package.
Gateway Admin runs installer sync, unit tests and type checking in a parallel
native ARM64 job at the same revision. Packaging builds a fresh static export
with the CI content-based build ID before compiling the release binary.

Pull requests and pushes to `main` trigger it only for packaging, toolchain, and native build
inputs: the workflow itself, `release.yml`, the native build actions, the
toolchain pin, `.cargo/`, crate build scripts, and the installers. Cargo
manifest and lockfile changes (dependency and release version bumps) are
covered by the nightly smoke instead. Main is also smoked nightly at 08:17 UTC
and on manual dispatch. A newer run cancels only an older run of the same event,
so a merge never cancels the nightly smoke. Every release builds ARM64 natively.

## GitHub-hosted runners

Product Linux jobs use GitHub-hosted `ubuntu-24.04`; native ARM64
release builds use `ubuntu-24.04-arm`.
Native macOS product jobs use GitHub-hosted Apple Silicon runners. Product CI,
release jobs, and merge gates do not select self-hosted runners or custom labels.
`scripts/ci/check_workflow_policy.py` accepts only the GitHub-hosted labels it
lists, directly or through a job's own matrix. It treats every other label, runner
group, or expression as self-hosted, so add a new hosted label there first.

### Manual Farm acceptance exception

`farm-runner-smoke.yml` is the sole manual infrastructure acceptance exception.
It has only `workflow_dispatch`, one fixed probe on one uniquely labeled
`farm-u8-smoke-<nonce>` Linux X64 runner, empty workflow/job permissions, no
checkout, no action imports, no repository/environment secrets, and no image
pull or product source execution. Its execution budget is five minutes per job
and one minute for the only step. The repository policy pins the reviewed probe
body and rejects broader triggers, extra jobs, runner selectors, permissions,
commands, and cancellation of another run. This is a review guard, not a security
boundary against repository writers who can change the policy itself.

This exception does not reroute existing CI, gate merges, build releases, or
permit automatic dispatch. The operator must separately authorize the one-run
scope and credentials, record the exact run/runner/Farm owner IDs, enforce a
ten-minute queue-plus-execution observation budget, and stop/unregister only
that owned runner with positive cleanup and capacity release. Do not infer a
real job pass from workflow lint or runner registration.

Publishing requires explicit push approval. GitHub requires this workflow on
the default branch before manual dispatch is available; a task branch or draft
PR alone does not enable it. Human merge approval remains required. See the
[operator acceptance notes](../../scripts/ci/fixtures/farm-runner-smoke-review.md).

Rust jobs use the repository `setup-rust-kache` composite in credentialless
GitHub Actions cache mode. Do not configure `KACHE_S3_ACCESS_KEY` or
`KACHE_S3_SECRET_KEY` as repository secrets: same-repository pull requests can
edit branch-controlled workflow files and therefore cannot safely coexist with
repository-level shared-cache credentials. Remove any legacy copies of those
secrets from repository settings. Only `main` writes Swatinem/rust-cache entries. The workspace
integration build populates `labby-test-build`, which both library builds,
gateway-only archive builders, lifecycle conformance, MCP jobs and doctests restore
read-only. Clippy and Rustdoc use separate keys.

After Cargo restore, the five Linux test archive builders, native ARM64 package
smoke and macOS updater and recovery jobs on same-repository PRs use Kache 2.6.1 with
[anonymous S3 reads](https://github.com/kunobi-ninja/kache/blob/v2.6.1/docs/remote-cache/s3-setup.mdx)
and uploads disabled. Each has its own prefetch manifest.
The ARM64 smoke uses `arm64-package-release` with executable caching enabled.
Matching protected pushes and the nightly run on `main` populate it. Nightly and
manual ARM64 smoke builds keep using the GitHub Cargo cache.
The dedicated MinIO bucket allows public GetObject under
`labby-ci-kache/rust/main/` only. Anyone with an object path can download it.
Keep secrets and private build inputs out of this cache. Objects expire after
30 days. The fleet bucket stays separate.

Only protected pushes to `main` and the nightly ARM64 smoke populate MinIO.
Both run only code that is already on `main`. GitHub must restrict the
`labby-kache-main` environment to the branch `main`. Its `LABBY_CACHE_WRITER_ID`
and `LABBY_CACHE_WRITER_SECRET` grant reads, writes and prefix-scoped listing
only for that path. Set `KACHE_S3_PREFIX_ENFORCED=true` in that environment
after applying the policy. Keep `labby-kache-read` free of secrets.
Fork PRs use only GitHub caches. Scheduled and manual runs on `main` refresh
their gateway and extracted library caches.
Closing a PR removes caches scoped to its merge ref. The cleanup workflow
runs from the trusted base without checking out or executing PR code.

Release builds use no such cache. `release.yml` jobs call the
`setup-rust-kache` and `build-gateway-admin` actions with
`enable-cache: "false"` and `setup-node` with `package-manager-cache: false`,
so the published archives and the web UI inside them come from the tagged
source and freshly downloaded, lockfile-checked dependencies. Linux release
binaries therefore compile cold, as macOS already did; the added time has not
been measured, and each build job keeps its 90-minute limit.
`scripts/ci/test_release_hardening.py` fails when a job in a signing or
publishing workflow turns a cache on or uses an action it does not list as
cache-free.

A future shared writer must use a separately
protected environment whose deployment-branch policy permits only `main`, plus
server-enforced least-privilege credentials; a client-side prefix is not an
authorization boundary.

Fleet policy runs as a local hosted job. The separate repository-contract
workflow also selects its hosted runner locally and checks out the pinned
organization-owned implementation for the adapter to execute.

## Build Matrix

| Platform | Target |
|----------|--------|
| Linux x86_64 | `x86_64-unknown-linux-gnu` |
| Linux arm64 | `aarch64-unknown-linux-gnu` |
| macOS arm64 | `aarch64-apple-darwin` |

Linux ARM64 receives the native packaged Code Mode smoke, checksums, SBOM,
provenance verification, and a native Unix N-1 stateful upgrade/rollback leg.
For the first release without an older published ARM64 archive,
`scripts/ci/resolve_arm64_n_minus_one.py` selects an older published stable
ancestor tag with a complete Linux x86_64 archive and checksum. The workflow
builds that source natively for ARM64 and binds its source commit and binary
digest into the Unix adapter. This bootstrap qualifies state transitions
against a source-built baseline, not a previously distributed ARM64 binary.
Once an eligible published ARM64 archive exists, the resolver requires its
checksum and uses that archive; a missing sidecar fails closed rather than
reenabling bootstrap. The candidate archive still requires provenance
verification in either mode. Shell and npm installers select the matching
ARM64 archive.

Official macOS artifacts are built on a native GitHub-hosted Apple Silicon
runner. Windows is not a release target and has no CI runner lanes. Cross-compilation may be useful experimentally, but it is not the
release support contract.

## Integration Tests

Live service integration tests are **excluded from CI**. They require real service instances and are run locally only.

```bash
# Local only — never runs in CI
just test-integration
```

Integration tests must be marked `#[ignore]` so `cargo nextest run` skips them without explicit opt-in.
Each fails when what it needs is missing. See
[Testing](../dev/TESTING.md#tests-that-need-an-operators-setup) for how to run one by name.

## Release Process

Stable is the default channel. Dev releases require explicit selection and use
`vX.Y.Z-dev.N`, where `N` is a positive integer without leading zeros.
The channel controls each consumer pointer:

| Surface | Stable | Dev |
| --- | --- | --- |
| GitHub release | Normal release | Prerelease, excluded from Latest |
| npm consumer tag | `latest` | `dev` |
| MCP Registry | Published after qualification | Not published |
| Installer and updater | Default selection | Explicit opt-in |

### Automatic dev release PR

After green main CI, the release-please workflow first refreshes the stable
release PR, then maintains a separate **dev release PR**. The stable PR remains
the control for publishing a default release. Neither PR is automatically merged
by the dev coordinator.

The dev PR changes only `.release-please-dev.json`, recording its dev version
and the exact green main source commit. It does not stamp prerelease versions
into main or change the stable changelog. Its version core follows the pending
stable release PR, with `dev.N` advancing past every reserved dev tag, including
draft and failed candidates. Without a pending stable PR, the next patch core is
used. Refreshing an unmerged dev PR preserves its version unless the version
core changes or that tag has already been reserved.

Merge the dev PR to approve that source snapshot. After the merged request passes
main CI, the coordinator invokes the same immutable preparation described below.
Before it mints the tag, the coordinator checks the merge commit against its first
parent and requires that only `.release-please-dev.json` reached main. It does not
trust the pull request file list, which GitHub derives from the base recorded when a
long-lived request PR opened.
The approved source remains frozen even if main advances while CI runs. The tag
triggers the existing **Release** workflow and all normal qualification gates.
Merging the request alone does not produce another dev PR; a subsequent product
change is needed. Stable Release Please continues to manage its own manifest,
version updates, and changelog independently.

For example, merge a feature, then merge the generated dev PR to release
`v2.7.0-dev.1`. Merge another feature, then the next dev PR to release
`v2.7.0-dev.2`. Merge the stable release PR when `v2.7.0` is ready to become the
default. Both channels contain complete source snapshots, not individual PRs.

Do not hand-edit the generated dev request or its branch. If qualification fails
after tag creation, inspect and recover that existing release; rerunning the
coordinator must not replace its immutable tag. Manual preparation and the dev
coordinator share the same concurrency group to serialize tag reservation.

### Prepare a dev release manually

1. Merge the reviewed feature changes through the normal human merge process.
2. Wait for the selected main commit's latest main CI attempt to succeed.
3. Run **Prepare dev release** from `main`. Set `tag` to a new version such as
   `v2.7.0-dev.1`. Set `source` to `main` or a full commit SHA on main.
4. Monitor the resulting **Release** workflow. It owns qualification and publication.

The source must contain the channel helpers. Preparation creates a version-only
child commit and pushes its immutable tag. It never updates a branch. The
`RELEASE_PLEASE_TOKEN` must permit tag pushes and trigger the tag workflow.
The default GitHub Actions token cannot trigger a second workflow through a tag push.

Preflight regenerates the version-only tree from the parent and compares the
complete tree. It also verifies the parent's latest main CI attempt. Changes to
product code in a stamped child fail preflight. A dev draft is created only after
source and metadata validation. Dev candidates pass the same native, integrity,
provenance, and stateful upgrade gates as stable candidates. N-1 comes from an
older published stable release. The candidate's npm version is published before
promotion, but only the matching channel pointer can advance. Dev publication
omits the MCP Registry so its default catalog entry remains stable.

### Select the dev channel

For the archive installer, set `LABBY_INSTALL_CHANNEL=dev`. A pinned dev version
also requires this opt-in. The installer saves the channel beside the binary in
`.labby-update-channel` as part of its rollback transaction.

Use `labby host update --channel dev --version latest` for a manual dev update.
For scheduled updates, use `labby host update auto enable --channel dev`. Manual
updates without `--channel` and automatic checks use the saved channel. Select
`--channel stable` to return to stable. With neither `--channel` nor `--version`,
`labby host update` refuses to replace the installed version with an older one.
A dry run does not change the saved selection. The npm launcher uses its
package version to select the matching channel and saves that selection with
the installed binary.

### Stable release qualification

1. Release Please prepares the version/changelog PR after green CI for a push to
   main. Scheduled, manual, and pull request CI runs do not start it. If
   another trigger sees an open release PR built from the same main commit, it
   preserves that branch and its running checks instead of rewriting identical
   commits. Manual dispatch can still force a refresh.
2. Merging that PR creates the stable `vX.Y.Z` tag plus a draft GitHub release.
3. The immutable tag triggers candidate work; no maintainer manually publishes
   the draft. Preflight requires canonical stable or dev SemVer, verified source
   ancestry, a successful latest main push CI run for the exact tagged commit
   (for a dev tag, its main parent), and exact Cargo/npm/MCP/release-manifest
   version lockstep. It also checks the
   required MCP publisher credential, asserts OIDC publication readiness, and
   resolves the published x86_64/macOS N-1 baselines and the ARM64 published
   or source-bootstrap baseline before starting frontend or native builds.
   The green run that starts the tagging can belong to a later main commit, so
   the tagged commit's own CI may have failed, or a newer merge may have
   cancelled it. Rerun that CI run while no newer main run is in progress (they
   share one concurrency group, so a rerun cancels the newer one), then rerun
   the failed release. If the tagged commit cannot pass, its release stays a
   draft: fix main and merge the next release PR.
4. Each platform archive is built, smoke-tested, and attested in its build job.
   The N-1 matrix verifies that exact archive attestation before extraction,
   checks the archive sidecar, and records an archive-to-extracted-binary digest
   binding. It then invokes a platform-owned adapter for Unix on x86_64 and
   ARM64, macOS, and host-service deployment. All four legs must pass.
   Except for the explicit
   first-release ARM64 source bootstrap above, N-1 is the newest published
   (non-draft, non-prerelease) `vX.Y.Z` release that is older than the
   candidate, merged into it, and carries the leg's archive and `.sha256`
   sidecar (`scripts/ci/resolve-n-minus-one-baseline.py`). Newer tags whose
   releases stayed drafts or never received assets are skipped; if no release
   qualifies, the leg fails closed. The archive installer accepts curl exit 22 or macOS exit 56 only
   with an exact HTTP 404 for a missing public bundle, then still requires
   authenticated GitHub attestation verification before activation.
   The authenticated check is a bearer
   `help` call on the gateway: from v1.16, a bearer-mode install with no access
   store answers gateway admin actions with setup-required until an owner
   bootstraps through OAuth. Each adapter must install N-1 and seed
   real application-schema rows in registered OAuth clients, access security
   events, and upstream usage calls, plus representative files in gateway
   configuration and credentials, snippets, imported skills, and artifact
   state. It must verify every class, verify candidate provenance before
   activation, upgrade, perform authenticated work, restart and verify recovery,
   roll back, restart the rolled-back service, verify the same state remains
   readable, and repeat the authenticated action. A missing command or adapter
   is a hard failure. The archive is the attestation subject; the extracted
   binary digest is the activation-integrity binding, not a claimed attestation.
   Before candidate activation, each supported adapter stops the service and
   exports an authenticated offline state bundle with the verified candidate.
   Rollback restores that bundle before reactivating the older executable:
   binary rollback alone cannot undo forward-only database migrations. The
   bundle and its random owner-only recovery key remain outside `LABBY_HOME`
   in the disposable qualification fixture and are never uploaded as logs.
   Linux service adapters run export and restore as the `labby` state owner,
   not root. They stage the verified candidate in that owner's private recovery
   directory so runner-only paths do not block access after dropping privileges.
   macOS uses a dedicated LaunchAgent and aligned `HOME`/`LABBY_HOME` so older
   releases cannot resolve state outside the fixture. Config bytes and the
   original credential must survive; startup may add unrelated dotenv keys.
5. The final gated job verifies archive checksums and creates one SPDX JSON SBOM
   for each archive and installer, with bytes that depend only on the tag, the
   subject, and the pinned Syft version. It records every
   subject digest in `release-manifest.json`, records every published checksum
   as an auxiliary subject, and attests the archives, checksums, SBOMs, and
   manifest.
6. Before activation/promotion, the workflow runs `gh attestation verify` with
   the exact repository, signer workflow, source ref, and hosted-runner policy.
   Offline consumers may pass a downloaded bundle and trusted root through the
   same GitHub CLI verification contract.
7. If publication fails, the rollback transaction attempts npm channel-pointer
   restoration before returning a previously draft GitHub
   release to draft. Attempted npm writes are explicitly compensated even when
   registry reads still show the old tag. If either consumer pointer cannot be
   restored, release assets remain public and recovery reports failure.
   It verifies each final state independently, emits one compound JSON record,
   and fails if any recovery step or final-state proof fails. Because npm and
   MCP versions are immutable, a failed transaction also records either
   published identity as `manual_reconciliation_required`; rollback can never
   claim success while one remains externally visible.
8. The MCP Registry workflow is a reusable call from the candidate graph. It
   returns a validated manifest digest before the stable GitHub release becomes
   visible. The MCP Registry only accepts a manifest whose npm version
   is already published with a matching `mcpName`, so the `npm-candidate` job
   runs after the upgrade gates and before the registry call. It
   publishes the immutable npm version under a version-specific candidate
   dist-tag; the `latest` consumer pointer is not advanced yet. No
   distribution workflow is triggered by `release.published`. Every npm
   publication runs with `--provenance`, so each published version carries a
   Sigstore attestation binding it to this repository, the release workflow,
   and the release tag. Both publishing jobs therefore need `id-token: write`;
   a publish that cannot mint the attestation fails rather than publishing
   unattested.
9. Only after every candidate qualification and publisher succeeds does
   `release.yml` promote the draft through the verified promotion helper. It
   advances and verifies npm's `latest` dist-tag only after that promotion.
   A shared concurrency group serializes promotion and rollback across tags;
   npm version guards reject an older run after a newer promotion.
   Promotion failure enters the same recovery path and retains an actionable
   record of immutable registry identities that cannot be deleted.
10. The aggregate reconciler runs immediately after Release completes and on a
   bounded schedule for eventual-consistency recovery. It paginates draft and
   published releases. A draft missing its manifest is itself a version-keyed
   incomplete record; manifest-bearing drafts are fully observed. Historical
   published releases from before the manifest contract remain excluded. It keeps each
   version's result independent so a newer complete release cannot hide an older
   incomplete one. It downloads each manifest and observes
   GitHub assets, npm version, and the MCP v0.1
   version endpoint. The MCP publisher and observer hash the same canonical JSON
   object, so reconciliation fails closed unless the complete registry object,
   not merely its name and version, matches the published manifest digest. It
   also verifies the GitHub attestation identity for every
   manifest-declared archive, checksum, SBOM, installer, and the manifest
   itself. Missing, unexpected, unattested, or digest-mismatched subjects keep
   one `Release publication is incomplete` incident open and the run failed.

The npm and MCP registries do not support deleting an already-published
version. If one publisher succeeds and another fails, repair the discrepancy
and rerun the same immutable tag. Release assets are uploaded only when absent;
an existing byte-identical asset is reused and byte drift fails closed rather
than clobbering it. Publishers are idempotent and the aggregate
incident remains open until observations match the manifest. Never create a
replacement tag or bump the version merely to hide partial publication.

Which rerun to choose when the `Publish validated release` job fails:

- **Re-run failed jobs** is the normal choice. The job downloads the archives of
  the same workflow run and produces every other asset again with the same
  bytes: an SBOM carries the release commit's time and its subject's digest
  instead of the scan time and a random namespace, and a provenance bundle
  already on the draft is kept when it verifies for that exact file. Missing
  assets are added.
- **Re-run all jobs**, or a rerun of a build job, packages the archives again.
  Their file times change, so their digests do too, and the upload step stops
  with `immutable release asset differs from existing bytes` (exit 73) when the
  draft already holds the archive. The same stop follows when an SBOM scan has
  another result.

After such a stop, empty the draft by hand. This is allowed only while none of
its bytes were ever public: the release is still a draft, and the step `Publish
qualified draft release` started in no attempt of the run (a rollback turns a
published release back into a draft). If that step did start, do not delete
anything; ship the next version. The npm package and the MCP Registry entry hold
no archive digests, so they stay valid. SBOMs, the manifest, and the bundles
belong to the old archives, so remove all assets, not only the archives:

```bash
tag=vX.Y.Z
repo=dinglebear-ai/labby
gh release view "$tag" --repo "$repo" --json isDraft --jq .isDraft   # must print true
gh release view "$tag" --repo "$repo" --json assets --jq '.assets[].name' |
  xargs -I{} gh release delete-asset "$tag" {} --repo "$repo" --yes
```

Then choose **Re-run failed jobs**, which uploads the archives of the latest
build. A rerun uses the scripts of its tag: for a tag made before SBOMs were
repeatable, empty the draft before every rerun that follows an upload.

Six releases from `v1.17.3` to `v2.3.2` carry an Incus image asset and a release
manifest. Labby no longer builds one. The reconciler still checks those published assets against
their manifests.

**Binary release tag formats:** stable `vX.Y.Z`, dev `vX.Y.Z-dev.N`.

**Version policy:** single version across the entire workspace. `labby` and
`labby-apis` always share the same version number.

Historical reconciliation verifies the immutable npm version rather than requiring
its mutable `latest` tag to remain on every old release. Candidate promotion still
verifies the requested dist-tag. Legacy manifests declaring an Incus distribution
recognize its checksum sidecar only when it agrees with the manifest digest, and
recognize the exact legacy SPDX image sidecar format. Other unexpected assets
remain failures; this does not add an attestation claim for legacy sidecars.
For historical MCP raw hashes, the observer fetches `server.json` at the immutable
release tag, verifies that its raw digest matches the manifest expectation, and
then compares the entire normalized registry object. Different metadata or an
unbound source still fails; the immutable release manifest is never rewritten.

## Artifact Distribution

- **Surface:** GitHub Releases
- **Artifacts per release:** one binary archive per supported target (Linux x86_64, Linux arm64, and macOS arm64)
- **Checksums:** every binary archive has a SHA-256 checksum file
- **SBOMs:** one identity-bound SPDX JSON document per archive and installer
- **Manifest:** `release-manifest.json` binds every promoted subject name, size,
  and SHA-256 digest to its SBOM for reconciliation
- **Package registries:** no container image or GitHub Packages upload is part of a release; the `@dinglebear/labby` npm launcher and `server.json` MCP Registry metadata publish from the same validated version.

Before activating a downloaded archive, consumers run the repository helper so
the subject digest, source repository, signer workflow, tag ref, and hosted
runner identity are all enforced:

```bash
scripts/ci/verify-release-provenance.sh \
  --repo dinglebear-ai/labby \
  --workflow release.yml \
  --ref refs/tags/v1.14.1 \
  --artifact lab-x86_64-unknown-linux-gnu.tar.gz
```

For offline verification, download the attestation bundle and trusted root on a
connected trusted host, transfer them with the artifact, and add
`--bundle attestation.jsonl --trusted-root trusted_root.jsonl`. The same
repository/workflow/ref policy remains mandatory; offline mode never degrades
to checksum-only verification. Wrong signer, repository, ref, subject digest,
bundle, or trusted root is a hard failure before activation.

## MCP Registry DNS Key Rotation

The release workflow verifies `mcp-publisher` against the exact v1.8.0 GitHub
release asset SHA-256 before the `MCP_PRIVATE_KEY` secret enters the process.
Key rotation is a coordinated DNS and GitHub operation; never change only one
side or print the private key in a workflow log.

1. On a trusted host with OpenSSL 3, generate a fresh Ed25519 key:
   `openssl genpkey -algorithm Ed25519 -out key.pem`.
2. Derive the public value with
   `openssl pkey -in key.pem -pubout -outform DER | tail -c 32 | base64`.
3. Replace the TXT record at the **`dinglebear.ai` apex** with exactly one
   `v=MCPv1; k=ed25519; p=<public-key>` value. The registry does not use an
   `_mcp-*` selector, and the old record must be removed rather than retained.
4. After authoritative and public DNS both return only the new record, derive
   the private hex value with
   `openssl pkey -in key.pem -noout -text | grep -A3 'priv:' | tail -n +2 | tr -d ' :\n'`.
5. Replace the repository `MCP_PRIVATE_KEY` Actions secret using a no-echo
   channel, run `mcp-publisher login dns --domain dinglebear.ai --private-key "$MCP_PRIVATE_KEY"`, and verify an idempotent metadata publication.
6. Securely destroy the local plaintext key after the secret and DNS record
   have been verified; if any step fails, restore both prior DNS and secret
   together.

## Test Reports

CI uses the `ci` nextest profile in `.config/nextest.toml`. The test job
uploads `target/nextest/ci/junit.xml` as `nextest-junit-<shard>` for each
shard of the Linux matrix, fork pull requests included, so failed runs can be
inspected without scraping logs.

## Cargo Deny Advisories

`deny.toml` keeps unmaintained advisory checks enabled. Any ignored advisory
must include a dependency-path comment and should be removed once the upstream
dependency path is gone. The nightly scheduled CI run keeps those exceptions
visible even if no pull request touches dependency policy, and it is the run
that blocks on newly published advisories: pull requests fail only on
advisories, yanked crates, or other advisory errors their change introduces
relative to the base commit.

Both CI workspaces use the same [pinned Cargo Deny installer](../../scripts/ci/install-pinned-cargo-deny.sh).
If the release URL fails, the installer tries GitHub's release asset API for
the same archive. It verifies the pinned SHA-256 before extracting either download.

## JavaScript Advisories

`scripts/ci/js-advisory-policy.json` is the exhaustive ownership inventory for committed npm and pnpm manifests and lockfiles. `scripts/ci/js_advisory_gate.py` fails when a dependency file has no owner, has multiple owners, an audit cannot produce usable results, or a high/critical advisory is present. Any exception must record the advisory ID, a non-empty rationale, and an ISO date expiry; expired or malformed exceptions fail before network scanning. Pull requests changing any JavaScript manifest or lockfile route to this required job; there, a high/critical advisory that the base commit already locks is a warning, while new advisories and audit errors still fail. The nightly CI schedule scans all graphs without a baseline and blocks on every advisory.

## Size Policy

Binary size is tracked but not hard-gated in CI unless repo tooling enforces a monolith size limit. If a size gate is added, it runs in the fast check job.

## Frontend Tests

The shared `build-gateway-admin` action installs frozen dependencies. CI runs
its two phases in parallel. The checks phase runs `pnpm run test:install-script`,
`pnpm run test:unit`, and `pnpm exec tsc --noEmit`. The export phase runs
`pnpm build` and verifies the synced installer. Release builds run both phases
by default. The generated `apps/web/out/` directory stays ignored.

Backend-only source builds remain valid without Node and
embed an empty asset set; distributable builds must consume the generated
export so the binary includes the Admin UI. `just web-build` creates the local
export for full-product source builds.

The Settings browser test builds a fresh static export with static mock data
disabled before serving it locally and intercepting API responses. Other
browser fixtures build with mock data enabled, so their ignored `out/` cannot
be reused for this adapter test. These checks do not qualify a live gateway or
provider.

```bash
cd apps/web
pnpm run test:unit
pnpm exec tsc --noEmit
pnpm test
pnpm test:browser
```

## Non-Goals

- no telemetry pipeline
- no background analytics
- no product analytics collection; CI and release steps explicitly contact
  dependency, provenance, and publication services
