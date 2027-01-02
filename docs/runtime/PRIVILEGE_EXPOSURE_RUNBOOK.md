---
title: "If someone had admin rights they shouldn't have had"
created: "2026-09-13"
updated: "2027-01-02"
---

# If someone had admin rights they shouldn't have had

Follow these steps when someone may have had admin rights in Labby by mistake. They help you keep the evidence, find out what was changed, replace passwords and keys, and go back to settings you trust.

## The case we know of: every allowed email was an admin

Before PR #637, everyone who signed in to the web console with an allowed email got all the rights set for the static token, by default `lab:read lab:admin`. So every allowed person could use admin actions, not only `LABBY_AUTH_ADMIN_EMAIL`. The most serious ones:

- `setup` `draft.set` / `draft.commit` and `settings.env.update` write to Labby's `$LABBY_HOME/.env`. They can change `LABBY_MCP_HTTP_TOKEN`, `LABBY_AUTH_ADMIN_EMAIL`, `LABBY_GOOGLE_CLIENT_SECRET`, the list of allowed emails and the settings of your servers. The changes take effect at the next restart.
- Running `snippets`, reading `server_logs`, and the `state` and `git` calls in Code Mode. With these, an admin can read or change files in the workspace and Git repositories.

The fix stops this from the moment you install it. It doesn't undo anything that was written before. The time to look at starts when the first email other than the admin's was allowed, and ends when the fixed version runs on the server. [Who gets in and what they may do](./OAUTH.md#who-gets-in-and-what-they-may-do) describes how it works now.

## 1. Keep the evidence

Before you change anything:

1. Take a snapshot of the server, if it can do that.
2. Copy `$LABBY_HOME/access.db` and `$LABBY_HOME/auth.db` in a way that keeps them whole: with SQLite's online backup or `VACUUM INTO`, or by stopping the service and copying each database together with its WAL file. Don't copy only the database file while Labby runs. See [OPERATIONS.md](../OPERATIONS.md#keep-the-sign-in-data-safe) and [MIGRATION.md](../access-control/MIGRATION.md).
3. Copy `$LABBY_HOME/.env`, `$LABBY_HOME/config.toml` and every `.env.bak.*` and `config.toml.bak.*` file. Keep their permissions at `0600`.
4. Save the service's log for that time. If they exist, also copy `codemode_journal.db`, `code-mode-runs.db` and `usage.db` in the same safe way, and the folders `code-mode-workspaces/` and `code-mode-artifacts/` in `LABBY_HOME`.

These copies hold passwords and keys. Protect them like the originals.

## 2. Look for changed settings

Compare `.env` and `config.toml` with the newest copy that you know is good. When Labby changes them, it leaves `.env.bak.<timestamp>` and `config.toml.bak.<nanos>.<pid>.<counter>` files. Backups you made yourself count too.

Check at least:

- `LABBY_AUTH_ADMIN_EMAIL`, `LABBY_AUTH_ALLOWED_EMAIL_DOMAINS`, `LABBY_AUTH_VIEWER_EMAIL_DOMAINS` and the allowed emails (`GET /v1/auth/allowed-emails`)
- `LABBY_MCP_HTTP_TOKEN`, `LABBY_GOOGLE_CLIENT_ID`, `LABBY_GOOGLE_CLIENT_SECRET` and any Authelia settings
- `LABBY_AUTH_MODE`, `LABBY_PUBLIC_URL`, and the settings for redirect addresses and app registration
- your servers, above all the commands of stdio servers and the servers' bearer tokens
- protected routes and saved snippets

If there is a change that no admin made, assume that someone broke in.

## 3. Look at what was done

Labby's access database records only changes to access. Settings changed through `setup` aren't in `access_audit`, so look for those in the service's log.

Open a read-only copy of `access.db`, for example with `sqlite3 -readonly copy.db`:

```sql
-- Access mutations in the window (occurred_at is Unix seconds).
SELECT occurred_at, actor_principal_id, action, target_kind, decision, reason_code
  FROM access_audit
 WHERE occurred_at BETWEEN :start AND :end
 ORDER BY occurred_at;

-- Proof and product-credential security events.
SELECT occurred_at, event_kind, decision, reason_code
  FROM access_security_events
 WHERE occurred_at BETWEEN :start AND :end
 ORDER BY occurred_at;
```

Look for changes that the owner didn't make: `access.platform_admin.grant`, people added to a Team or given another role, invitations, and new keys or tokens.

In the service's log, look at web console sessions of anyone but the admin: `setup` actions (`draft.set`, `draft.commit`, `settings.env.update`), `snippets` that were run, and `server_logs` that were read.

For Code Mode, look for entries with `service=code_mode` and the action `codemode`. Compare their run IDs and times with the journal, with changes in the workspace and with your Git remotes. Look into every change, and replace any service-user or OpenAPI passwords and keys that could be reached in that time.

## 4. Replace passwords and keys

Replace everything that an admin could read or change:

- `LABBY_MCP_HTTP_TOKEN`. Afterwards, update every script and app that uses it.
- The Google OAuth client secret (`LABBY_GOOGLE_CLIENT_SECRET`): first at Google, then in `.env`. Do the same for the Authelia client secret if you use it.
- The key that signs access tokens (`LABBY_AUTH_KEY_PATH`, by default `~/.labby/auth-jwt.pem`). When you replace it and restart every Labby that issues tokens, access tokens stop working. Web console sessions and stored refresh tokens don't, so end those separately. See [OPERATIONS.md](../OPERATIONS.md#keep-the-sign-in-data-safe).
- Every bearer token under `[[artifacts.sources]]`, and every bearer token or API key for a server in `.env`.

**Don't replace `LABBY_TOKEN_ENCRYPTION_KEY` in this step without a plan.** Without the old key, Labby can't read the sign-ins it has stored for your servers.

Make these changes in the `.env` that the service uses, and then restart the service.

`just mcp-token` replaces only `LABBY_MCP_HTTP_TOKEN`, in `$LABBY_HOME/.env` of the user who runs it (by default `~/.labby/.env`). It prints the path of that file, not the token. It doesn't restart Labby, and it doesn't change the `.env` of a service or container with another Labby folder. So compare the path with the service's `.env` before you count on it.

## 5. End old sessions and check who is in charge

1. Remove each allowed email (`DELETE /v1/auth/allowed-emails/{email}`), and add it again if you still want it. Removing one ends that person's web console sessions, refresh tokens, unfinished sign-ins and stored sign-ins at the provider. Only the admin from the settings can do this, signed in to the web console.
2. Check that the fixed version runs, and that someone with an allowed email who isn't the owner no longer has `lab:admin`.
3. Sign in as the owner and open `GET /auth/session`. `authority_state` must be `ready`, and `capabilities` must contain `platform.manage`.
4. Check who is a platform admin, in the `platform_administrators` table of your copy. The `access` service can't list them yet. Take away rights that shouldn't be there with `access.platform_admin.revoke`.

If the owner was changed or lost, follow [Owner recovery](../services/ACCESS.md#owner-recovery).

## Go back to earlier settings

`labby host service rollback` brings back only the program and the service file. It doesn't touch `config.toml`, `.env`, its backups or the extra service files in `/etc/systemd/system/labby.service.d`, so a password you replaced stays replaced.

Labby has no command to bring back settings. Do it by hand:

1. Stop the service.
2. Copy the `config.toml.bak.*` (and `.env` backup) you want over the current file. Keep the permissions (`0600`) and the owner.
3. Run `labby setup check --json` for the Labby folder you changed. Its `config` check reads the file the same way Labby does at startup. Fix what it reports as blocking, and start the service. Then look at `/ready` and run `labby doctor`, to see that Labby works and not only that its settings are right.
4. Keep the file you replaced so that you can look at it later. Don't delete it.

## Related docs

- [How people and apps sign in](./OAUTH.md)
- [Who can do what](../services/ACCESS.md)
- [Back up Labby and restore it](./DISASTER_RECOVERY.md)
- [Run Labby as a service](./HOST_GATEWAY.md)
- [Access-control threat model](../access-control/THREAT_MODEL.md)
