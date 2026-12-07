---
title: "Incus Gateway Deployment"
created: "2026-07-30"
updated: "2026-09-29"
---

# Incus Gateway Deployment

Incus is the recommended self-hosted Labby gateway deployment. Bare metal is the
secondary supported shape when you already want Labby to own a whole host or VM.
Labby does not ship a Docker image or Compose deployment.

Labby launches stdio MCP servers and agent CLIs at runtime. That workload needs
a persistent system environment with normal package installation, systemd, SSH,
user caches, and runtime-managed tools. Incus gives Labby that shape while still
keeping the gateway inside a container boundary.

The supported Incus substrate is amd64 / x86_64.
- Ubuntu 26.04 (`images:ubuntu/26.04`)
- Incus system container
- `.config/incus/labby-gateway-profile.yaml` applied as the `labby-gateway`
  Incus profile
- unprivileged container with nesting disabled
- `/dev/net/tun` passthrough when Tailscale is enabled, validated by creating
  a throwaway TUN interface during bootstrap

Linux ARM64 binary archives are built natively and selected by the shell/npm
installers. That does not extend the Incus substrate contract: the prebuilt
image, its toolchain supply, and `scripts/incus-bootstrap.sh` still require
amd64/x86_64. Use the native Linux ARM64 binary path without assuming the
Incus image or onboarding backend supports ARM64. See [CI/CD](CICD.md).

## Deployment Choices

Use Incus for normal self-hosting:

```bash
# First download labby-install.sh and its checksum from one explicit vX.Y.Z
# release and verify its GitHub attestation and SHA-256 sidecar.
LABBY_INSTALL_VERSION=vX.Y.Z sh ./labby-install.sh
labby host incus setup --version vX.Y.Z
```

Use bare metal when the host itself is the gateway appliance:

```bash
sudo install -D -m 755 target/release/labby /usr/local/bin/labby
sudo labby setup --provision --yes
```

## Host Preparation

Install and initialize Incus explicitly on the host first. The bootstrap command
does not install or initialize Incus:

```bash
sudo apt install incus
sudo incus admin init
```

Host networking and storage still matter. If containers cannot reach the
network, check the host bridge/NAT and firewall policy before debugging Labby
itself.

The bootstrap can use a ZFS, Btrfs, or dir-backed Incus storage pool. By default
it creates a dedicated ZFS pool named `labby-zfs`; set
`LABBY_INCUS_STORAGE_DRIVER=btrfs` or pass `--storage-driver btrfs` for a Btrfs
pool named `labby-btrfs`, and use `dir` for the simplest fallback pool named
`labby-dir`. Override the pool name with `--storage-pool`, the storage source
with `--storage-source`, or the legacy ZFS dataset source with
`LABBY_INCUS_ZFS_SOURCE` / `--zfs-source`.

## Bootstrap

Install Labby, then run the host-side Incus bootstrap:

```bash
# Use the verified labby-install.sh from one explicit vX.Y.Z release.
LABBY_INSTALL_VERSION=vX.Y.Z sh ./labby-install.sh
labby host incus setup --version vX.Y.Z
```

The declarative Incus shape lives in
`.config/incus/labby-gateway-profile.yaml`, and the default snapshot policy lives
in `.config/incus/labby-backup.yaml`. The binary embeds those vetted artifacts.
`labby host incus setup` materializes them into a temporary workspace and runs the same
host bootstrap logic from there. The bootstrap creates or updates the profile,
launches `images:ubuntu/26.04` with it, then applies the snapshot policy with
Incus instance config. The profile owns
`security.privileged=false`, `security.nesting=false`, a root disk on the
selected storage pool, `/dev/net/tun` access through a raw LXC bind mount, and
an AppArmor signal peer rule required by newer Ubuntu hosts so systemd can stop
services inside the unprivileged container cleanly.

Existing containers are idempotently converged too. If an existing container's
root disk already comes from a different Incus storage pool, the bootstrap
derives a rootless runtime profile from the same YAML and attaches that instead
of trying to replace the immutable root disk. The derived profile defaults to
`labby-gateway-runtime` and can be renamed with `--runtime-profile-name`.

The script is idempotent. It creates or reuses the `labby` container, validates
that the container is amd64 Ubuntu 26.04, verifies the expanded profile-provided
TUN device, installs `/usr/local/bin/labby`, then runs:

