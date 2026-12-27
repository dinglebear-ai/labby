# Labby

Rust MCP gateway and operator control plane. CLI, MCP, HTTP API and UI share operations.

## Read for the task

Read nested AGENTS.md and relevant [contracts](docs/README.md).

| Change | Start here |
| --- | --- |
| Architecture | [Architecture](docs/ARCH.md), [Service onboarding](docs/dev/SERVICE_ONBOARDING.md) |
| Upstreams | [Guide](crates/labby-gateway/src/upstream/AGENTS.md), [Upstream contract](docs/services/UPSTREAM.md) |
| Code Mode/snippets | [Runner](crates/labby-codemode/AGENTS.md), [Code Mode](docs/dev/CODE_MODE.md), [Snippets](docs/services/SNIPPETS.md) |
| MCP | [Guide](crates/labby/src/mcp/AGENTS.md), [Conformance](docs/surfaces/MCP_CONFORMANCE.md) |
| Auth/access/config | [Guide](crates/labby-auth/AGENTS.md), [Access](docs/services/ACCESS.md), [Configuration](docs/runtime/CONFIG.md) |
| Errors/retries/diagnostics | [Error mapping](docs/dev/ERRORS.md), [Observability](docs/dev/OBSERVABILITY.md) |
| UI/extension | [Gateway Admin](apps/web/AGENTS.md), [Browser bridge](docs/services/BROWSER.md) |
| Skills/Artifacts/packaging | [Guide](plugins/labby/AGENTS.md), [Artifacts/Skills](docs/services/SKILLS.md), [Plugin contract](docs/PLUGINS.md) |
| Tests/docs/CI | [Testing](docs/dev/TESTING.md), [Doc upkeep](docs/dev/DOCUMENTATION.md), [CI/CD](docs/runtime/CICD.md) |

## Implementation boundaries

Put shared ops in `crates/labby/src/dispatch/` or their runtime. Adapters translate input, caller and output. Keep validation, authorization, destructive classification and retry policy below adapters.

`labby-gateway` owns upstream pools/discovery/routing, OAuth lifecycle, and the Code Mode host; `dispatch/upstream.rs` is a compatibility shim. `labby-codemode` owns the host-neutral kernel and runner protocol, not gateway catalog wiring.

`labby-apis` remains a pure SDK boundary without ambient configuration or product transports. `labby-model` is never a product dependency; unsafe code stays in `labby-winjob`/`labby-js-heap`.

Use configured MCP upstreams for external capabilities. Reserve built-ins for Labby state/lifecycle. Follow Service Onboarding and the Architecture crate map.

## Contracts to preserve

- Preserve IDs `lab://`, `ui://lab/`, MCP server key `lab`, and scopes `lab:read`, `lab`, `lab:admin`. Router tools accept `action` plus `params`; atomic projections derive their schemas from shared action metadata. CLI commands derive from Clap, not the MCP catalog.
- `ActionSpec.requires_admin` and `destructive` are independent. Restartable mutation and stdio configuration are not automatically destructive; use each surface's shared policy.
- Build Labby-owned descriptors through `permanent_tools.rs`. Wire listing and `peer_contract.rs` hashing must agree for correct `tools/list_changed`. Upstream annotations and native `ui://` identities pass through without Labby normalization.
- Enforce exposure on direct invocation/read/get, not only listing. Preserve caller, Team, route, loadout, OAuth-subject, and retained-result isolation.
- Use bounded upstream listing, not `Peer::list_all_*`. Preserve pagination, byte/deadline limits, per-upstream concurrency, refresh coalescing, and partial-failure diagnostics. A slow upstream must not stall unrelated ones. Caller cancellation is not an upstream circuit-breaker failure.
- Fence late connection/catalog publication with the OAuth lifecycle epoch and publication guard. Subject, relay, and task-peer invalidation must not permit stale results to republish.
- Preserve typed error kinds, causes, `side_effects`, and recovery until surface mapping. Code Mode uses the [tool-error contract](docs/contracts/code-mode-tool-errors.md); traces use `cli`, `mcp`, and `api` surface names. Keep SSRF, redirect, spawn-guard, filesystem, and response-budget enforcement in the owning runtime.
- Config loading owns env/.env/TOML precedence. An explicit remote target must not silently fall back to local state: see [Remote gateway authority](docs/design/REMOTE_GATEWAY_TARGET.md). Access-store changes require migration/integrity checks; current-schema validation must use one snapshot to avoid bootstrap races.

## Build and verification

Use [Justfile](Justfile), [pinned Rust](rust-toolchain.toml), [product features](crates/labby/Cargo.toml) and manifest Node/pnpm versions.

```bash
just check  # all-feature workspace compilation
just test  # all-feature workspace nextest
just lint  # drift, toolchain, reachability, Clippy, fmt
just docs-check  # generated freshness and documentation gates
just rustdoc-check  # strict Rustdoc and workspace doctests
```

Use sibling sidecar files for all tests. Production files may declare `#[cfg(test)] mod tests;` but never contain test bodies or inline test modules. Keep integration and browser tests in their own test layers.

Gateway tests: `cargo nextest run -p labby-gateway --all-features`. Nextest omits doctests. Run `bash scripts/check-feature-slices.sh` for feature changes since all-features can mask breakage. Keep `proxy-testkit` test-only. Find orphan Rust files with `just module-reachability`.

`just build` builds web assets then the all-feature `release-fast` binary. Cargo alone leaves static exports stale. Avoid `just build-release` and `just install` (install binaries) and `just host-sync` (restarts service) for compile checks. Avoid `just chat-local` for isolated previews: no browser auth, binds all interfaces.

Check each package in its directory.

| Package | Commands |
| --- | --- |
| `apps/web` | `pnpm install --frozen-lockfile`; `pnpm lint`; `pnpm test`; `pnpm test:browser`; `pnpm build` |
| `apps/chrome` | `npm ci`; `npm test`; `npm run typecheck` |
| `packages/labby-mcp` | `npm run check`; `npm test` |

`tools/verification` is a separate Cargo workspace. Use root `just verify-check`, `just verify-test`, and `just verify-lint` with serial fixtures. Testing documents live/ignored-suite prerequisites.

## Plugin primitives: source and regeneration

Author skills/references/agent metadata in plugins/labby/.apm/skills.
Never edit client copies; follow [primitive ownership](plugins/labby/AGENTS.md#primitive-ownership)
for manifests, embedding, and tools. Update behavior, descriptors, and skills
together; run python3 scripts/generate-native-plugins.py and --check.
Review generated diffs and regenerate docs after schema changes.

## UI, packaging, and documentation

Gateway Admin is a static export, not a production Node server. Reuse the [Aurora contract](docs/DESIGN.md), `@aurora` components, and typed API/auth helpers. Preserve export build IDs, generated assets, and bundle budgets. The browser bridge requires explicit site permissions and approved pairing.

Plugins own skills/MCP metadata; the binary owns setup/repair and host lifecycle. Never restore automatic install hooks. After root README edits: `node packages/labby-mcp/scripts/sync-readme.js`.

Regenerate `docs/generated/` with `just docs-generate` after metadata/CLI/schema changes; do not hand-edit catalogs. Keep standalone ACP/Marketplace/Fleet/Deploy retired; AHP host, Artifact discovery and Linux File Stash are separate contracts.

`docs/sessions/` and `docs/superpowers/` are protected history: no edits, moves, or link audits without explicit scope and the `protected-docs-approved` label. `docs/references/` is an untracked cache, not product authority.
