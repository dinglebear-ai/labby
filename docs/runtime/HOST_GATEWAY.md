---
title: "Labby Gateway Runtime"
created: "2026-07-30"
updated: "2026-12-25"
---

# Labby Gateway Runtime

Run the self-hosted Labby gateway on a dedicated amd64 Ubuntu 26.04 host or VM.
Labby does not ship a Docker image or Compose deployment.

Labby launches stdio MCP servers and agent CLIs at runtime, so the gateway needs
a persistent system environment with normal package installation, systemd, SSH,
user caches, and runtime-managed tools. A system container that you manage
yourself works the same way: treat it as the host and run every command below
inside it.

## In-Box Provisioning

`labby setup --provision` owns the bounded environment floor:

```bash
labby setup --provision --dry-run
labby setup --provision
labby setup --provision --yes
labby setup --provision --yes --skip-deps
```

Provisioning needs root, a running systemd, Ubuntu 26.04 and an amd64 CPU. It
checks all four first and changes nothing on another machine; `--dry-run` names
what is missing, with `ok: false` and `problems` in `--json`. `--skip-deps` needs
only root and systemd.

To auto-join the gateway to Tailscale during provisioning, provide an
ephemeral, preauthorized auth key:

```bash
TS_AUTHKEY=tskey-auth-... labby setup --provision --yes
```

The key is passed to `tailscale up` through a root-only runtime file and removed
after the join. Leave `TS_AUTHKEY` unset to skip the join; provisioning installs
the Tailscale client either way. `--skip-deps` skips both.

Provisioning runs as root. Root actions are limited to:

- the apt package floor (`git`, `openssh-client`, `gh`, `ca-certificates`, `curl`,
  `jq`, `ripgrep`, `lsof`, `rsync`, `xz-utils`, `python3`, `zsh`, `ffmpeg`, and
  `libcap-ng0`);
- creating the `labby` user, its home directories, and the managed `PATH` block in
  its `.zprofile`, and giving that user ownership of everything in `/home/labby`.
  The user logs in with zsh when `/usr/bin/zsh` exists, and otherwise with
  `/bin/bash` or `/bin/sh`: `--skip-deps` and `labby setup --deployment native`
  do not install zsh. An existing `labby` user keeps its login shell, unless that
  is `/usr/bin/zsh` and zsh is not installed; it then gets the same fallback;
- installing Go: `/usr/local/go` is deleted and replaced, and `go` and `gofmt` are
  linked into `/usr/local/bin`. The plan prints this step as `[labby]` together
  with Rust;
- installing the Tailscale client, which adds Tailscale's apt repository, removing
  leftover Tailscale state files with it, and the optional join;
- cache cleanup: all downloaded apt packages and package lists of the host, and
  the `labby` user's npm download cache;
