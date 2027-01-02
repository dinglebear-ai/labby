---
title: "Back up Labby and restore it"
created: "2026-09-04"
updated: "2027-01-02"
---

# Back up Labby and restore it

Labby can copy everything it keeps on the server into one folder, check that copy and put it back. You do this while Labby is stopped. All 3 commands take the lock (`lifecycle.lock`) that a running Labby holds, so they fail if Labby still runs.

```bash
labby state export --output /secure/staging/labby-state-2026-09-04
labby state verify --bundle /secure/staging/labby-state-2026-09-04
labby state restore --bundle /secure/staging/labby-state-2026-09-04
```

- `export` makes the backup.
- `verify` checks a backup and changes nothing.
- `restore` puts a backup back. It first names the files that the backup doesn't have and that it will therefore remove, and asks before it changes anything. Without a terminal it stops there unless you pass `--yes`.

## Before you start: make a recovery key

All 3 commands need a recovery key: a file with at least 32 random bytes that only you can read. `LABBY_RECOVERY_KEY_PATH` says where it is. Keep it outside `LABBY_HOME` and outside every backup.

Labby signs the list of files in the backup with this key (HMAC-SHA256). `verify` and `restore` refuse to go on if the key is missing, wrong or readable by others, or if the list was changed.

**If you lose the key, you can't check or restore the backup.** To change keys, use the new key for new backups, and keep the old one for as long as you keep the backups made with it. Never overwrite the only key for a backup you still have.

Labby refuses these mistakes as `invalid_param` and names the option or variable, before it locks or writes anything: a recovery key setting it can't use, a `--bundle` that isn't a backup folder, and an `--output` that already exists.

## Make a backup before you update

An update can change Labby's databases. Going back to the old program, with the installer or with `labby host service rollback`, doesn't change them back. So make a backup before such an update.

To return to the old version:

1. Stop the service.
2. Restore the backup from before the update, with the Labby version that made it.
3. Put the old program back.
4. Check that Labby is ready and that something you need to sign in for works.

A restore takes you back to the time of the backup. Anything written since then is gone. If you may need it, make a backup of the newer state first.

## Where to keep backups

Keep backups outside `LABBY_HOME`. Labby checks this, also through symbolic links, and refuses a path that leads back into it. Write the backup to another disk or a protected folder first, and then copy it to another machine.

**A backup holds your passwords and signing keys in plain text.** Labby can tell you whether a backup was changed, and it sets file permissions, but it doesn't encrypt.

- Encrypt a checked backup before it leaves the server, with the backup tool you already use.
- Keep the encryption keys apart from the backup, and test that you can get them back.
- Keep at least 1 encrypted copy, with limited access, in a place that won't fail together with the server.
- Decide how long to keep backups, with your password changes and legal rules in mind, and delete old ones safely.

## What a backup holds

A backup is a folder with `manifest.json` and the files themselves. The manifest (version 1) records the Labby version, the exact path of the Labby folder, and for each file its full original path, permissions, size and SHA-256 hash.

Labby copies its whole folder, not a fixed list of files. That includes settings, secrets in `.env`, the access and sign-in databases, snippets, server data, `code-mode-artifacts/`, `code-mode-workspaces/`, and whatever later versions add.

If `LABBY_AUTH_SQLITE_PATH` or `LABBY_AUTH_KEY_PATH` names a file outside that folder by its full path, that file is in the backup too, whether the setting comes from `config.toml`, `.env` or the process environment.

On supported systems a backup also holds the [Stash](../services/STASH.md), both its database and its files, as long as it lives inside `LABBY_HOME`. If the Stash is somewhere else, the export is refused, because a copy of only the database or only the files would be of no use.

### What is left out

