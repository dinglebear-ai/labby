---
title: "Check Labby with doctor"
created: "2026-08-18"
updated: "2027-01-02"
---

# Check Labby with doctor

Doctor tells you whether Labby works, and what to do if it doesn't. It looks at the computer, the sign-in, the access store (who may use what), the relay for sign-ins, and the proxy in front of Labby. **It never changes anything.** To repair things, use [setup](./SETUP.md).

Run `labby doctor`, or use the `doctor` service over MCP or the web API. It is always there. [Look after Labby](../OPERATIONS.md) has the commands and exit codes, and the [action list](../generated/action-catalog.md) the exact fields.

## What it can check

| Action | What it does |
| --- | --- |
| `audit.full` | Checks everything, and shows results as they come |
| `capabilities.status` | Which parts of Labby are ready, and which have a problem |
| `system.checks` | The computer, the files and the settings |
| `auth.check` | Whether people and apps can sign in |
| `access.check` | The access store, without creating, moving or repairing it |
| `oauth.relay.check` | The relay for sign-ins, and the machines behind it if you ask for that. Needs `lab:admin` |
| `proxy.check` | One set of public addresses and routes that you give it |
| `proxy.preflight` | What a proxy in front of Labby needs |
| `help`, `schema` | What there is, and what each action takes |

Some checks start small programs. At most five run at once, also when several people check at the same time, and each has a time limit. If you stop a running check over the web, Labby ends its programs too, but can't end one that has made itself independent.

## What `system.checks` looks at

