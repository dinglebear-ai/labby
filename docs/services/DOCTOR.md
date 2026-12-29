---
title: "Doctor Service"
created: "2026-08-18"
updated: "2026-12-25"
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
SSE audit stream cancels its producer and cleans up the active probe subprocesses
it manages. This is not a guarantee that independently detached programs stop
when the client disconnects.

`system.checks` includes `config:backup-retention`. A warning means the bounded
post-commit retention pass could not converge (more than 10 copies or more than
64 MiB remain). Preserve the newest `config.toml.bak.*` recovery point, verify
the active configuration, and follow the recovery procedure in
[Configuration](../runtime/CONFIG.md); doctor never deletes backups.

`system.checks` reports `stdio:file-isolation` when the installed configuration
has an enabled [local command](./UPSTREAM.md#stdio-upstream). It is a warning
where Labby starts those servers without file isolation, which is everywhere but
in the Linux host service. It speaks for the process that runs doctor: a
standalone `labby doctor` is not the host service, so ask the running Labby, for
example in the web console, about its own. No other result says anything about
the files that these servers can read.

`system.checks` and `capabilities.status` also include the same offline `labby serve` config validations as the `setup check` `config` check: `capability:startup_config` when all pass, or else one `capability:<code>` finding for each problem, so two ignored settings give two `capability:config_key_ignored` findings. The installation root must be a real directory owned by the account that runs Labby, outside system directories and writable only by its owner. A fatal problem is a failure; a problem that would leave Artifact services unavailable, or disable one configured Artifact source on every path, is a warning. When doctor runs inside a serving process, each subsystem that started degraded appears as a failed `capability:<code>` finding (for example `capability:artifacts_unavailable`) with the full startup error chain, in place of what the config predicted for that code. The public `/ready` probe reports only the codes.

On Unix, `system.checks` includes `config:installation-root/.env:permissions` when `.env` exists. A warning means that group or other users have access to that secrets file; run `chmod 600` on it.

`system.checks` measures the volumes that hold the installation root, the logs,
File Stash, and Code Mode artifacts. `disk:<name>` warns from 90% use, and
`disk:<name>:write` fails when a small nameless test file cannot be written and
stored. A directory on the same volume as the installation root is not listed
again.

`system.checks` also opens the files that `labby serve` opens at startup:
`installation-id`, the auth store, `usage.db`, `task-routes.db`,
`codemode_journal.db`, the agent inbox, and the File Stash database. They are
opened read-only, and nothing is created or repaired. A damaged file, or one from
a newer Labby, is a failed `state:<file>` finding with its path and what does not
work without it. `setup check` includes the same result as its `state_files`
check. Damage inside a table is not detected.

## Readiness codes

The public `/ready` probe reports only codes, without detail, in its `degraded`
list. These are all the codes for a degraded process. The serving process records startup failures as `capability:<code>` findings.
Log and state storage checks can recover while the process runs. `file_stash_unavailable` also appears when recovery blocks the store
later; doctor then has no finding and the cause is in the server log. The two
access codes show the state of the access store that the process holds: it
is read at startup and again only when owner setup runs in that process, so a
store that is repaired or damaged later changes `/ready` only after a restart.
`access.check` inspects the store on disk at the time of the call.

| Code | Meaning |
| --- | --- |
| `access_blocked` | The access store is insecure, corrupt, newer-schema, locked, read-only, or unavailable. See `access.check`. |
| `access_setup_pending` | The access store exists but is uninitialized, or a prepared owner bootstrap or migration has not completed, or the store is gone after accounts were set up. See `access.check`. |
| `access_unavailable` | The access store was blocked, or its path could not be resolved, at startup. |
| `actor_key_unavailable` | The actor-key secret could not be loaded, so activity records carry no actor key. |
| `agent_notifications_unavailable` | The durable agent inbox failed to open, so agent notifications are off. |
| `agent_events_delivery_unavailable` | A configured MCP Events webhook worker could not establish local work admission, so webhook delivery was withheld. Poll and push streams do not require that worker. |
| `artifacts_unavailable` | Skill Library startup failed; Artifact services answer `service_unavailable`. |
| `bootstrap_env_reload_degraded` | First-run setup could not reload the environment file it generated. |
| `browser_sessions_unavailable` | The auth store is unavailable in bearer mode, so browser sign-in is off. |
| `codemode_journal_unavailable` | Code Mode journaling is enabled but its store did not open. |
| `file_stash_unavailable` | [File Stash](./STASH.md) is enabled but its store is blocked. |
| `gateway_feature_unavailable` | Upstreams are configured but this build has no gateway feature. |
| `log_file_unavailable` | Labby cannot write records to the log directory. |
| `gateway_import_degraded` | Discovery or auto-import of external MCP configurations failed. |
| `host_allowlist_wildcard_ignored` | The allowed MCP hosts contain `*`, which Labby ignores. |
| `host_validation_disabled` | `LABBY_HOST_VALIDATION_DISABLED=1` turns off DNS-rebinding protection. |
| `oauth_relay_unavailable` | The public OAuth callback relay registry did not load. |
| `openapi_provider_degraded` | At least one configured OpenAPI spec was omitted, only partly loaded, or has no allowed operation. |
| `remote_host_not_allowed` | Labby binds a non-loopback address but no non-loopback host is allowed. |
| `stdio_upstream_runtime_suppressed` | A nested stdio process does not start upstreams. Such a process has no `/ready`; doctor inside it reports the code. |
| `task_routes_unavailable` | The task route store did not open, so MCP task creation is refused. |
| `state_storage_unwritable` | The installation root cannot accept writes. |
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
| `installation_root_unusable` | failure | `labby serve` cannot use the installation root. A warning when root inspects another account's installation. |
| `auth_config_invalid` | failure | `labby serve` would refuse the HTTP authentication settings from `config.toml` or the environment. |
| `gateway_feature_required` | failure | Protected MCP routes are configured but this build has no gateway feature; `labby serve` exits. |
| `artifact_source_disabled` | warning | At least one `[[artifacts.sources]]` entry was rejected and is disabled on every path. |
| `config_service_retired` | warning | `config.toml` still names a built-in service that Labby removed. |
| `config_key_ignored` | warning | `config.toml` holds at least one key that Labby does not read. |

The offline validations can also warn with `artifacts_unavailable` and the
host and gateway codes above.

## Access-store health

`access.check` returns one agent-safe `access` / `store` finding. It does not expose database paths, SQL, identities, or raw storage errors. Its stable health classifications project to findings as follows:

| Classification | Severity | Operator response |
| --- | --- | --- |
| `ready` | OK | No action required. |
| `missing` | warning | Run the explicit owner-bootstrap workflow before enabling access enforcement. |
| `uninitialized` | warning | Initialize the store and complete owner bootstrap before enforcement. |
| `migration_required` | warning | Stop Labby and run `labby state access migrate`; the finding names the found and needed schema. Users are kept, and owner bootstrap does not apply. |
| `insecure` | failure | Secure the state directory, database, and any SQLite sidecars. |
| `corrupt` | failure | Restore or explicitly repair the store before enforcement. |
| `newer_schema` | failure | Upgrade Labby to a version that supports the store schema. |
| `locked` | failure | Retry after the concurrent database operation or checkpoint completes. |
| `read_only` | failure | Restore writable, owner-only access. |
| `unavailable` | failure | Verify the configured path and filesystem availability. |

Missing, uninitialized and older-schema stores are advisory only while access enforcement remains disabled. All other non-ready states fail closed for readiness. Neither `access.check` nor `audit.full` performs owner bootstrap or changes access-control state.

## Related Docs

- [Setup](./SETUP.md)
- [Operations](../OPERATIONS.md)
- [OAuth](../runtime/OAUTH.md)
- [Reverse proxy](../runtime/REVERSE_PROXY.md)
- [Errors](../dev/ERRORS.md)
