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