- **The settings.** It checks them as `labby serve` would, like `labby setup check`. If all is well you get `capability:startup_config`, and otherwise one `capability:<code>` for each problem. Two settings that are ignored give two `capability:config_key_ignored`. Inside a running Labby you also get a failed `capability:<code>` for each part that didn't start, such as `capability:artifacts_unavailable`, with the whole error.
- **The folder.** It has to be a real folder that belongs to the user who runs Labby, outside the system's folders, and only its owner may write to it.
- **What is a failure and what a warning.** What stops Labby is a failure. What only makes artifacts unavailable, or turns off one of their sources, is a warning.
- **Old copies of the settings**, `config:backup-retention`. A warning means that Labby couldn't clean them up, and more than 10 copies or 64 MiB are left. Keep the newest `config.toml.bak.*`, check that your settings work, and follow [Settings](../runtime/CONFIG.md). Doctor deletes none.
- **Servers that run on this computer**, `stdio:file-isolation`, if you have a [local command](./UPSTREAM.md#stdio-upstream) turned on. A warning means that these programs can read the files that Labby can read. That is so everywhere except in Labby's Linux service. Doctor speaks for itself here, so ask the running Labby, for example in the web page. No other check tells you which files these servers can read.
- **Your secrets file**, `config:installation-root/.env:permissions`, on Unix. A warning means that others on this computer can open it. Run `chmod 600` on it.
- **Free space**, `disk:<name>`, for Labby's folder, the log, Stash and the files of Code Mode. It warns when 90% is used. `disk:<name>:write` fails when a small test file can't be written. Folders on the same disk are listed once.
- **The databases** that Labby opens at the start: `installation-id`, the sign-in store, `usage.db`, `task-routes.db`, `codemode_journal.db`, `code-mode-runs.db`, the inbox for agents and Stash. It only reads them. One that is damaged or from a newer Labby is a failed `state:<file>`, with its path and what doesn't work without it. `setup check` shows the same as `state_files`. Damage inside a table isn't found.

## Readiness codes

Anyone can ask a running Labby at `/ready` whether it is ready. The answer has only codes, in the list `degraded`, and no details. Doctor shows the same ones as `capability:<code>`, with details, if they come from the start of Labby.

- The checks of the log and of Labby's folder can turn good again while Labby runs.
- `file_stash_unavailable` can also come up later. Doctor then shows nothing, and the log has the reason.
- The two access codes show what Labby saw when it started, or when the first owner was created. If you repair the store later, `/ready` changes after a restart. `access.check` looks at the files as they are now.

| Code | What it means |
| --- | --- |
| `access_blocked` | Labby can't use the access store: others can read it, it is damaged, locked, read-only, missing something, or from a newer Labby. Run `access.check`. |
| `access_setup_pending` | The access store is there but empty, creating the first owner or moving the data wasn't finished, or the store is gone although there were accounts. Run `access.check`. |
| `access_unavailable` | When Labby started, it couldn't use the access store or find out where it is. |
| `actor_key_unavailable` | A secret is missing that marks who did something, so activity has no such mark. |
| `agent_notifications_unavailable` | The inbox for agents didn't open, so there are no messages to agents. |
| `artifacts_unavailable` | The skill library didn't start. Artifact actions answer `service_unavailable`. |
| `bootstrap_env_reload_degraded` | The first setup wrote settings that Labby couldn't read back. |
| `browser_sessions_unavailable` | The sign-in store can't be used while you sign in with a token, so you can't sign in with the browser. |
| `codemode_journal_unavailable` | Code Mode should keep a journal, but its store didn't open. |
| `codemode_runs_unavailable` | The record of running Code Mode tasks didn't open, so a restart loses what they did. |
| `file_stash_unavailable` | [Stash](./STASH.md) is turned on but can't be used. |
| `gateway_feature_unavailable` | You have set up servers, but this build of Labby has no gateway. |
| `log_file_unavailable` | Labby can't write to the log folder. |
| `gateway_import_degraded` | Finding or importing the servers of other apps failed. |
| `host_allowlist_wildcard_ignored` | The list of allowed MCP hosts has a `*`, which Labby ignores. |
| `host_validation_disabled` | `LABBY_HOST_VALIDATION_DISABLED=1` turns off a protection against websites that try to reach Labby through your browser (DNS rebinding). |
| `oauth_relay_unavailable` | The list of machines that sign-ins are passed on to didn't load. |
| `openapi_provider_degraded` | At least one OpenAPI file was left out, loaded only in part, or allows no operation. |
| `remote_host_not_allowed` | Labby listens for other computers, but no host name for them is allowed. |
| `stdio_upstream_runtime_suppressed` | This Labby was started inside another one over stdio, so it starts no servers. It has no `/ready`. Doctor tells you when run inside it. |
| `task_routes_unavailable` | The record of tasks didn't open, so Labby refuses new MCP tasks. |
| `state_storage_unwritable` | Labby can't write to its folder. |
| `usage_telemetry_unavailable` | Labby should count usage, but its store didn't open. |

## Configuration codes

Only doctor shows these, and never `/ready`. Doctor shows each code once, and `labby setup check` lists every problem. If `config.toml` can't be read at all, `labby doctor` stops with that error. So you see `config_invalid` for such a file only from a Labby that was already running when the file broke.

| Code | How bad | What it means |
| --- | --- | --- |
| `startup_config` | OK | The settings are fine. |
| `config_invalid` | failure | Labby can't find, read or accept `config.toml`, and `labby serve` ends. |
| `installation_root_unusable` | failure | `labby serve` can't use its folder. Only a warning when root looks at someone else's Labby. |
| `auth_config_invalid` | failure | `labby serve` would refuse the sign-in settings in `config.toml` or the environment. |
| `gateway_feature_required` | failure | You have protected addresses, but this build of Labby has no gateway. `labby serve` ends. |
| `artifact_source_disabled` | warning | At least one entry in `[[artifacts.sources]]` was refused and isn't used anywhere. |
| `config_service_retired` | warning | `config.toml` still names a built-in service that Labby no longer has. |
| `config_key_ignored` | warning | `config.toml` has at least one setting that Labby doesn't read. |

These checks can also warn with `artifacts_unavailable`, and with the codes above about hosts and the gateway.

## Access-store health

`access.check` gives one result, `access` / `store`, that is safe to show to an agent: no paths, names, SQL or raw errors.

| State | How bad | What to do |
| --- | --- | --- |
| `ready` | OK | Nothing. |
| `missing` | warning | Create the first owner before you turn on access rules. |
| `uninitialized` | warning | Set up the store and create the first owner before you turn on access rules. |
| `migration_required` | warning | Stop Labby and run `labby state access migrate`. The result names the version found and the one needed. Your users stay, and you don't create an owner again. |
| `insecure` | failure | Make the folder, the database and the files beside it readable only for Labby's user. |
| `corrupt` | failure | Restore or repair the store before you turn on access rules. |
| `newer_schema` | failure | Update Labby. The store comes from a newer version. |
| `locked` | failure | Something else is using it. Try again when that is done. |
| `read_only` | failure | Let its owner, and only its owner, write to it. |
| `unavailable` | failure | Check the path and the disk. |

The three warnings are only advice as long as access rules are off. With any of the failures, Labby doesn't count as ready. Neither `access.check` nor `audit.full` creates an owner or changes who may do what.

## Read more

- [Set up Labby](./SETUP.md)
- [Look after Labby](../OPERATIONS.md)
- [Sign-in with OAuth](../runtime/OAUTH.md)
- [Put Labby behind a reverse proxy](../runtime/REVERSE_PROXY.md)
- [Errors](../dev/ERRORS.md)
