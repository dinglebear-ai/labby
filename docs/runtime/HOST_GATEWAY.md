---
title: "Run Labby as a service on a server"
created: "2026-07-30"
updated: "2027-01-02"
---

# Run Labby as a service on a server

This page shows how to set up a Linux server that runs Labby all the time, and how to update it, go back a version and fix it when it stops.

You need a server or virtual machine of its own, with Ubuntu 26.04 and an amd64 processor. There is no Docker image or Compose file.

Why a whole machine? Labby starts other programs while it runs: MCP servers that talk over stdin and stdout (stdio), and agents such as Claude Code and Codex. They need a normal system with installed packages, systemd, SSH and room for their caches. A system container that you look after yourself works too: treat it as the server and run every command on this page inside it.

## Set up the server

`labby setup --provision` installs everything that Labby needs on the server:

```bash
labby setup --provision --dry-run
labby setup --provision
labby setup --provision --yes
labby setup --provision --yes --skip-deps
```

Start with `--dry-run`, which shows what would happen and changes nothing. `--yes` skips the question before it starts.

The setup needs root, a running systemd, Ubuntu 26.04 and an amd64 processor. It checks all 4 first and changes nothing on another kind of machine. `--dry-run` names what is missing, with `ok: false` and `problems` in `--json`. With `--skip-deps` it needs only root and systemd.

To join the server to your Tailscale network in the same step, pass an auth key that is ephemeral and preauthorized:

```bash
TS_AUTHKEY=tskey-auth-... labby setup --provision --yes
```

The key goes to `tailscale up` through a file that only root can read, and that file is removed afterwards. Leave `TS_AUTHKEY` out to skip joining. The Tailscale program is installed either way, unless you use `--skip-deps`, which skips both.

### What it does as root