```bash
incus exec labby -- labby setup --provision --yes
```

Override the snapshot policy with `--backup-config PATH` or
`LABBY_INCUS_BACKUP_CONFIG=PATH`. Disable policy application with
`--no-backup-config`. The backup YAML maps directly to Incus `snapshots.*`
instance config keys, so Incus owns scheduling and expiry; Labby does not run a
cron or timer for normal snapshot retention. Bootstrap prefers the Rust-backed
`labby host incus backup apply --name <container> --config <path>` validator
when a new enough host `labby` is on `PATH`, and falls back to the constrained
shell parser only for older hosts.

Bootstrap does not migrate host Labby config, copy arbitrary local MCP
artifacts, bind-mount host workspaces, or rewrite `config.toml`. Incus is the
primary deployment boundary, so the supported runtime shape is a durable system
container that owns its own `/home/labby/.labby` state. For an existing single-user
host setup, seed `/home/labby/.labby` once, fix any host-specific paths once, then
preserve that container with Incus snapshots/backups.

Do not pipe the web-served or repository branch copy into a shell. The canonical
operator path is the explicit release asset workflow in the root README: verify
the installer attestation and separately downloaded digest before execution.

For PR validation before a release exists, push a local binary instead:

```bash
cargo build --workspace --features labby/product --bin labby
target/debug/labby host incus setup --local-binary target/debug/labby
```

By default, `labby host incus setup` installs the latest Labby release. Use the explicit
`labby host incus setup --version vX.Y.Z` form when you need reproducibility, or set
`LABBY_INSTALL_VERSION` for the checkout-local bootstrap script.

The checkout-local `scripts/incus-bootstrap.sh` remains available for
contributor debugging and CI image smoke tests, but the supported operator entry
point is the binary-owned `labby setup` command with the server role and Incus
deployment selected; interactive setup defaults to a native service. The explicit
`labby host incus setup` subcommand owns advanced bootstrap flags such as
`--local-binary` and storage overrides. `--skip-install` only applies to legacy
images that contain a Labby binary. For day-to-day local
binary deploys into an existing container, use `labby host incus sync`.

`labby host incus sync` updates both runtime surfaces that affect the web UI:

- `/usr/local/bin/labby` — the executable, including embedded fallback assets
- `/home/labby/.labby/web-assets` — the filesystem static export preferred by
  `labby serve` when present

When a local export exists, sync copies it into `/home/labby/.labby/web-assets`.
When no local export exists, sync moves the remote filesystem export aside so
the embedded assets in the updated binary are used instead.

Each successful sync retains one verified prior release inside the container.
Restore that binary, web assets, and supported systemd state through the same
transactional path with:

```bash
labby host incus sync --container labby --rollback
```

The retained release is removed only after a successful rollback and is
replaced by the next successful sync.

