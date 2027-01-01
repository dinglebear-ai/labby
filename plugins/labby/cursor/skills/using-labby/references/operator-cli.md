# Operator CLI

Use the executable command tree, not MCP service/action identifiers, when operating Labby from a shell. Public command names have no hyphens. Flags and resource names may contain hyphens.

## Discover Before Executing

```bash
labby --help
labby help --all
labby help server --all
labby help --search oauth
labby help --all --json
```

Help is offline. Generated `docs/generated/cli-help.md` and `cli-help.json` derive from the same parser and contain the complete public inventory. Retired paths fail with migration guidance; they are not hidden executable aliases.

## Resource-Oriented Workflows

```bash
labby gateway status --json
labby server list --json
labby server get github
labby server test github
labby server restart github --timeout 30s
labby server auth login github --wait --timeout 2m
labby route list
labby loadout list
labby code search "oauth" --limit 10
labby code describe example.tool
labby code run --file ./task.js
labby snippet list
labby host service status
labby config show --json
labby config check
```

`gateway` describes the selected daemon; `server` manages upstream MCP servers. `set` patches supplied fields, while `route replace` replaces configuration. `host` contains local installation, update, and service operations. `setup` is onboarding/check/repair, not ongoing server administration. `auth relay` contains callback-relay operations. `serve`, `mcp`, and `proxy` are distinct runtime/transport entry points.

## Select an Authority Explicitly

```bash
labby context add homelab --server https://example.invalid --use
labby --context homelab server list
labby auth status --context homelab
labby context clear
```

Explicit `--server` or `--context` wins over environment targets; environment targets win over the saved default. An explicit context or server URL uses the existing destination-bound OAuth session, never an unrelated environment bearer token. Team selectors do not grant access. Host-local commands reject explicit remote selectors. When a server is configured, every `snippet` command, `add` and `remove` included, works on that server's snippets and never on this machine's; without one it uses the local store. Local skill reads stay local.

## Automation and Safety

Use `--json` and `--no-input` in scripts. Missing arguments or confirmation then fail rather than prompting. `server add` guides missing input only in an interactive terminal, displays the equivalent redacted command, and requires confirmation before dispatch.

Lifecycle operations accept explicit names or `--all`; omission never means all servers. Supported previews use `--dry-run`. The default restart checks completion and replacement connection health. `--no-wait` reports acceptance only. Partial results stay on stdout with per-target outcomes and a request ID; any target failure produces a nonzero exit status. Do not replay uncertain operations automatically.

```bash
labby server restart alpha beta --dry-run
labby logs --query REQUEST_ID --json
labby --context homelab completions refresh
labby completions zsh --resources
```

Completion refresh is explicit. Tab reads a bounded local snapshot keyed by destination, Team, and credentials. Expired, corrupt, or differently scoped snapshots provide no resource names and never trigger network access.

Destructive operations require the confirmation flag their own help specifies, normally `--yes`. 

## Update Labby

Ask before you update or restart a running Labby: it cuts off connected clients. On a Linux host with the system service, an update takes two steps, since the first does not touch the program that the service runs:

```bash
labby host update --dry-run
labby host update
sudo "$HOME/.local/bin/labby" host service restart --install-self --yes
```

Add `--channel dev` to the first two for the dev channel; the choice is remembered. The restart waits up to 30 minutes until no agent turn, script or request runs, and puts the old program and its data back if the new one does not come up. `sudo labby host service rollback --yes` returns to the release before. On macOS, `labby host update auto status` shows whether it updates by itself.

## Back Up and Restore

`state export`, `state verify`, and `state restore` need Labby stopped, since they take the lock the running server holds. Ask before you stop it. They also need `LABBY_RECOVERY_KEY_PATH`: an owner-only file with at least 32 random bytes. Without that key a backup can be neither verified nor restored, so never make a new one over an old one.

```bash
export LABBY_RECOVERY_KEY_PATH=/safe/place/labby-recovery.key
[ -e "$LABBY_RECOVERY_KEY_PATH" ] || (umask 077; head -c 32 /dev/urandom > "$LABBY_RECOVERY_KEY_PATH")
labby state export --output /backups/labby-<date>
labby state verify --bundle /backups/labby-<date>
```

The backup holds secrets in plain text. Tell the person to keep it and the key off this machine, in two separate places. Verify proves that the files are whole, not that they start: when asked to prove a backup, restore it on an isolated host at the same absolute `LABBY_HOME`, start that copy, and make one read-only call. Programs of stdio servers that live outside `LABBY_HOME` are not in the backup. Keep the old `labby` program for going back, because an older one cannot always open upgraded data. Full procedure: [Disaster recovery](https://github.com/dinglebear-ai/labby/blob/main/docs/runtime/DISASTER_RECOVERY.md).

## Maintainer Verification

Repository tooling uses `just docs-generate` and `just docs-check`. Developer-only documentation helpers are intentionally not advertised as operator commands. The behavioral contract and rollout requirements are in `docs/surfaces/CLI.md`.