- It installs the apt package floor (`git`, `openssh-client`, `gh`, `ca-certificates`, `curl`, `jq`, `ripgrep`, `lsof`, `rsync`, `xz-utils`, `python3`, `zsh`, and `ffmpeg`).
- It creates the user `labby` with its home folders and a `PATH` block in its `.zprofile`, and makes that user the owner of everything in `/home/labby`. The user gets zsh when `/usr/bin/zsh` exists, and otherwise `/bin/bash` or `/bin/sh`, because `--skip-deps` and `labby setup --deployment native` don't install zsh. If the user already exists, it keeps its shell. The one exception is `/usr/bin/zsh` when zsh isn't installed: it then gets bash or sh too.
- It installs Go. This deletes and replaces `/usr/local/go`, and links `go` and `gofmt` into `/usr/local/bin`. The plan prints this step as `[labby]`, together with Rust.
- It installs the Tailscale program. This adds Tailscale's apt repository and removes leftover Tailscale state files. It then joins your network if you passed a key.
- It clears caches: all downloaded apt packages and package lists on the server, and the `labby` user's npm download cache.
- It installs the Android packages, if you asked for them.
- It copies the Labby you are running to `/usr/local/bin/labby`, if that file isn't there yet.
- It writes `/etc/systemd/system/labby.service`, turns the service on and restarts it. `LABBY_HOST_WATCHDOG=1` adds the watchdog described under [System service](#system-service).

Two checks before the restart can change settings you already have:

- If sign-in with OAuth is on and the key that protects stored tokens is missing, Labby [makes one](OAUTH.md#the-encryption-key).
- If you use the Microsandbox runner and its image name can change over time, Labby replaces the name with the image's exact digest. If the `labby` user doesn't have that image yet, Labby downloads it.

### What it does as the `labby` user

It installs Node v24.x, `uv` (Python itself is Ubuntu's `python3` package), Rust, `claude`, `codex`, `gemini`, mise, chezmoi and crgx.

### Add the Android tools

The Android SDK and `adb` are not installed unless you ask. To add them, set `install_android_sdk = true` under `[setup]` in `config.toml`, or set `LABBY_ENABLE_ANDROID_SDK=1`. Either one is enough.

Nobody can install system packages or change system users or services on the server over MCP, HTTP, Code Mode or the remote admin actions. Only this command does that.

### What Provisioning Trusts

Most of what the setup downloads is checked against a hash, a fingerprint that changes if the file changes. When a hash doesn't match, that step stops. This table shows what is checked and what you still have to trust:

| Installed | Checked against a hash in the plan | What you still trust |
| --- | --- | --- |
| apt packages, Android packages | Nothing. Their versions aren't fixed | The apt sources set up on the server |
| Node, `uv`, Go | The whole archive | Nothing else |
| Rust | The `rustup-init` program | The fixed toolchain version, which `rustup-init` downloads from the Rust project |
| `claude`, `codex`, `gemini` | The main npm package of each | The npm registry, for the packages these need, including the platform packages of `claude` and `codex`, and any install script they run as `labby` |
| mise | The installer script, which holds the hash of the tool's archive and checks it | Nothing else |
| chezmoi, crgx | The installer script | The tool itself, which the script downloads from its project |
| Tailscale | The installer script, which runs as root | Tailscale's apt repository and its signing key, which the script adds to the server, for the fixed client version |

If a step's commands are already there, it is skipped (for Node, when it is v24.x). Labby then neither replaces that copy nor checks it.

If you don't want to trust these sources on your server, install the tools yourself from a source you do trust. Then run `labby setup --provision --yes --skip-deps`, which only creates the user and installs the service.

The Labby program has its own checks. The release installer checks the GitHub release checksum and the archive's attestation, GitHub's signed record of where a file was built: the repository, the release workflow, the exact tag and that GitHub's own runner built it. It uses the GitHub CLI on the server if that is recent enough, and otherwise a fixed copy whose hash it checks.

If you want the exact steps, versions and hashes, they are in [`.config/provision/labby-host.yaml`](../../.config/provision/labby-host.yaml). [`provision-supply.json`](../../.config/provision/provision-supply.json) beside it lists only the versions and hashes, and CI fails when the two differ. `crates/labby/src/dispatch/setup/provision.rs` builds the plan into the program and puts the steps in order.

## System service

Labby runs as a systemd service with tight limits on what it may touch:

```bash
labby host service unit
labby host service install --install-self -y
systemctl status labby --no-pager
```

- `labby host service unit` prints the service file.
- `labby host service install` writes or updates `/etc/systemd/system/labby.service`, turns it on and restarts the service. With `--install-self` it also installs the Labby you are running.

### If an install or update fails

Before it changes anything, Labby saves the service file as it was, and whether the service was on and running. If checking, loading, turning on or restarting the service fails, or Labby doesn't become ready, everything goes back to that saved state. If going back fails too, you see both errors, and you have to sort out the service by hand.

Going back never touches `.env`, its backups, `config.toml` or the service's drop-in files. So after a failed install you may keep a new `LABBY_TOKEN_ENCRYPTION_KEY` or a Microsandbox image with a fixed digest. Both also work with the version you went back to. Don't remove the key: stored sign-ins may already depend on it.

### Go back to the version before

After an update with `--install-self`, Labby keeps the version before it and how its service was set up. To go back:

```bash
labby host service rollback -y
```

### If an update was cut off

An update can be cut off, for example when your SSH connection drops. `labby host service status` then shows `unfinished_change`. Nothing is undone by itself: the new version stays, also after a plain `restart`, and the one before it is kept.

- To finish the update, run `labby host service install -y`.
- To go back to the version before, run `labby host service rollback -y`.

An older Labby may not understand the notes that a newer one leaves about an unfinished update. If going back was cut off right after the older version was put in place, `labby host service restart` stops with an error and changes nothing. Run `host service restart -y` once with the newer program to settle it.

### Let a watchdog restart Labby

Set `LABBY_HOST_WATCHDOG=1` when you install the service to add a watchdog: a small check beside Labby that restarts it when it stops answering.

- It checks every 30 seconds and gives Labby 3 seconds to answer. It uses the same address as the host service commands. It reads `.env` on every check, and `labby host service install` and `restart` copy a changed `[mcp]` host or port from `config.toml` into it.
- It pauses while `/run/labby-maintenance` exists, or while the service is being restarted or updated.
- After a failed check it waits 5 seconds, restarts the service, and then checks again after 1, 2, 4 and 8 seconds.
- If the restart is refused, the service has used up its allowed starts, or Labby still isn't ready, `labby-watchdog-escalation.service` starts. It adds the state of the service and the last 100 log lines to `/var/lib/labby/watchdog/recovery-failures.log`, and writes a log entry with the tag `labby-watchdog-escalation`.

The watchdog doesn't send you a message. Set up your own alert on that tag. The service itself stops trying after 5 crashes, so it can't restart forever.

### Remove the service

`labby host service uninstall -y` stops and removes the watchdog first and then `labby.service`. It also removes a watchdog whose `labby.service` is already gone. The watchdog's log stays. If a part of the watchdog can't be stopped or removed, the command stops with an error and leaves `labby.service` installed. Fix the cause it shows and run the command again.

### If Labby runs out of memory

The service may use up to 4 GiB of memory and 1,000 tasks. When the memory runs out, the system stops one process, and it picks an agent or an app's terminal before Labby. `OOMPolicy=continue` keeps Labby and the other sessions running. For each session that ended, the log has an `agent exited` line with `signal: 9`.

5 starts within 60 seconds can use up the allowed restarts. Look at the limits, the number of restarts and the log before you start the service again:

```bash
systemctl show labby.service -p MemoryMax -p MemoryHigh -p TasksMax -p Result -p NRestarts
journalctl -u labby.service -b
```

If you see `oom-kill` and then `start-limit-hit`:

1. Make the Code Mode pool and its overflow smaller, or lower the agent host's `max_running_sessions`, so that they fit the server's memory. See [Supported sections](CONFIG.md#supported-sections).
2. Run `systemctl reset-failed labby.service` and `systemctl start labby.service`.
3. Check the service, and that `/ready` answers on the server itself.

### What the service file holds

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

It also sets `ProtectSystem=strict`, `NoNewPrivileges=true`, `PrivateTmp=true`, a short list of allowed network address families, and `ReadWritePaths` with the folders that the `labby` user may write to.

### Check that Labby is ready

After an install or restart, Labby counts as ready only when `labby.service` is active and `/ready` answers with success. The second check matters because an old process could otherwise hide a failed restart. Labby asks at the address it is set to listen on (`LABBY_MCP_HTTP_HOST`, then `mcp.host`), or at the server's own loopback address if that is a wildcard or not set.

`labby host service status` exits with 0 only when the service is installed and `/ready` answers on the server. If the service isn't installed, is stopped or isn't ready, it exits with 1 and still prints the full report. Older releases exit with 0 in those cases too. A script that needs the reason can read these fields from `labby host service status --json`:

| Field | When the service runs | Otherwise |
|---|---|---|
| `installed` | `true` | `false` when there is no service file |
| `active_state` | `"active"` | another systemd state such as `"inactive"` or `"failed"`, or `null` when not installed |
| `local_ready` | `true` | `false` when `/ready` says no or another process answers it, `null` when nothing answers or Labby can't tell which process did |
| `local_ready_error` | `null` | the reason, when it is known |

```bash
sudo labby host service status --json |
  jq -e '.installed and .active_state == "active" and .local_ready == true' >/dev/null
```

`local_ready` is a single check. After `systemctl start`, wait for `/ready` first. Labby also counts as ready here when part of it needs attention, just as it does for `curl -f`.

### What `/ready` answers

- **503 with `status: "not_ready"`** and `pending`: Labby is still starting.
- **200 with `status: "ready"`**: everything works.
- **200 with `status: "degraded"`** and a list of codes in `degraded`: Labby works, but an optional part needs attention.

The codes are:

- `access_setup_pending` and `access_blocked`, read from the access database on each check.
- `file_stash_unavailable`, when the [Stash](../services/STASH.md) is on but its storage is blocked. While the Stash repairs itself at startup, `/ready` is 503.
- Codes for a part that failed at startup, listed in `crates/labby/src/runtime_health.rs`. Examples are `artifacts_unavailable`, `access_unavailable`, `usage_telemetry_unavailable`, `browser_sessions_unavailable`, `agent_notifications_unavailable`, `log_file_unavailable` and `gateway_import_degraded`.
- `state_storage_unwritable`, checked while the server runs. It goes away when Labby can write to its folders again.

`curl -f` accepts a Labby that needs attention. A check that must not accept it has to look for `status == "ready"`.

To find the cause, run `doctor system.checks` (look for `capability:<code>`) or `labby setup check` (look for the `config` check). If the Stash got blocked after startup, neither shows it: the cause is in the server log. [Readiness codes](../services/DOCTOR.md#readiness-codes) explains each code.

### What happens during a restart

A restart keeps Labby's HTTP port open. Labby hands its open port to systemd under the name `labby-http` (`FileDescriptorStoreMax=1` makes that possible), and new connections wait there until the new process takes them. Your reverse proxy sees a slow answer, not HTTP 502. Its read timeout must be longer than a restart takes.

When Labby is told to stop, it ends notification subscriptions at once and gives running calls up to 30 seconds. A call that still runs after that is cut off, and the app that made it can't know how it ended. A connection that was accepted just before gets 1 second to send its first request, which Labby then answers.

Some cases are different:

- Only `systemctl restart` and automatic restarts keep the port open. `systemctl stop` closes it.
- A service file from an older Labby can't do this. Run `labby host service install -y` once. The restart after that one is the first that keeps the port open.
- A Labby from before this feature can't take over the port and fails to start with `Address already in use`. If you put such a version in place by hand, use `systemctl stop labby.service` and `systemctl start labby.service`, not `restart`.
- On macOS (launchd), and when Labby listens on a Unix socket, the port isn't kept. A restart there refuses connections until the new process listens.

## Check the server after setup

```bash
systemctl status labby --no-pager
curl -fsS http://127.0.0.1:8765/ready
sudo su - labby
```

The last command opens a shell as the `labby` user. Sign in to each agent there:

```bash
claude login
codex login
gemini
```

If you use Tailscale, this shows the server's address:

```bash
tailscale ip -4
```

## Update the service

Updating takes 2 commands on the server:

```bash
labby host update
sudo "$HOME/.local/bin/labby" host service restart --install-self --yes
```

The first command downloads and checks a release and puts it in `~/.local/bin` (or `--install-dir`). It doesn't touch `/usr/local/bin/labby`, which the service runs. With `--dry-run` it only looks up the release and shows its name and path, and it fails if there is none for this kind of machine. Add `--channel dev` for the dev channel. That choice is saved beside the program, and later updates keep it until you pass another `--channel`.

The second command copies that program to `/usr/local/bin/labby`, restarts the service and waits for `/ready`. If a step fails, it puts the old program and service file back. First it waits, for up to 30 minutes, until no agent, Code Mode script, request or terminal command is running. `--wait <MINUTES>` changes how long, and `--now` cuts them off.

If the new version doesn't come up, Labby's data from before the update is put back too. See [In-place updates](../design/IN_PLACE_UPDATES.md). After an update that worked, `sudo labby host service rollback --yes` takes you back to the version before.

## Try your own build on the server

If you work on Labby's code, you can run your own build as the same service:

```bash
cargo build --workspace --features labby/product --bin labby
sudo install -D -m 755 target/debug/labby /usr/local/bin/labby
sudo labby host service restart -y
```

Don't use `systemd --user`, linger or `XDG_RUNTIME_DIR` for this. Only the system service is supported.

On a server that people rely on, use a release, and [back up Labby's data](DISASTER_RECOVERY.md) before you update.

## If a command is missing

MCP servers on this machine often need `npx`, `uvx`, `python`, `ssh` or `ffmpeg`. When one is missing, Labby finds that out from the server's error output and shows a hint without any secrets in it.

On a server you set up with `labby setup --provision`, `ffmpeg: command not found` means that the setup didn't finish or that something was removed later. Run `labby setup --provision --dry-run` to see what is missing, and then run the setup again.
