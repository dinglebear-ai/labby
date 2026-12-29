---
title: "Durable-State Disaster Recovery"
created: "2026-09-04"
updated: "2026-12-29"
---

# Durable-State Disaster Recovery

## Request a backup

In **Settings › Backup and restore**, choose a private folder outside the
installation and the web console's assets. **Prepare backup folder** creates
a separate recovery key if needed. Only the configured administrator or local
operator can prepare backups. Keep the key file somewhere safe, separately
from the bundles. Its location is shown on the page.

Choose **Request backup**. The next time Labby starts, it writes the bundle
before opening the databases. A request does not restart Labby. Cancel it
before startup to withdraw it. If the backup fails, Labby still starts and
reports the problem on the page. Resolve it and request another backup.

The same operations are available through the `setup` actions `backups.list`,
`backups.prepare`, `backups.request`, `backups.cancel` and `backups.check`.
MCP callers can list, request, cancel and check backups. To prepare the
destination, use the operator CLI or sign in to the console as the configured
administrator.

From the command line, run the first two commands now and the last two after
the next start, substituting the name reported by the list.

```bash
labby state prepare --folder /private/labby-backups
labby state request
labby state list
labby state check NAME
```

Use `labby state cancel` to cancel a pending request. **Check backup** verifies
a stored bundle while Labby runs. Bundles contain plaintext credentials.
There is no browser download. Follow the encryption and copy instructions
on the page before moving a bundle. On the recovery host, set
`LABBY_RECOVERY_KEY_PATH` in the shell to the private key file's absolute path
before running the offline commands.

## Offline export, verification and restore

Labby owns an offline disaster-recovery workflow for the complete selected
installation root and configured external authentication files. Stop the Labby
daemon before using it; each operation acquires the same exclusive
`lifecycle.lock` as the daemon and fails if the daemon is still running.

Before upgrading across database schema changes, retain an offline export of
the prior state. Rolling back only the executable (including installer or
host-service rollback) does not reverse database migrations.
To return to the prior release, stop the service, use the compatible exporting
binary to restore the pre-upgrade bundle, then reactivate the prior executable
and verify readiness and authenticated work. Restoration returns state to the
backup time; writes made after that snapshot are not retained. Keep a separate
export of the newer state if those writes may need recovery.

```bash
labby state export --output /secure/staging/labby-state-2026-09-04
labby state verify --bundle /secure/staging/labby-state-2026-09-04
labby state restore --bundle /secure/staging/labby-state-2026-09-04
```

Restore names the live files that the backup does not hold, and so removes, and
asks before it changes anything. Without a terminal it stops there unless you
pass `--yes`.

All three commands require `LABBY_RECOVERY_KEY_PATH` to name a separately
stored, owner-only file containing at least 32 random bytes. Keep that key
outside both `LABBY_HOME` and every backup bundle. Export authenticates the
exact manifest with HMAC-SHA256; verify and restore fail closed if the key is
missing, insecure, wrong, or the manifest was modified. Losing the key makes
the bundle unverifiable and unrestorable. Rotate it by retaining the old key
for its existing retention window and using the new key for new exports; never
overwrite the only key that authenticates retained backups.

An unusable recovery key setting, a `--bundle` that is not a backup folder, and
an `--output` that already exists are refused as `invalid_param`, naming the
option or variable, before the installation is locked or anything is written.

The backup bundle itself must also be stored outside `LABBY_HOME`. Export,
verify, and restore resolve existing path ancestors and reject both direct and
symbolic-link aliases into the installation root. Use a separate local volume
or secured staging directory before copying the bundle to off-host storage.

An export is a versioned directory containing `manifest.json` and private
payload files. Manifest version 1 records the producing Labby version, exact
installation root, original absolute path, file mode, size, and SHA-256 digest
for every file. Export walks the entire installation root, including config,
dotenv secrets, access/auth databases, snippets, gateway state,
`code-mode-artifacts/`, `code-mode-workspaces/`, and other
future state without relying on a maintained filename allowlist. It excludes
`lifecycle.lock`, `browser/browser.db.lock`, the restore transaction's
`restore.journal.json`, `agent-host/workspaces/`, the log files in `logs/`, and the caches that Labby and
Codex fill again themselves: `skill-sources/` and each Codex account's
`agent-host/codex/<account id>/tmp/` and `.tmp/`. A new host therefore has to
reach the same git servers, for skills and for Codex plugin sources. Recovery also acquires the existing browser storage
lock so a separate browser writer cannot overlap the offline operation.
Absolute `LABBY_AUTH_SQLITE_PATH` and
`LABBY_AUTH_KEY_PATH` files selected by config, dotenv, or process environment
are included when they live outside the installation root. Restore accepts such
a file when the live configuration or the bundle's own config or dotenv names
it, so a new host needs no configuration first. If only the old host's process
environment named it, set the same variable for the restore. A live
`config.toml` or `.env` that cannot be parsed does not stop a restore; it does
stop an export, which could otherwise miss external files.