- the optional Android package step;
- installing the running binary as `/usr/local/bin/labby` when that file is absent;
- writing `/etc/systemd/system/labby.service`, and enabling and restarting the
  service. `LABBY_HOST_WATCHDOG=1` adds the watchdog units described under
  [System Service](#system-service). Two checks before the restart can change an
  existing configuration: with OAuth active, a missing token encryption key is
  [generated](OAUTH.md#credential-encryption-key-lifecycle); with the Microsandbox
  runner, a changeable image name is replaced by its digest, and an image that the
  `labby` user does not have yet is pulled by that digest.

User-space actions run as `labby` and install Node v24.x, `uv` (Python itself is
the Ubuntu `python3` package), Rust, `claude`, `codex`, `gemini`, mise, chezmoi,
and crgx.

Provisioning does not install the optional Android SDK or `adb` by default. To
add them, set `install_android_sdk = true` under `[setup]` in `config.toml`, or
set `LABBY_ENABLE_ANDROID_SDK=1`; either one is enough. Provisioning does not
expose root package/user/systemd mutation through MCP, HTTP, Code Mode, or
remote admin actions.

### What Provisioning Trusts

The action bodies, with their pinned versions and hashes, are in
[`.config/provision/labby-host.yaml`](../../.config/provision/labby-host.yaml).
[`provision-supply.json`](../../.config/provision/provision-supply.json) beside it
lists the pins alone, and CI rejects a difference between the two. Read those
files for the current values; this page only says what each pin covers.
`crates/labby/src/dispatch/setup/provision.rs` embeds the plan in the binary and
orders the steps. A step stops when a hash does not match.

| Installed | Checked against a hash in the plan | Still trusted at install time |
| --- | --- | --- |
| apt packages, Android packages | Nothing; versions are not pinned | The host's configured apt sources |
| Node, `uv`, Go | The whole archive | Nothing further |
| Rust | The `rustup-init` program | The pinned toolchain version, which `rustup-init` downloads from its upstream |
| `claude`, `codex`, `gemini` | The main npm package of each | The npm registry, for the packages these depend on, including the platform packages of `claude` and `codex`, and for any install script they run as `labby` |
| mise | The installer script, which holds the hash of the tool's archive and checks it | Nothing further |
| chezmoi, crgx | The installer script | The tool itself, which the script downloads from its upstream |
| Tailscale | The installer script, which runs as root | Tailscale's apt repository and its signing key, which the script adds to the host, for the pinned client version |

A step is skipped when its commands are already there (for Node, when they are
v24.x). Provisioning then neither replaces that copy nor checks it against the plan.

Use this path only when those upstreams are acceptable for the gateway host;
otherwise install those runtimes from a controlled source and run
`labby setup --provision --yes --skip-deps`, which only creates the user and
installs the service.

The Labby binary has its own checks. The release installer verifies the archive
attestation's repository, release workflow, exact tag, and hosted-runner identity
as well as the GitHub release checksum. It does so with the installed GitHub CLI
when that is recent enough, and otherwise with a pinned copy whose hash it checks.

## System Service

The default service is a hardened system unit:

```bash
labby host service unit
labby host service install --install-self -y
systemctl status labby --no-pager
```

`labby host service install` writes or updates `/etc/systemd/system/labby.service`,
installs the current binary when `--install-self` is provided, enables the unit,
and restarts the service.

Installation is a prepare/commit/verify transaction. Before mutation it captures
the exact prior unit bytes and enabled/active state. Unit verification, reload,
enable, restart, or readiness failure restores that snapshot. A failed restore
is reported together with the original activation error and requires operator
reconciliation.

Neither that restore nor a later rollback writes `.env`, its backups,
`config.toml` or the service drop-ins. A failed activation can therefore leave a
newly generated `LABBY_TOKEN_ENCRYPTION_KEY` or a pinned Microsandbox image in
place. Both stay valid for the restored release, and stored provider credentials
can already depend on the key.

An older Labby can refuse the recovery journal of a newer one. When a rollback
is cut off right after it put such a release back, `labby host service restart`
stops with an error and changes nothing. Run `host service restart -y` once with
the newer binary to settle the journal.

A successful `--install-self` upgrade retains the verified prior binary and its
exact service state. Roll it back through the same host-service transaction:

```bash
labby host service rollback -y
```

An upgrade or rollback can be cut off, for example by a dropped SSH session.
`labby host service status` then reports `unfinished_change`. The next host-service
command does not undo it: the installed release stays, also after a plain
`restart`, and the release before it is retained. `labby host service install -y`
completes the change, and `labby host service rollback -y` returns to the retained
release.

Set `LABBY_HOST_WATCHDOG=1` during installation to opt into an external bounded
readiness owner. It probes the same listen address as the host-service commands:
the unit reads `.env` on every run, and `labby host service install` and `restart`
copy a changed `[mcp]` host or port from `config.toml` into an installed watchdog.
Its three-second active probe runs every 30 seconds and pauses
while `/run/labby-maintenance` exists or a restart or update of the service is
under way. A failed probe waits five seconds,
synchronously requests a restart, and probes completion with bounded 1, 2, 4,
and 8 second backoff. Restart rejection, start-limit exhaustion, or continued
unreadiness triggers `labby-watchdog-escalation.service`, which appends service
state and the last 100 journal lines to
`/var/lib/labby/watchdog/recovery-failures.log` and emits the
`labby-watchdog-escalation` journal tag. The deployment's external notification
owner must alert on that tag. The main unit's five-crash start limit prevents an
unbounded restart loop.

`labby host service uninstall -y` stops, disables, and removes the watchdog
timer, probe, and escalation units before it removes `labby.service`. It also
removes watchdog units on a host where `labby.service` is already gone. The
recovery log stays in place. If a watchdog unit cannot be stopped, disabled, or
removed, uninstall stops there with an error and leaves `labby.service`
installed. Fix the reported cause and run the command again.

The stock unit limits the service to 4 GiB of memory and 1,000 tasks. Five
starts within 60 seconds can exhaust its restart allowance. When the memory runs
out, the kernel stops one process: an agent or a client's terminal before Labby.
`OOMPolicy=continue` keeps the service and the other sessions running. The log
then has an `agent exited` line with `signal: 9` for each session that ended.
After a memory failure, inspect the effective limits, restart count and journal before recovery.

```bash
systemctl show labby.service -p MemoryMax -p MemoryHigh -p TasksMax -p Result -p NRestarts
journalctl -u labby.service -b
```

For an `oom-kill` followed by `start-limit-hit`, reduce the Code Mode pool size
and overflow, or the agent host's `max_running_sessions` (see
[Supported Sections](CONFIG.md#supported-sections)), to fit the host's memory
budget, then run
`systemctl reset-failed labby.service` and `systemctl start labby.service`.
Verify the service and its loopback `/ready` response.

The unit runs:

```text
User=labby
Group=labby
ExecStart=/usr/local/bin/labby serve
ExecReload=/bin/kill -USR1 $MAINPID
WorkingDirectory=/home/labby
NotifyAccess=main
FileDescriptorStoreMax=1
WantedBy=multi-user.target
```

It also applies the hardening baseline from the implementation plan, including
`ProtectSystem=strict`, `NoNewPrivileges=true`, `PrivateTmp=true`, restricted
address families, and explicit `ReadWritePaths` for the `labby` user's runtime
state.

Readiness verification requires both an active `labby.service` unit and a
successful `/ready` response. The probe uses the configured listen address
(`LABBY_MCP_HTTP_HOST`, then `mcp.host`), or loopback when that is a wildcard or
unset. This prevents stale processes from masking failed service restarts.

`labby host service status` exits 0 only when the service is installed and its
loopback `/ready` answers. It exits 1 when the service is not installed, stopped,
or not ready, and still prints the full report on stdout. Older releases exit 0
in those cases too. A script that needs the reason reads the fields of
`labby host service status --json`:

| Field | Value for a running service | Otherwise |
|---|---|---|
| `installed` | `true` | `false` when the unit file is absent |
| `active_state` | `"active"` | another systemd state such as `"inactive"` or `"failed"`, or `null` when not installed |
| `local_ready` | `true` | `false` when `/ready` refuses or another process answers it, `null` when there is no answer or its owner is unknown |
| `local_ready_error` | `null` | the reason, when one is known |

```bash
sudo labby host service status --json |
  jq -e '.installed and .active_state == "active" and .local_ready == true' >/dev/null
```

`local_ready` is a single probe. After `systemctl start`, wait for `/ready` first.
A degraded process counts as ready here, as it does for `curl -f`.

`/ready` returns 503 with `status: "not_ready"` and `pending` until the
readiness predicates pass. After that it returns 200 with `status: "ready"`
only when nothing is degraded. It returns 200 with `status: "degraded"` and a
`degraded` list of stable codes when an optional subsystem is unavailable. The
codes are:

- `access_setup_pending` and `access_blocked`, read from the access store on
  each probe;
- `file_stash_unavailable`, for an enabled [File Stash](../services/STASH.md)
  whose store is blocked. While its startup recovery runs, `/ready` is 503;
- the codes recorded when a subsystem failed during startup, which are defined
  in `crates/labby/src/runtime_health.rs`, for example `artifacts_unavailable`,
  `access_unavailable`, `usage_telemetry_unavailable`,
  `browser_sessions_unavailable`, `agent_notifications_unavailable`,
  `log_file_unavailable`, and `gateway_import_degraded`;
- `state_storage_unwritable`, which is checked while the server runs and clears
  once the state directories accept writes again.

`curl -f` accepts a degraded process. A gate that must refuse degraded deploys
checks `status == "ready"`. For the cause, run `doctor system.checks`
(`capability:<code>` findings) or `labby setup check` (`config` check). A File
Stash that recovery blocked after startup has no finding there; its cause is in
the server log.

See [Readiness codes](../services/DOCTOR.md#readiness-codes).

### Restarts

A restart does not close the HTTP port. The unit has a file descriptor store
(`FileDescriptorStoreMax=1`), and Labby leaves its listener there under the name
`labby-http`. New connections wait in the kernel's queue until the next process
takes them, so a reverse proxy sees a slow answer and not HTTP 502. The proxy's
read timeout must be longer than a restart.

On a stop signal Labby ends notification subscriptions at once and gives running
calls up to 30 seconds. A call that is still running then is cut, and its
outcome is unknown to the caller. A connection that was accepted just before the
signal gets one second to send its first request, which is then answered.

- The store works only for `systemctl restart` and automatic restarts.
  `systemctl stop` closes the port.
- A unit written by an older Labby has no store. Run
  `labby host service install -y` once; the restart after that one is the first
  that keeps the port open.
- A Labby from before this feature cannot take the kept port and fails to start
  with `Address already in use`. After you put such a binary in place by hand,
  use `systemctl stop labby.service` and `systemctl start labby.service`, not
  `restart`.
- macOS (launchd), and the Unix-socket transport, keep no port. There a restart
  refuses connections until the new process listens.

## Post-Provision Checklist

After bootstrap or provisioning:

```bash
systemctl status labby --no-pager
curl -fsS http://127.0.0.1:8765/ready
sudo su - labby
```

Then run the interactive agent logins inside that `labby` shell:

```bash
claude login
codex login
gemini
```

When Tailscale is enabled:

```bash
tailscale ip -4
```

## Update The Service

`labby host update` installs a verified release into `~/.local/bin` (or
`--install-dir`). `--dry-run` looks the release up and names it with the path,
and fails when it is not published for this host. The command does not replace
the `/usr/local/bin/labby` that the system service runs. Update the service in
two steps on the gateway host:

```bash
labby host update
sudo "$HOME/.local/bin/labby" host service restart --install-self --yes
```

Add `--channel dev` to the first command for the dev channel. That choice is saved
beside the binary, and later updates keep it until you pass another `--channel`.
The second command
copies that binary to `/usr/local/bin/labby`, restarts the service, waits for
`/ready`, and restores the previous binary and unit if any step fails. It first
waits, for up to 30 minutes, until no agent turn, Code Mode script, request or
terminal command runs; `--wait <MINUTES>` changes that and `--now` cuts them off.
If the new version does not come up, the state from before the update is put
back, too. See [In-place updates](../design/IN_PLACE_UPDATES.md). After a
successful update, `sudo labby host service rollback --yes` returns to the
retained previous release.

## Local Development Shortcut

For source checkouts, a local host service can still be useful while iterating,
but it uses the same system unit. Build and install the binary into
`/usr/local/bin`, then restart the service:

```bash
cargo build --workspace --features labby/product --bin labby
sudo install -D -m 755 target/debug/labby /usr/local/bin/labby
sudo labby host service restart -y
```

Do not rely on `systemd --user`, linger, or `XDG_RUNTIME_DIR` for the supported
self-hosted runtime.

For production, use the release workflow and retain a verified pre-upgrade state
export.

## Dependency Diagnostics

The gateway runtime floor covers `npx`, `uvx`, `python`, `ssh`, and `ffmpeg`.
Missing commands are diagnosed from the bounded upstream stderr/health path and
reported as redacted hints. On a provisioned host, `ffmpeg: command not found`
means the package-floor converger is incomplete or has drifted; rerun the
provision dry run and reconcile the declared plan rather than treating it as an
optional leaf dependency.
