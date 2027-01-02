---
title: "Look after Labby"
created: "2026-07-30"
updated: "2027-01-02"
---

# Look after Labby

This page is for the person who runs Labby: how to check it, keep its data safe, and fix what goes wrong. At the end are the parts for people who test and release it.

## Check that Labby works

### `labby doctor`

`labby doctor` checks everything, and changes nothing: the system, the sign-in, the gateway and the relay that passes sign-ins on. Run it as the user that runs Labby. Anyone else, root included, can't judge its private files.

| Command | What it checks |
| --- | --- |
| `labby doctor` | Everything |
| `labby doctor system` | The computer |
| `labby doctor auth` | The sign-in. With `--live` it also asks the provider. |
| `labby doctor proxy` | Sharing a local server |
| `labby doctor relay` | The sign-in relay. With `--probe-targets` it also tries the machines behind it. |

Add `--json` for a script. The exit code is 0 when all is well, 1 for warnings and 2 when something failed. Settings that you don't use count as fine, such as OAuth keys when you sign in with a token, the relay, or `cargo`. There is no way to check a single service, and no quick mode.

The full check also asks the running gateway how your servers are and what it has to do without. If no gateway answers at the configured address, `gateway` / `daemon` is a warning. If you chose a gateway with `--server`, a context or `LABBY_SERVER_URL` and it can't be used, it is a failure.

### `labby gateway status` and `labby server status`

`labby gateway status` says whether Labby runs and how its connections are. `labby server status` shows your servers and their programs.

### If Labby says that a file is damaged

Labby notes the programs of your stdio servers in `config.runtime.json`, beside `config.toml`. Don't edit it. If it is damaged, the next command that needs it, such as `labby server add` or `labby gateway reload`, fails once with `is corrupt and was quarantined at` and the name of a copy, `config.runtime.corrupt-<timestamp>.json`. **Run the command again.** Labby then starts a new file. The failed command changed nothing, so you don't get a server twice. You can look at the copy, or delete it.

With these two messages nothing was moved, and trying again doesn't help until you fix the cause:

- `failed to read gateway runtime state`: Labby couldn't read the file, for example because it isn't allowed to.
- `could not be quarantined`: the file is damaged and couldn't be renamed, for example because the folder can't be written to.

### Messages for you

**Settings**, then **Notifications** shows stored messages. They come from `$LABBY_HOME/notifications.json` (normally `~/.labby/notifications.json`), and `GET /v1/notifications` gives them to an admin (`lab:admin`). Labby doesn't write new ones, so without that file the list is empty. If the file can't be read, `labby serve` warns, and the page and the route say that it isn't available (`503`, `service_unavailable`) until you repair or remove the file and restart Labby.

This has nothing to do with the inbox for agents at `POST /v1/notifications/agent`, which [Messages to agents](dev/AGENT_NOTIFICATIONS.md) explains, or with telling apps that the tools have changed. The code is in the [store](../crates/labby/src/notifications.rs) and the [route](../crates/labby/src/api/services/notifications.rs).

## Keep the sign-in data safe

With `LABBY_AUTH_MODE=oauth`, two files hold the sign-ins:

- `$LABBY_HOME/auth.db` (normally `~/.labby/auth.db`): which apps and people are signed in
- `$LABBY_HOME/auth-jwt.pem` (normally `~/.labby/auth-jwt.pem`): the key that Labby signs its tokens with

What holds for them:

- **Only you can read them.** On Unix, Labby makes them with `0600`, and refuses files that others can read. On Windows, only the current user has access. The same goes for `.env`, its drafts and backups, and the files beside the database (WAL and SHM).
- If the very first start was cut short and left an empty `auth.db` that others can read, the next start replaces it. One with data in it is always refused until you have checked it and run `chmod 600`.
- **OAuth needs an admin.** `LABBY_AUTH_ADMIN_EMAIL` names one or more admins by their confirmed email address. Without it, nobody gets in. You choose exactly one way to sign in: Google, Authelia, Linear or another OpenID Connect provider.
- Google's and Authelia's tokens never leave Labby. To renew a Google sign-in, Labby needs Google's refresh token. For Authelia it renews its own sign-in by its own rules.
- The database is in SQLite's WAL mode, with a few connections. A change that first reads takes the write lock right away, so it waits for another writer and doesn't fail at once.

### Back it up

**Don't copy `auth.db` alone while Labby runs.** The newest changes may still be in `auth.db-wal`. Either use SQLite's online backup, or stop Labby and copy these together, as one encrypted backup:

- `auth.db` and the access database, if there is one
- `auth-jwt.pem`
- the key in `LABBY_TOKEN_ENCRYPTION_KEY`, encrypted separately. **Without it, the stored Google sign-ins can't be recovered.**

Whoever has such a backup can sign in as anyone. Decide how long you keep it and how you destroy it.

### Put it back

1. Restore into a separate `LABBY_HOME`.
2. Give the files their owner and permissions back.
3. Run SQLite's integrity check.
4. Try to sign in, use a token, renew it and take it back.
5. Only then use it for real.

