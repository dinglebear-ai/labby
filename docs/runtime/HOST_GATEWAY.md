---
title: "Labby Gateway Runtime"
created: "2026-07-30"
updated: "2026-07-30"
---

# Labby Gateway Runtime

The recommended self-hosted Labby gateway deployment is the **amd64 Ubuntu 26.04
Incus system container** described in [INCUS.md](./INCUS.md). Bare metal is the
secondary supported shape when Labby owns a dedicated host or VM. Labby does
not ship a Docker image or Compose deployment.

Labby launches stdio MCP servers and agent CLIs at runtime, so the gateway needs
a persistent system environment with normal package installation, systemd, SSH,
user caches, and runtime-managed tools. Incus provides that shape without
running Labby directly on the host.

## Recommended Paths

| Path | Use when | Entry point |
|------|----------|-------------|
| Incus system container | Normal self-hosted gateway deployment | `labby setup` (select server, then Incus) or `labby host incus setup --version vX.Y.Z` |
| Bare metal / dedicated VM | The host itself is the gateway appliance | `labby setup --provision --yes` |

See [INCUS.md](./INCUS.md) for the full Incus runbook, bare-metal variant,
Tailscale setup, rollback, and dependency diagnostics.

## In-Box Provisioning

Inside the container, `labby setup --provision` owns the bounded environment
floor:

```bash
labby setup --provision --dry-run
labby setup --provision
labby setup --provision --yes
labby setup --provision --yes --skip-deps
```

To auto-join the gateway to Tailscale during provisioning, provide an
ephemeral, preauthorized auth key:

```bash
TS_AUTHKEY=tskey-auth-... labby setup --provision --yes
```

The key is passed to `tailscale up` through a root-only runtime file and removed
after the join. Leave `TS_AUTHKEY` unset to skip Tailscale.

The plan is explicit about privilege. Root actions are limited to the apt
package floor (`git`, `openssh-client`, `gh`, `ca-certificates`, `curl`,
`xz-utils`, `zsh`, `jq`, `ripgrep`, `lsof`, `rsync`, `python3`, and `ffmpeg`), `labby`
user creation, writing
`/etc/systemd/system/labby.service`, enabling/restarting the service,
Tailscale installation/join, cache cleanup, and the optional Android package
step. User-space actions run as `labby` and install Node v24.x, `uv` plus
Python, Rust/Go, `claude`, `codex`, `gemini`, mise, chezmoi, and crgx.
The plan and pinned action bodies come from
`crates/labby/src/dispatch/setup/provision.rs` and `.config/incus/labby-image.yaml`.

Provisioning does not install or initialize Incus, install the optional Android
SDK or `adb` by default, or expose root package/user/systemd mutation through
MCP, HTTP, Code Mode, or remote admin actions.

Supply-chain trust is intentionally explicit: the Labby release install path
requires GitHub CLI and verifies the archive attestation's repository, release
workflow, exact tag, and hosted-runner identity as well as the GitHub release
checksum. Node downloads are verified against
the upstream SHA256 manifest. `uv`, Tailscale, and the agent CLIs still trust
their upstream installer/package channels (`astral.sh`, `tailscale.com`, and
npm) during provisioning. Use this path only when those upstreams are acceptable
for the container boundary; otherwise pre-bake those runtimes into a controlled
image and run `labby setup --provision --yes --skip-deps`.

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

A successful `--install-self` upgrade retains the verified prior binary and its
exact service state. Roll it back through the same host-service transaction:

```bash
labby host service rollback -y
```

Set `LABBY_HOST_WATCHDOG=1` during installation to opt into an external bounded
readiness owner. Its three-second active probe runs every 30 seconds and pauses
while `/run/labby-maintenance` exists. A failed probe waits five seconds,
synchronously requests a restart, and probes completion with bounded 1, 2, 4,
and 8 second backoff. Restart rejection, start-limit exhaustion, or continued
unreadiness triggers `labby-watchdog-escalation.service`, which appends service
state and the last 100 journal lines to
`/home/labby/.labby/watchdog/recovery-failures.log` and emits the
`labby-watchdog-escalation` journal tag. The deployment's external notification
owner must alert on that tag. The main unit's five-crash start limit prevents an
unbounded restart loop.

The stock unit limits the service to 4 GiB of memory and 1,000 tasks. Five
starts within 60 seconds can exhaust its restart allowance. After a memory
failure, inspect the effective limits, restart count and journal before recovery.

```bash
systemctl show labby.service -p MemoryMax -p MemoryHigh -p TasksMax -p Result -p NRestarts
journalctl -u labby.service -b
```

For an `oom-kill` followed by `start-limit-hit`, reduce the Code Mode pool size
and overflow to fit the host's memory budget, then run
`systemctl reset-failed labby.service` and `systemctl start labby.service`.
Verify the service and its loopback `/ready` response.