Rollback does not cover configuration: `config.toml` and `.env` are not part
of the retained release. To roll back a bad configuration, follow
[Config rollback](./PRIVILEGE_EXPOSURE_RUNBOOK.md#config-rollback).

When an export is synced, deployment is not considered successful until the
restarted container serves an `index.html` whose SHA-256 matches the freshly
built local export. This catches stale filesystem overrides, incomplete asset
copies, and wrong-source routing before the deploy reports success.

Use the release workflow for production and retain a verified pre-upgrade
[state export](./DISASTER_RECOVERY.md) before a schema change. Binary sync to the default production container (`labby`) also creates a named Incus snapshot before replacing files. Sync reports the snapshot name on success and stops if the snapshot fails. For a
checkout-local build, target your staging container and its own gateway URL:

```bash
just web-build
cargo build --workspace --features labby/product --profile release-fast --bin labby
target/release-fast/labby host incus sync \
  --binary target/release-fast/labby \
  --container labby-qa --check-url https://labby-qa.example.test/gateways/
```

Pass `--no-web-assets` only for a binary-only deploy where the existing
filesystem web export should intentionally remain in place.

The distrobuilder image definition lives at `.config/incus/labby-image.yaml`.
Image input changes trigger a separate build, smoke, and publication workflow.
The artifact is a prebuilt Incus container image:
`labby-incus-x86_64-unknown-linux-gnu.tar.xz` plus a `.sha256` file. Import it
locally and launch it with the normal profile/provision converger:

```bash
sha256sum -c labby-incus-x86_64-unknown-linux-gnu.tar.xz.sha256
incus image import labby-incus-x86_64-unknown-linux-gnu.tar.xz \
  --alias labby-gateway-IMAGE_SHA
scripts/incus-bootstrap.sh \
  --image local:labby-gateway-IMAGE_SHA \
  --version vX.Y.Z
```

The image contains the bounded apt floor and agent runtime/toolchain floor;
bootstrap installs the selected Labby release afterward. The image includes
Node, uv-managed Python, Rust, Go, Claude Code,
Codex, Gemini CLI, mise, chezmoi, crgx, ffmpeg, and the Tailscale client.
Android tooling (`adb`, SDK platform tools, and build tools) is a separate
opt-in action, not part of the default apt floor; in-box provisioning enables
it with `LABBY_ENABLE_ANDROID_SDK=1` or `[setup].install_android_sdk = true`.
`.config/incus/labby-image.yaml`
is the source of truth for both the apt package list and the named provisioning
action scripts; bare-metal `labby setup --provision` derives its install and
verification steps from the same YAML so image builds and non-image provisioning
do not drift. The image does not bake secrets, Tailscale auth, OAuth/login state,
operator config, or tailnet join state; those remain runtime state owned by the
container after the one-time seed. The image build script explicitly strips
common secret environment variables before invoking distrobuilder, and the CI
smoke test fails if the exported image contains Labby env files, Tailscale
state/authkey files, or common secret env vars.

The independent Incus image archive is published for the supported amd64 Linux
substrate; binary releases additionally include Linux ARM64 and macOS ARM64.

## Golden Snapshots

ZFS- and Btrfs-backed Incus storage make configured golden containers cheap to
snapshot and clone. After a successful provision run:

```bash
incus stop labby-golden
incus snapshot create labby-golden configured-v1
incus copy labby-golden/configured-v1 labby-test-1
```

Do not start multiple clones that carry the same Tailscale machine state at the
same time. For parallel clone testing, reset and rejoin Tailscale in each clone
with a fresh ephemeral key before running networked checks.

Configured gateway state is intentionally inside the Incus container, not a host
bind mount. Use snapshots and normal Incus backup/export workflows for rollback
and recovery. ZFS and Btrfs are the preferred storage drivers for cheap
copy-on-write snapshots and clones; the dir driver is useful as a universal
fallback but does not provide the same storage-level efficiency. Deleting a
container deletes that container filesystem unless you first snapshot, copy, or
export it.

Bootstrap and release activation are transactions. Before mutating an existing
target, Labby validates inputs and Incus reachability and captures prior values
in a private mutation journal. If a later mutation or verifier fails, inverses
run in reverse order. If an inverse fails, the command reports both failures,
the retained journal path, and residual actions instead of claiming recovery.
Residual reports are written mode `0600` under
`/var/tmp/labby-incus-rollback-residual-*.txt` so a failed rollback remains
actionable after the bootstrap process exits.

`LABBY_INCUS_FAIL_AFTER` is a qualification-only fault hook. It accepts a named
checkpoint (`storage`, `profile`, `container-launch`, `container-start`,
`backup-config`, `hostname`, `binary`, `provision`, `readiness`, `tailscale-key`,
`tailscale-up`, or `tailscale-cleanup`) or mutation
number. Do not set it during normal deployment.
`LABBY_INCUS_SYNC_FAIL_AFTER` similarly exercises binary, assets,
`service-start`, and readiness boundaries in the release-sync transaction.

## Tailscale

Bootstrap and image provisioning use a commit-pinned official Tailscale
installer with the reviewed SHA-256 and an explicit package version. Bootstrap
ensures Tailscale is present before running the selected Labby binary's
provisioning plan, including historical binaries whose embedded installer URL
was mutable. An existing installation is left intact; checksum verification is
never bypassed to recover from upstream installer changes.

Tailscale runs inside the container and gets its own tailnet identity. `/dev/net/tun`
passthrough is required.

To join during bootstrap, provide an ephemeral, preauthorized, tag-scoped auth
key:

```bash
TS_AUTHKEY=tskey-... scripts/incus-bootstrap.sh --version vX.Y.Z
```

With the binary-owned bootstrap:

```bash
TS_AUTHKEY=tskey-... labby host incus setup --version vX.Y.Z
```

The same `TS_AUTHKEY` variable is honored by `labby setup --provision --yes`
for bare-metal or already-running container provisioning.

Add `--tailscale-ssh` only when you intentionally want Tailscale SSH enabled for
the container. Tailscale SSH is governed by tailnet ACLs; enabling it changes
who can reach the container over SSH.

## In-Box Provisioning

`labby setup --provision` is the in-box converger for both Incus and bare metal:

```bash
labby setup --provision --dry-run
labby setup --provision
labby setup --provision --yes
labby setup --provision --yes --skip-deps
```

The plan is explicit about privilege. Root actions are limited to:

- apt install of the bounded floor derived from `.config/incus/labby-image.yaml`,
  including core CLI/runtime packages plus `rsync` and `ffmpeg`; Android
  packages are opt-in
- `labby` user creation
- writing `/etc/systemd/system/labby.service`
- enabling and restarting `labby.service`
- Tailscale installation/join and apt/npm cache cleanup

User-space actions run as `labby` and install:

- Node, including `node`, `npm`, and `npx`
- `uv`, `uvx`, and a managed Python exposed as `python` and `python3`
- Rust and Go
- `claude`, `codex`, and `gemini`
- mise, chezmoi, and crgx

Provisioning does not install or initialize Incus or expose root
package/user/systemd mutation through MCP, HTTP, Code Mode, or remote admin
actions.

Supply-chain trust is intentionally explicit: the Labby release install path
requires the GitHub release checksum, and Node downloads are verified against
the upstream SHA256 manifest. `uv`, Tailscale, and the agent CLIs still trust
their upstream installer/package channels during provisioning. If that is too
broad for your environment, pre-bake those runtimes into a controlled image and
run:

```bash
labby setup --provision --yes --skip-deps
```

## System Service

The converged service is a hardened system unit:

```bash
labby host service unit
labby host service install --install-self -y
systemctl status labby --no-pager
```

The unit runs:

```text
User=labby
Group=labby
ExecStart=/usr/local/bin/labby serve
ExecReload=/bin/kill -USR1 $MAINPID
WorkingDirectory=/home/labby
WantedBy=multi-user.target
```

It also applies hardening such as `ProtectSystem=strict`,
`NoNewPrivileges=true`, `PrivateTmp=true`, restricted address families, and
explicit `ReadWritePaths` for the `labby` user's runtime state.

### Service resources and writable home

For an operator-owned gateway that runs development tools, the Unraid Incus
initializer accepts these settings in `/boot/config/plugins/labby/labby.cfg`:

```sh
LABBY_SERVICE_MEMORY_HIGH="12G"
LABBY_SERVICE_MEMORY_MAX="16G"
LABBY_SERVICE_WRITABLE_HOME="true"
```

The stock host unit sets a 4 GiB memory ceiling. Incus deployment drop-ins can
set independent limits. Inspect the active settings with
`systemctl show labby.service -p MemoryHigh -p MemoryMax -p TasksMax` inside
the container. The host runbook covers [OOM recovery](./HOST_GATEWAY.md). The writable-home option permits writes throughout
`/home/labby`, subject to ownership, while retaining the system filesystem's
read-only mounts. It does not clear other hardening such as `InaccessiblePaths`.
The resource policy also masks `/run/user` to deny access to user-session
systemd managers. Masking the stable parent covers user runtime directories
created after gateway startup; an optional mask of a missing per-user directory
would not provide that protection.
Check effective properties with `systemctl show labby.service`: container-level
systemd overrides can alter settings requested by the base unit.

The initializer reapplies these settings before the provisioning fast path and
after first-time setup. Changed service settings trigger a restart even when
the provisioning sentinel matches. An unchanged policy does not request an
additional restart.

### Legacy worker-profile rejection

`LABBY_SERVICE_WORKERS_ENABLED=true` is rejected. The earlier experimental
profile exposed the `labby` systemd user-manager socket to upstream tools.
That socket could launch services outside the gateway filesystem restrictions
and worker resource limits. It is not a supported isolation mechanism.
Setting the flag to false does not repair an existing installation: the
initializer also rejects a residual `workers.conf` drop-in, a loaded runtime
directory bind, or a user-manager socket still visible in the running gateway
namespace. It fails closed when it cannot inspect the guest. Removing a drop-in
and reloading systemd does not replace a running process's mount namespace.

For a previously configured guest, back up the upstream definitions and service
configuration, then restore each original upstream command and argument list.
Only after those definitions no longer use `/usr/local/bin/labby-worker`, stop
the old worker slice as part of a coordinated gateway restart, remove
`/etc/systemd/system/labby.service.d/workers.conf`, and reload systemd. Verify
that the restarted gateway cannot access the user-manager socket and that real
upstream tool calls still succeed. Remove the unused launcher and slice after
confirming no retained process or definition needs them. Do not stop a shared
user manager or disable lingering without checking other owners.

The supported configuration currently charges stdio tools and their descendants
to the gateway service. Resource separation needs a separately reviewed worker
mechanism; the memory and writable-home settings above do not provide it.

Readiness requires both an active `labby.service` unit and a successful loopback
`/ready` response. This prevents stale processes from masking failed service
restarts.

## Post-Provision Checklist

After bootstrap or provisioning:

```bash
incus exec labby -- systemctl status labby --no-pager
incus exec labby -- curl -fsS http://127.0.0.1:8765/ready
incus exec labby -- su - labby
```

For the first cutover from an existing host-native setup, copy the current
Labby state into the container manually:

```bash
incus exec labby -- install -d -m 0700 -o labby -g labby /home/labby/.labby
incus file push ~/.labby/.env labby/home/labby/.labby/.env
incus file push ~/.labby/config.toml labby/home/labby/.labby/config.toml
incus exec labby -- chown labby:labby /home/labby/.labby/.env /home/labby/.labby/config.toml
incus exec labby -- chmod 600 /home/labby/.labby/.env /home/labby/.labby/config.toml
incus exec labby -- systemctl restart labby
incus exec labby -- curl -fsS http://127.0.0.1:8765/ready
```

That is an operator cutover step, not bootstrap behavior. If copied config
contains host-only paths such as `/home/jmagar/...`, update them once to
container-local paths or reinstall those MCP servers inside the `labby` account.

Run interactive agent setup inside that `labby` shell:

```bash
claude login
codex login
gemini
```

When Tailscale is enabled:

```bash
incus exec labby -- tailscale ip -4
```

## Bare-Metal Variant

Bare metal uses the same in-box provisioning and system unit without the Incus
container boundary. It is appropriate for a dedicated gateway VM or host.

```bash
sudo install -D -m 755 target/release/labby /usr/local/bin/labby
sudo labby setup --provision --yes
sudo systemctl status labby --no-pager
curl -fsS http://127.0.0.1:8765/ready
```

Use the same manual `labby` user agent logins and the same dependency diagnostic
model. Do not use the older `systemd --user`, linger, or `XDG_RUNTIME_DIR`
runtime as the recommended self-host path.

## Rollback

Activation rollback restores the captured pre-activation binary, web assets,
owned `/home/labby/.labby` state, netplan bytes, network service state, and
customized Incus values, and happens automatically on verification failure.
Stopping and deleting a container is **teardown**, not rollback: it
destroys the target filesystem unless state was first snapshotted or exported.
Before activation, retain a matched copy of the binary and web assets with their
hashes and qualified state-format version. Do not restore older configuration,
credentials, provider tombstones, or transaction state over accepted operator
edits; freeze writes and reconcile the affected transaction when versions are
incompatible.
To intentionally tear down the target:

```bash
incus stop labby
incus delete labby
```

Bare-metal service teardown (this does not restore a previous release):

```bash
sudo systemctl disable --now labby.service
sudo rm -f /etc/systemd/system/labby.service
sudo systemctl daemon-reload
```

## Dependency Diagnostics

The runtime floor covers `npx`, `uvx`, `python`, `ssh`, `ffmpeg`, and
the baked agent toolchains; `adb` requires the Android opt-in. Missing additional leaf dependencies are diagnosed
from the existing bounded upstream stderr/health path and reported as redacted
hints instead of being installed automatically by the gateway runtime.