It is worth doing this on a schedule. Our own CI runs `scripts/ci/auth_backup_restore_drill.py` whenever the sign-in code changes. It restores the database and both keys, decrypts the stored sign-ins and checks an old token.

### Sign people and apps out

- **One person:** take back their browser sessions, their sign-ins at the provider and the apps they approved, and end their open connections to your servers. The `session.invalidate` entry in the log says how many ended.
- **Everyone's access tokens:** replace `auth-jwt.pem` and restart every Labby that uses it. This doesn't end browser sessions or the long-lived sign-ins in the database. It is the last resort, and doesn't replace signing out one person.
- **Everything:** deleting `auth.db` removes all registered apps, open sign-ins, codes and refresh tokens.

If you think that someone misused admin access, follow [What to do when admin access leaked](./runtime/PRIVILEGE_EXPOSURE_RUNBOOK.md). It also says how to go back to older settings.

## When a sign-in has to get back to another machine

When you sign in, the browser is sent back to an address on your computer, such as `http://127.0.0.1:<port>/...`. If the app that waits for it runs elsewhere, the browser can't find it. There are two ways around that.

Codex on a normal computer needs neither: add the server and run `codex mcp login <server>`. Over SSH, in WSL, in a container or without a screen, Codex needs a fixed port and an address that the browser can reach:

```toml
mcp_oauth_callback_port = 38935
mcp_oauth_callback_url = "https://callback.example.com/callback/<machine>"
```

On Linux without a screen, also set `mcp_oauth_credentials_store = "file"` in Codex if its normal key store hangs or can't be reached. That is a setting of Codex, and not of Labby.

### Pass it on from your own computer

Run `labby auth relay local` on the computer with the browser. It takes the redirect there and passes it on to the other machine.

1. Name the machine in `~/.labby/config.toml` on the computer with the browser:

   ```toml
   [oauth.machines.node-a]
   target_url = "http://node.internal.example:38935/callback/node-a"
   description = "node-a Codex callback listener"
   default_port = 38935
   ```

2. Start the sign-in on the other machine, so that it waits.
3. Start the relay on the computer with the browser:

   ```bash
   labby auth relay local --machine node-a --port 38935
   ```

4. Finish the sign-in in the browser while both still run.

Without an entry in the settings, give the address yourself:

```bash
labby auth relay local \
  --forward-base http://node.internal.example:38935/callback/node-a \
  --port 38935
```

The relay only passes the request on. It never exchanges codes or makes tokens, and it listens only on this computer. It prints where it sends things before the first one arrives. If the other machine can't be reached you get `502`, and if it takes too long, `504`.

### Pass it on through a public address

If your computer can't reach the other machine, Labby can pass sign-ins on at a public HTTPS address. Set `mcp_oauth_callback_url` to it, as shown above. Here too Labby only passes on the last step, to the machine named in `~/.labby/oauth-public-relay/registry.json`. Apps on a normal computer should stay with the local address.

```bash
labby auth relay registry list --json
labby auth relay registry import --file /tmp/callback-relay-registry.json --json
curl -fsS --max-time 5 https://callback.example.com/healthz
```

[Passing sign-ins on](./runtime/CALLBACK_RELAY.md) has all the steps, also for going back.

### Which addresses may a sign-in go back to?

- This computer (`http://127.0.0.1` or `localhost`) and an app's own address, such as `com.raycast:/oauth` or `warp://mcp/oauth2callback`, always work. Only an app that the system knows can receive the second kind (RFC 8252 §7.1).
- For others, Labby knows the usual HTTPS addresses of ChatGPT and Claude.
- `LABBY_AUTH_ALLOWED_REDIRECT_URIS` or `[auth].allowed_client_redirect_uris` replaces that list with yours. Use `https://*` only if you really trust every HTTPS address.
- Plain `http://` addresses elsewhere are always refused.

## Fix Code Mode

### It shows old tools

Search lists old tools after you changed a server, a tool works that search doesn't list, or the Inspector shows old results.

1. Run `labby gateway reload`.
2. Connect the app again, so that it gets the new state.
3. If only the command line is wrong, run `labby code run` again. Each run starts fresh.

### Calls wait, or run out of time

By default 66 scripts can run at once. When all places are taken, the next free one goes to whoever has the fewest scripts running, and not to the oldest request. Everyone who uses the same sign-in counts as one, and so does this computer itself.

The `pool.saturated` warning and the `queue_saturated` error mean that a script waited too long and never started, so you can try it again. A script that started and took too long is reported as something else, and so is one that couldn't start.

1. Split large scripts, and call fewer tools at once.
2. Look at the limits in `[code_mode]`, and at `LABBY_CODE_MODE_POOL_SIZE`, `LABBY_CODE_MODE_POOL_MAX_OVERFLOW` and `LABBY_CODE_MODE_POOL_RECYCLE_AFTER`.
3. To find out whether reusing runners is the problem, restart with `LABBY_CODE_MODE_POOL_SIZE=0`. Each script then gets a new one. A smaller number only keeps fewer ready. Set it back afterward.
4. If runners hang, restart the gateway's service.

### Search finds words, but no longer meaning