`agent-host/workspaces/` holds the working files of agent sessions that have no
working directory of their own. Agents fill it with ordinary project trees,
including the symbolic and hard links that durable state refuses, so back up
anything there that you need separately. Restore neither changes nor deletes
what is in it. Because the session index does return to the backup time, a
folder can remain for a session the index no longer lists.

Restore leaves these caches alone as well. On a new host, skills from git
sources return with the first successful fetch, so that host must reach the git
server.

Everywhere else, export and restore reject symbolic-link path components,
hard-linked or non-regular files, unsafe manifest paths, destination topology collisions,
unconfigured external destinations, group/world-writable source parts, digest
or size drift, an unsupported manifest schema, a different installation root,
or a bundle from a newer or incompatible Labby version, development revisions
(`-dev.N`) included. Bundle directories are
created owner-only and payload/manifest files are created mode `0600`. Restore
verifies the complete bundle before changing live state, records its whole plan
in `restore.journal.json`, stages replacement files beside their destinations,
atomically renames each file, removes post-backup installation-root files, and
retains adjacent rollback copies until the transaction completes. A failure
puts already-changed paths back before the lifecycle lock is released. An
incomplete rollback retains its journal and reports the residual failure; see
[An interrupted restore](#an-interrupted-restore). A committed restore can report `maintenance_warning` when
cleanup fails. Inspect `labby --json state restore ...`'s `committed` field
before deciding to retry: a cleanup warning does not mean restoration failed.

The bundle contains plaintext credentials and signing material. The built-in
workflow provides authenticated integrity and filesystem permissions, not encryption. Encrypt
the verified bundle before it leaves the host using the organization's managed
backup encryption system; keep encryption keys outside the backup and test key
recovery separately. Maintain at least one encrypted, access-controlled copy in
a different failure domain. Apply retention appropriate to credential rotation
and legal requirements, and securely expire obsolete copies.

On supported platforms, an export includes both File Stash metadata and blobs
when its root remains beneath `LABBY_HOME`. Export rejects an externally
configured File Stash root because copying only the database or only the blob
tree would not be a consistent backup. After restore, prove runtime readiness
and byte integrity through an authenticated metadata lookup plus HTTP download;
successful archive extraction alone is not File Stash recovery proof. If the
Stash is blocked, or its metadata is lost, follow
[Restoring a blocked Stash](../services/STASH.md#restoring-a-blocked-stash):
copy the Stash root aside first, because files stored after the backup are
otherwise removed.

RPO and RTO are operator policies, not implicit product promises. Choose an
export schedule whose maximum interval meets the required recovery point
objective; also export after credential, access-policy, gateway, or snippet
changes that cannot wait for the next schedule. Measure the recovery time
objective with periodic offline drills: stop the service, verify and restore a
copy on an isolated host with the same absolute installation root, start Labby,
and prove readiness plus an authenticated durable-state action. Record bundle
identity, verification result, elapsed restore time, and application-level
proof without recording secrets.

Durable-state recovery currently fails closed on Windows because owner-only ACL
creation and verification are not yet implemented for this workflow. Use the
supported Unix host/container recovery path; do not copy a plaintext bundle to
Windows as a workaround.

## An interrupted restore

If a restore is stopped before it commits (a signal, a reboot, power loss), the
installation is part old and part restored. Labby then refuses to start, and
every offline command except these refuses to run, until you settle it:

- `labby state restore --bundle DIR` undoes the interrupted restore and then
  runs a complete one.
- `labby state export --output DIR` undoes it, says so, and exports the state
  from before the interrupted restore.

`labby state verify` only checks a bundle and changes nothing.

Undoing puts files back only where nothing would be lost. If a file changed
after the interruption, for example because it was edited or an older Labby was
started, both commands stop, change nothing, and list the files. Where such a
file existed before the restore, that copy is beside it, named
`.NAME.labby-rollback-ID`. Either move the listed files out of the installation
and run the command again to go back to the earlier state, or remove `restore.journal.json` to keep the installation
as it is. In the second case, check that no file is missing whose rollback copy
is still there, and remove the copies you no longer need.
