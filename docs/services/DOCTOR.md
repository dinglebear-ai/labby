---
title: "Doctor Service"
created: "2026-08-18"
updated: "2026-08-23"
---

# Doctor Service

The `doctor` service is Labby's always-on diagnostic surface for local system, authentication, access-store, OAuth relay, and reverse-proxy readiness. It is available through CLI, MCP, and HTTP API.

The generated [action catalog](../generated/action-catalog.md) is authoritative for exact parameters, scopes, and result schemas.

## Current Actions

- `capabilities.status` reports configured capability readiness and degradation.
- `system.checks` runs the local system diagnostic set.
- `auth.check` validates current authentication readiness.
- `access.check` inspects access-store readiness and filesystem safety without creating, migrating, repairing, or otherwise modifying the store.
- `oauth.relay.check` checks callback-relay state and optionally probes configured targets; it requires `lab:admin`.
- `proxy.check` validates a requested app/MCP/backend route combination.
- `proxy.preflight` checks configured reverse-proxy prerequisites.
- `audit.full` streams the combined diagnostic findings, including exactly one local access-store finding.
- `help` and `schema` provide discovery metadata.

Doctor is diagnostic. It reports structured findings and recovery guidance rather than silently repairing state. Repair belongs to the `setup` service.

Local subprocess probes use one process-wide five-probe admission budget across
all concurrent audits, plus per-probe and aggregate deadlines. Dropping an HTTP
SSE audit stream cancels its producer and active subprocess tree; disconnected
clients do not leave detached diagnostic work running.

`system.checks` includes `config:backup-retention`. A warning means the bounded
post-commit retention pass could not converge (more than 10 copies or more than
64 MiB remain). Preserve the newest `config.toml.bak.*` recovery point, verify
the active configuration, and follow the recovery procedure in
[Configuration](../runtime/CONFIG.md); doctor never deletes backups.

`system.checks` and `capabilities.status` also report `capability:<code>`
findings. They run the same offline `labby serve` config validations as the
`setup check` `config` check, and `capability:startup_config` is the OK finding
when those pass. A fatal problem is a failure; a problem that lets `labby serve`
start with a capability missing is a warning. When doctor runs inside a serving
process, each subsystem that started degraded is a failed `capability:<code>`
finding (for example `capability:artifacts_unavailable`) with the full startup
error chain, and it replaces a configuration warning with the same code. A
standalone `labby doctor system` is a separate process, so it reports only the
configuration findings.

## Readiness codes

The public `/ready` probe reports only codes, without detail, in its `degraded`
list. These are all the codes for a degraded process. Each one except
`access_setup_pending` and `access_blocked` is recorded once at startup, stays
until the process restarts, and has a `capability:<code>` finding in the serving
process. Those two show the state of the access store that the process holds: it
is read at startup and again only when owner setup runs in that process, so a
store that is repaired or damaged later changes `/ready` only after a restart.
`access.check` inspects the store on disk at the time of the call.

| Code | Meaning |
| --- | --- |
| `access_blocked` | The access store is insecure, corrupt, newer-schema, locked, read-only, or unavailable. See `access.check`. |
| `access_setup_pending` | The access store exists but is uninitialized, or a prepared owner bootstrap or migration has not completed. See `access.check`. |
| `access_unavailable` | The access store was blocked, or its path could not be resolved, at startup. |
| `actor_key_unavailable` | The actor-key secret could not be loaded, so activity records carry no actor key. |
| `artifacts_unavailable` | Skill Library startup failed; Artifact services answer `service_unavailable`. |
| `bootstrap_degraded` | First-run setup could not prepare the local environment. |
| `bootstrap_env_reload_degraded` | First-run setup could not reload the environment file it generated. |
| `codemode_journal_unavailable` | Code Mode journaling is enabled but its store did not open. |
| `file_stash_unavailable` | File Stash is enabled but its runtime is blocked. `/ready` then answers 503 with `pending`, so only doctor shows this code. |
| `gateway_feature_unavailable` | Upstreams are configured but this build has no gateway feature. |
| `gateway_import_degraded` | Discovery or auto-import of external MCP configurations failed. |
| `host_allowlist_wildcard_ignored` | The allowed MCP hosts contain `*`, which Labby ignores. |
| `host_validation_disabled` | `LABBY_HOST_VALIDATION_DISABLED=1` turns off DNS-rebinding protection. |
| `oauth_relay_unavailable` | The public OAuth callback relay registry did not load. |
| `openapi_provider_degraded` | At least one configured OpenAPI spec was omitted, only partly loaded, or has no allowed operation. |
| `remote_host_not_allowed` | Labby binds a non-loopback address but no non-loopback host is allowed. |
| `stdio_upstream_runtime_suppressed` | A nested stdio process does not start upstreams. Such a process has no `/ready`; doctor inside it reports the code. |
| `task_routes_unavailable` | The task route store did not open, so MCP task creation is refused. |
| `usage_telemetry_unavailable` | Usage telemetry is enabled but its store did not open. |

## Configuration codes

These codes appear only as doctor findings, never in `/ready`. Doctor shows one
finding per code; `labby setup check` lists every problem. When `config.toml`
cannot be loaded, the `labby doctor` command stops with that error instead of
reporting findings, so `config_invalid` for such a file comes from a serving
process whose configuration broke after it started:

| Code | Severity | Meaning |
| --- | --- | --- |
| `startup_config` | OK | The configuration validations passed. |
| `config_invalid` | failure | `config.toml` could not be located, loaded, or validated; `labby serve` exits. |
| `gateway_feature_required` | failure | Protected MCP routes are configured but this build has no gateway feature; `labby serve` exits. |
| `artifact_source_disabled` | warning | At least one `[[artifacts.sources]]` entry was rejected and is disabled on every path. |
| `config_key_ignored` | warning | `config.toml` holds at least one key that Labby does not read. |

The offline validations can also warn with `artifacts_unavailable` and the
host and gateway codes above.

## Access-store health

`access.check` returns one agent-safe `access` / `store` finding. It does not expose database paths, SQL, identities, or raw storage errors. Its stable health classifications project to findings as follows:

| Classification | Severity | Operator response |
| --- | --- | --- |
| `ready` | OK | No action required. |
| `missing` | warning | Run the explicit owner-bootstrap workflow before enabling access enforcement. |
| `uninitialized` | warning | Initialize or migrate the store and complete owner bootstrap before enforcement. |
| `prepared` | warning | Start Labby and consume the one-time owner-bootstrap proof. |
| `insecure` | failure | Secure the state directory, database, and any SQLite sidecars. |
| `corrupt` | failure | Restore or explicitly repair the store before enforcement. |
| `newer_schema` | failure | Upgrade Labby to a version that supports the store schema. |
| `locked` | failure | Retry after the concurrent database operation or checkpoint completes. |
| `read_only` | failure | Restore writable, owner-only access. |
| `unavailable` | failure | Verify the configured path and filesystem availability. |

Missing and uninitialized stores are advisory only while access enforcement remains disabled. All other non-ready states fail closed for readiness. Neither `access.check` nor `audit.full` performs owner bootstrap or changes access-control state.

## Related Docs

- [Setup](./SETUP.md)
- [Operations](../OPERATIONS.md)
- [OAuth](../runtime/OAUTH.md)
- [Reverse proxy](../runtime/REVERSE_PROXY.md)
- [Errors](../dev/ERRORS.md)