The log has `tei_unavailable`, `network_error` or an error about reading embeddings.

1. Check the address in `[code_mode.semantic_search]`.
2. Check that the TEI service there works. Labby refuses answers that are too large or broken, and searches by words until it is back.
3. Wait until the pause is over, and run a small `codemode.search()`.

### The list of tools is out of date

The command line starts slowly after a change, or a single run misses new tools.

1. Run `labby gateway reload`.
2. If you think that the stored list is broken, delete only Code Mode's catalog cache in the Labby folder. Leave the sign-in and the settings alone.
3. Run `labby --json code run --code 'async () => 1'` to fill it again.

### Snippets

Labby fills in a snippet's inputs before it runs. A snippet that isn't there gives `snippet_not_found`, and wrong input gives `invalid_param` or `validation_failed`. Snippets can't get around the limits of an address, the checks of a tool's input, the size limits or the permission for tools that destroy something.

### Turn it off for now

1. Turn Code Mode off in the settings, or point the apps at another gateway.
2. Restart the gateway's service, which also drops what it has in memory.
3. Turn it on again once `labby doctor`, `labby server list` and a one-line `code run` work.

## When ChatGPT or another app can't sign in

Find out which part fails before you try again:

1. **Is the sign-in information there?** Open it at the public address and at Labby itself. If only `/register` is missing, a firewall in front may block it. If Labby announces an address and doesn't have it, that is a mistake in Labby.
2. **Who answers?** An error of 500 or above, or a timeout, usually comes from the proxy in front, and the others from Labby. Look at DNS, TLS, Google's token and Google's keys one by one.
3. **Google says `invalid_grant`:** the person has to sign in again. Check in the log how many sign-ins were removed and how many connections ended (`session.invalidate`) before you call it solved.
4. **A refresh token was used twice:** someone may have stolen it. Don't just try again. Stop automatic retries, keep the IDs from the log, and look at the person, the app and the address it was for.
5. **When it works again,** repeat all of it: the sign-in information, the redirect, renewing a token, a token for the wrong address, one with too few scopes, and a real request.

For alerts, count by `action`, `phase`, `kind`, provider and status, and never log tokens, codes, email addresses or names. It is worth an alert when a provider or its keys keep failing, a refresh token is used twice, or sign-ins and connections weren't ended completely.

## Commands for a copy of the code

The `Justfile` has them all. The ones you will need most:

- `just mcp-token` writes a new random `LABBY_MCP_HTTP_TOKEN` to `$LABBY_HOME/.env` (normally `~/.labby/.env`, which has to exist). It prints where the file is, and not the token. It leaves `./.env` in the code alone. A running Labby keeps the old token until it restarts, and a Labby with another folder isn't changed.
- `just docs-check` checks that the lists made from the code are up to date.
- `just validate-plugin` runs `labby setup check --json` in a folder of its own. It doesn't check the plugins' files or try a connection.
- `just host-sync` builds, installs and restarts Labby on a server that runs it in a system container.

To check a running Labby, use `labby gateway status` and `labby doctor`. There is no `bin/health-check` or `scripts/check-oauth.sh`. An old check is still at `plugins/scripts/check-oauth.sh`, but don't recommend it in place of doctor.

The plugins don't install Labby or change a server. `install-labby` has the skill that guides you and the connection, and `labby` has the skills for using it. Setup, keys, repair and the services on a server are the program's job. See [Plugins](PLUGINS.md).

## Checks before a merge

Depending on what changed, CI checks that the code builds, its format and style, its dependencies, the tests, the docs and the code examples in them. Full releases are built for tags, and published only after the build, its origin, and updating and going back with real data have been checked.

Tests against real services aren't part of it. Test coverage is measured on `main`, on a schedule and by hand, and not for pull requests: it takes over 30 minutes and never stopped a merge. Its limits come on top of the exact checks of the sign-in rules, and don't replace them.

## Release a change to the sign-in

Go step by step, because a mistake here locks people out or lets the wrong ones in:

1. Run every check of the MCP and OpenAI sign-in rules, the sign-in tests, the docs checks and the backup drill.
2. Give it to trusted testers.
3. Prove with the real ChatGPT that the sign-in and its redirect work, that `lab:read` finds tools, that running one asks for more scope, that refresh and revocation work, and that a tool that destroys something is refused when the app can't ask.
4. Give it to everyone once that and the log look steady.

MCP Inspector and Labby's own Inspector help you look at what is announced, which tools show, and the errors. They don't prove that the rules are kept: the automatic checks do. Never paste a token, a code or a key into a capture, an issue or a report.

## Release Labby

- The whole repository has one version, and its tags look like `vX.Y.Z`.
- Releases are on GitHub, with files for each system.
- Release Please writes the pull request with the version and the changelog, then the tag and a draft.
- `release.yml` checks the candidate and publishes the draft.

`just release` calls `cargo release`. It is old and not how releases are made. Follow [CI and releases](runtime/CICD.md#release-process), and don't publish a draft by hand.

## Privacy

Labby doesn't track anyone: no telemetry, no analytics, and no calls home. It goes online only for the services you use and the updates you ask for.
