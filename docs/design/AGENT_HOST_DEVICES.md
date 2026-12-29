---
title: "Add a Device over SSH"
created: "2026-12-25"
updated: "2026-12-29"
---

# Add a Device over SSH

An administrator adds another machine from Labby's web UI. The only thing done
beforehand is that this Labby's OS user can sign in to the machine with an SSH
key. Labby installs itself there as a service of that SSH user, and the
machine's agent host opens through this Labby by name.

## Decisions

- **SSH carries everything.** Installing, removing and every chat connection
  use the system `ssh` with this Labby's own `~/.ssh` configuration and keys.
  The device's Labby listens on loopback only. No Tailscale, open port or
  public address is needed.
- **No link credential is stored here.** The SSH key already gives a full
  shell. For each connection Labby reads the device's own token over SSH, keeps
  it in memory for that connection and never logs it.
- **It runs as the SSH user**, so agents see that user's files. The system-wide
  Linux service runs as the `labby` user and does not fit.
- **A new host key is shown, never accepted silently.** The administrator
  confirms its fingerprint. A changed key is refused.
- **Only `lab:admin`** can use these actions. A device belongs to the person
  who added it, and nobody else sees or opens it through this record. Another
  administrator can still add the same machine, because the SSH key is this
  Labby's.
- **Revoking.** Remove the device here, or delete this Labby's key from
  `authorized_keys` there. Either works while the other side is offline.

## Actions

`POST /v1/agent-host`, `{"action", "params"}`, like the account actions. The
existing `gateway.ssh_hosts.list` lists the hosts in this Labby's SSH
configuration.

| Action | Params | Returns |
| --- | --- | --- |
| `agent_host.devices.check` | `ssh` | `{"host_key":{"known":bool,"type"?,"fingerprint"?},"signed_in":bool,"os"?,"arch"?,"user"?}`. `signed_in` is false while the key is not known |
| `agent_host.devices.add` | `ssh`, `name`, `host_key_fingerprint`? | the device, at once, in state `installing`. The fingerprint is required when the key is not known |
| `agent_host.devices.list` | none | `{"devices":[device]}`, the caller's own |
| `agent_host.devices.share` | `name`, `shared`? (default `true`), `url`? | `{"name","sharing"}`. Lets the device borrow what the caller shares here, or ends that |
| `agent_host.devices.remove` | `name`, `forget`? | the device in state `removing`. `forget: true` only drops the record, for a machine that is gone |

A device is `{"name","ssh","state","step"?,"error"?:{"kind","message"},"online"?,"version"?,"sharing"?}`.
`sharing` is `{"connected","seen_at","loans"}` while the device can borrow accounts.
`state` is `installing`, `ready`, `removing` or `failed`. `step` is where the
setup is, or where it stopped. A failed device with a
`version` was installed, so its removal failed: remove it again. One without can be
removed, or added again under the same name and host. Clients poll `list`
while a device is installing or removing; a removed one leaves the list. `online`
is there only when `ready`, once the device was tried lately. While it is false,
`error` says why.

`GET /v1/agent-host/peers/{name}` opens the device's agent host, as it does for
a linked Labby. `POST /v1/agent-host/peers/{name}` forwards an account action
to it, which is how the web UI signs in Claude and Codex there. A device
cannot take the name of an existing upstream.

## Accounts for a device

A device has logins of its own until somebody turns sharing on for it. Then it
joins this Labby over [the relay](AGENT_HOST_RELAY.md), because a loan needs a
connection from the device to here that is also there between chats, and SSH goes
the other way. So this Labby needs a public `https://` address, or one given as
`url`.

- **Off by default, and a choice of its own.** Whoever uses the machine as the
  SSH user, and the agents there, can use what is lent to it. The page says so.
- **The join code goes over SSH in the body of the request** to the device's
  Labby. It is on no command line, in no log and not in `devices.json`. If the
  join fails, the code is void at once.
- **It joins to borrow only.** Its chats open over SSH as before, and it opens
  neither this Labby's nor another machine's.
- **Only for a machine that one person here has.** To the Labby there everybody
  who comes over SSH is one owner, so another administrator's chats on it could
  use the accounts. Labby refuses to share then, and stops sharing when another
  administrator adds the machine later: at once if the SSH name is the same, else
  when the setup of their device tells which machine it is.
- **It ends with the device.** Turning it off, removing and forgetting the device
  void its code and its key and close what it has open.

## The script on the device

`scripts/device-setup.sh` is POSIX `sh`, embedded in the binary and piped to
`ssh HOST sh -s -- COMMAND`. It gets no secret.

| Command | Does |
| --- | --- |
| `install VERSION CHANNEL ACP_V2 [SHA256]` | seeds a new configuration with the main host’s ACP v2 preference and installs that release with this Labby's own `install.sh`, the ACP adapters and a per-user service with the agent host on, on a free loopback port. Without a release that will do it ends in `unreleased` before anything else is installed: see [A version without a release](#a-version-without-a-release). With `SHA256` it installs the program with that digest that was sent there. `VERSION` can be `latest`. Safe to repeat |
| `token LABBY_HOME PORT` | prints the token of the Labby there, if this user's own program listens on that port. Another user of the machine could take the port while Labby is down |
| `remove` | stops and removes only what `install` made. Chats, accounts and other Labbys stay. First the machine is asked for its installation ID: while another device here is the same machine, only the record goes, and when the machine does not answer, its Labby stays and the device fails |

Standard output has only these lines; everything else goes to standard error:

```text
step NAME
ready VERSION PORT ID LABBY_HOME
token TOKEN
absent
unreleased SYSTEM PROCESSOR
error KIND MESSAGE
```

`NAME` is `checking`, `labby`, `node`, `adapters`, `service` or `starting`.
`KIND` is `unsupported`, `missing_tool`, `download_failed`, `service_failed` or
`not_ready`. `ID` is the installation ID of the Labby there, or `-`: two names for
one machine have the same. The exit status is 0 after `ready`, `token` or `absent`. When this user
already runs a Labby with an agent host, `install` reports that one and changes
nothing, and `remove` leaves it alone. The token stays in `LABBY_HOME/.env`.

### A version without a release

This Labby can be a build that was never released, or one that is newer than the
release of the same version, which lacks the agent host. `install` then prints
`unreleased` with the device's `uname -s` and `uname -m`. It counts as missing only
when GitHub answers 404 for it (`install.sh` exits with 4): any other failure stays
`download_failed`. What follows depends on the device:

- **The same system and processor as this Labby.** Labby sends the program it runs
  over SSH to `~/.labby-device/.sent-labby` and runs `install` again with its
  SHA-256. The device checks that digest, and `install.sh` runs the program before
  it activates it. That adds no trust: whoever sends it already has a shell there.
- **Another one**, such as a Mac added from Linux. This program cannot run there, so
  `install latest` installs the newest release of the same channel, with its
  provenance checked as always. The device's `version` then differs from this
  Labby's, as it can when a device already has a Labby. If that release has no agent
  host, the setup ends in `unsupported`.

A version that has a release always installs that release.