- `lifecycle.lock`, `browser/browser.db.lock` and `restore.journal.json`, the notes of a running restore. Labby also takes the browser lock, so that nothing else writes there meanwhile.
- The log files in `logs/`.
- Caches that Labby and Codex fill again themselves: `skill-sources/`, and `agent-host/codex/<account id>/tmp/` and `.tmp/` of each Codex account. A new server therefore has to reach the same git servers, for skills and for Codex plugins. Skills from git come back with the first download that works.
- `agent-host/workspaces/`, the working files of agent sessions that have no folder of their own. They are ordinary project folders and can hold symbolic and hard links, which a backup doesn't accept. Back up what you need there yourself. A restore neither changes nor deletes anything in it. Because the list of sessions does go back in time, a folder can stay for a session that is no longer listed.
- `agent-host/claude-logins/`, the Claude accounts with [Claude Code's own login](../services/AGENT_HOST.md#claude-codes-own-login). Labby doesn't copy that login, so on a new server these accounts show as not signed in: sign in to each again. Their chats are in `~/.claude`, or where `env` under `[agent_host.claude]` puts them. If Labby can write in neither, as with its own Linux service, they are in `agent-host/claude-logins/shared/`, which the backup leaves out too.

## Restore on a new server

The new server must use the same path for the Labby folder. It needs no settings first: Labby accepts a file outside the folder when the live settings or the backup's own `config.toml` or `.env` names it. Only if the old server named it just in its process environment do you have to set the same variable for the restore.

A live `config.toml` or `.env` that Labby can't read doesn't stop a restore. It does stop an export, which could otherwise miss files outside the folder.

## What Labby refuses

Export and restore stop when they find one of these:

- a symbolic link in a path, a hard-linked file, or something that isn't a regular file
- an unsafe path in the manifest, or paths that clash with each other at the destination
- a file outside the Labby folder that no setting names
- a file or folder that a group or everyone can write to
- a size or hash that doesn't match
- a manifest version that Labby doesn't support
- a different path for the Labby folder
- a backup from a newer Labby, or one that doesn't fit this version. This includes development versions (`-dev.N`).

Backup folders are made so that only their owner can open them, and their files have mode `0600`.

**Backups don't work on Windows yet.** Labby can't set and check owner-only permissions there, so the commands refuse to run. Use a supported Unix server or container. Don't copy an unencrypted backup to Windows to get around this.

## How a restore works

Labby checks the whole backup before it changes anything. It writes its plan to `restore.journal.json`, puts each new file next to the one it replaces, and then swaps them one by one. It removes files that were added to the Labby folder after the backup, and keeps the old copies until everything is done.

If something fails, Labby puts back what it had already changed before it lets go of the lock. If it can't put everything back, it keeps the plan and tells you what is left: see [An interrupted restore](#an-interrupted-restore).

A restore that worked can still show `maintenance_warning`, when cleaning up afterwards failed. So look at the `committed` field of `labby --json state restore ...` before you try again. The warning alone doesn't mean that the restore failed.

Afterwards, check that Labby is ready. Then check the Stash: look up a file while signed in and download it over HTTP. That the restore finished isn't proof that your files are fine. If the Stash is blocked or its database is lost, follow [Restoring a blocked Stash](../services/STASH.md#restoring-a-blocked-stash). Copy the Stash folder somewhere else first, because files stored after the backup are otherwise removed.

## Plan and practice

How much you can afford to lose, and how long you can be without Labby, is for you to decide. Labby promises neither.

- **How often:** make backups often enough that you can live with losing what came after the last one. Also make one after changing passwords, access rules, servers or snippets, if that can't wait for the next one.
- **How long a restore takes:** try it from time to time. Stop the service, check a copy and restore it on a separate machine with the same path for the Labby folder. Start Labby, and check that it is ready and that something that needs a sign-in and stored data works.

Write down which backup you used, whether it passed the check, how long the restore took and what you tested. Leave secrets out of those notes.

## An interrupted restore

If a restore is stopped before it finishes, by a signal, a restart or a power cut, part of the Labby folder is old and part is restored. Labby then refuses to start, and every offline command refuses to run, except these 2, which settle it:

- `labby state restore --bundle DIR` undoes the interrupted restore and then runs a complete one.
- `labby state export --output DIR` undoes it, says so, and backs up the state from before the interrupted restore.

`labby state verify` still works too, because it only checks a backup and changes nothing.

Undoing puts files back only where nothing would be lost. If a file changed after the interruption, for example because you edited it or started an older Labby, both commands stop, change nothing and list those files. If such a file existed before the restore, that copy is beside it, named `.NAME.labby-rollback-ID`. You then have 2 choices:

- **Go back to the state before the restore.** Move the listed files out of the Labby folder and run the command again.
- **Keep the folder as it is.** First check that no file is missing whose `.NAME.labby-rollback-ID` copy is still there. Then remove `restore.journal.json` and the copies you no longer need.