The unit runs:

```text
User=labby
Group=labby
ExecStart=/usr/local/bin/labby serve
ExecReload=/bin/kill -USR1 $MAINPID
WorkingDirectory=/home/labby
WantedBy=multi-user.target
```

It also applies the hardening baseline from the implementation plan, including
`ProtectSystem=strict`, `NoNewPrivileges=true`, `PrivateTmp=true`, restricted
address families, and explicit `ReadWritePaths` for the `labby` user's runtime
state.

Readiness verification requires both an active `labby.service` unit and a
successful loopback `/ready` response. This prevents stale processes from
masking failed service restarts.

`/ready` returns 503 with `status: "not_ready"` and `pending` until the
readiness predicates pass. After that it returns 200 with `status: "ready"`
only when nothing is degraded. It returns 200 with `status: "degraded"` and a
`degraded` list of stable codes when an optional subsystem is unavailable. The
codes are `artifacts_unavailable`, `access_setup_pending`, and
`access_blocked`. `curl -f` accepts a degraded process. A gate that must refuse
degraded deploys checks `status == "ready"`. For the cause, run
`doctor system.checks` (`subsystem:<code>` findings) or `labby setup check`
(`config` check).

## Post-Provision Checklist

After bootstrap or provisioning:

```bash
incus exec labby -- systemctl status labby --no-pager
incus exec labby -- curl -fsS http://127.0.0.1:8765/ready
incus exec labby -- su - labby
```

Then run the interactive agent logins inside that `labby` shell:

```bash
claude login
codex login
gemini
```

When Tailscale is enabled:

```bash
incus exec labby -- tailscale ip -4
```

## Container SSH Trust

If the Incus host already has passwordless SSH access to the machines listed in
the operator's `~/.ssh/config`, Labby can bootstrap the gateway container with a
separate Ed25519 key and authorize that key on the same reachable hosts:

```bash
labby host incus ssh bootstrap --dry-run
labby host incus ssh bootstrap --yes
labby host incus ssh verify
```

The bootstrap command:

- generates `/home/labby/.ssh/id_ed25519` inside the container if it is absent
- ignores wildcard hosts and any host whose alias or `HostName` contains
  `github`
- supports repeatable `--include` and `--exclude` filters
- continues past failed hosts by default and reports them at the end
- accepts `--fail-fast` when debugging one host
- accepts `--timeout-seconds N` for slow networks
- installs a sanitized `/home/labby/.ssh/config` for full, unfiltered runs

Filtered runs such as `--include host-a` do not overwrite the container SSH
config unless `--install-config` is provided. Pass `--no-install-config` on a
full run when only `authorized_keys` updates are desired.

Use `--json` with either `bootstrap` or `verify` for automation-friendly fields
including `authorized`, `verified`, `failed`, `skipped_github`,
`skipped_wildcard`, `skipped_excluded`, and `skipped_not_included`.

## Local Development Shortcut

For source checkouts, a local host service can still be useful while iterating,
but it now uses the same system-unit semantics as the Incus runtime. Build and
install the binary into `/usr/local/bin`, then restart the service:

```bash
cargo build --workspace --features labby/product --bin labby
sudo install -D -m 755 target/debug/labby /usr/local/bin/labby
sudo labby host service restart -y
```

Do not rely on `systemd --user`, linger, or `XDG_RUNTIME_DIR` for the supported
self-hosted runtime.

For an Incus staging container, use the sync command with its own gateway URL.
For production, use the release workflow and retain a verified pre-upgrade state export. A sync to the default production container also takes an Incus snapshot before changing its files. The staging command updates the binary and the filesystem web assets served by `labby serve`.

```bash
just web-build
cargo build --workspace --features labby/product --profile release-fast --bin labby
target/release-fast/labby host incus sync --binary target/release-fast/labby \
  --container labby-qa --check-url https://labby-qa.example.test/gateways/
```

The web asset target is `/home/labby/.labby/web-assets`. Pass
`--no-web-assets` only when intentionally doing a binary-only sync. If no local
web export exists, sync moves the remote filesystem export aside so the
updated binary's embedded assets are used.

## Rollback And Runtime Recovery

Roll back the most recent successful Incus sync through its retained,
transactional prior-release snapshot:

```bash
labby host incus sync --container labby --rollback
```

## Dependency Diagnostics

The gateway runtime floor covers `npx`, `uvx`, `python`, `ssh`, and `ffmpeg`.
Missing commands are diagnosed from the bounded upstream stderr/health path and
reported as redacted hints. On a provisioned host, `ffmpeg: command not found`
means the package-floor converger is incomplete or has drifted; rerun the
provision dry run and reconcile the declared plan rather than treating it as an
optional leaf dependency.
