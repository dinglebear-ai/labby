---
title: "Add a Device over SSH"
created: "2026-12-25"
updated: "2027-01-02"
---

# Add a Device over SSH

This page explains how Labby installs itself on another machine over SSH, so that you can run agents there.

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

`POST /v1/agent-host`, `{"action", "params"}`, like the account actions.

| Action | Params | Returns |
| --- | --- | --- |
| `agent_host.devices.check` | `ssh` | `{"host_key":{"known":bool,"type"?,"fingerprint"?},"signed_in":bool,"os"?,"arch"?,"user"?,"already"?}`. `signed_in` is false while the key is not known. `already` is [what Labby has it as](#machines-labby-has-already) |
| `agent_host.devices.hosts` | none | `{"hosts":[string]}`: those in this Labby's SSH configuration that it does not [have already](#machines-labby-has-already) |
| `agent_host.devices.add` | `ssh`, `name`, `host_key_fingerprint`? | the device, at once, in state `installing`. The fingerprint is required when the key is not known |
| `agent_host.devices.list` | none | `{"devices":[device],"downloads":{"bytes","limit_bytes"}}`, the caller's own devices and what is [kept to set them up](#what-a-device-needs) |
| `agent_host.devices.share` | `name`, `shared`? (default `true`), `url`? | `{"name","sharing"}`. Lets the device borrow what the caller shares here, or ends that |
| `agent_host.devices.remove` | `name`, `forget`? | the device in state `removing`. `forget: true` only drops the record, for a machine that is gone |

A device is `{"name","ssh","state","step"?,"error"?:{"kind","message"},"note"?,"online"?,"version"?,"sharing"?}`.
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

### Machines Labby has already

`agent_host.devices.hosts` leaves out this Labby's own machine, the caller's devices, and
the machines of the Labbys linked with this one: those that joined it or that it joined,
and those the caller is signed in to. It asks no other machine, so that opening the page
signs in nowhere. It compares

- the address SSH would use, with that of each device, of each link that has a port of
  its own, and with this machine's. A link to a plain `https://` address is not compared,
  because a proxy on another machine can answer there, and neither is a host behind a jump
  host;
- the name, with that of each linked Labby. One that joined over the relay has no address
  here;
- the installation IDs found when the host was last checked.

`agent_host.devices.check` signs in anyway, so it asks for the installation IDs there and
says for certain: `already` is `{"as":"this"}`, or `{"as":"linked"|"device","name"}`. The
page then names the machine and does not add it. A device that failed does not count, so
it can be set up again.

What cannot be a device for another reason, such as one without systemd, shows only once it
is added.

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
| `install VERSION CHANNEL ACP_V2 LABBY KIT` | seeds a new configuration with the main host’s ACP v2 preference and installs Labby, Node.js, the ACP adapters and a per-user service with the agent host on, on a free loopback port. `LABBY` and `KIT` say where the program and the [rest](#what-a-device-needs) come from: the SHA-256 of what this Labby sent there, `fetch` to have the device download it, or `ask` to end in `wants` if it is missing. `VERSION` can be `latest`. Safe to repeat |
| `labbys` | prints the installation ID of every Labby the SSH user has there, running or not |
| `token LABBY_HOME PORT` | prints the token of the Labby there, if this user's own program listens on that port. Another user of the machine could take the port while Labby is down |
| `remove` | stops and removes only what `install` made. Chats, accounts and other Labbys stay. First the machine is asked for its installation ID: while another device here is the same machine, only the record goes, and when the machine does not answer, its Labby stays and the device fails |

Standard output has only these lines; everything else goes to standard error:

```text
step NAME
ready VERSION PORT ID LABBY_HOME
token TOKEN
absent
labby ID
wants PLATFORM [labby] [kit]
unreleased PLATFORM
unusable PLATFORM
error KIND MESSAGE
```

`NAME` is `checking`, `labby`, `node`, `adapters`, `service` or `starting`. In between,
Labby itself is at `downloads` and `sending`.
`KIND` is `unsupported`, `missing_tool`, `download_failed`, `service_failed` or
`not_ready`. `ID` is the installation ID of the Labby there, or `-`: two names for
one machine have the same. The exit status is 0 after `ready`, `wants`, `token`, `labby` or `absent`. When this user
already runs a Labby with an agent host, `install` reports that one and changes
nothing, and `remove` leaves it alone. The token stays in `LABBY_HOME/.env`.

### What a device needs

A device needs Labby itself and a kit: Node.js, and the two ACP adapters with the
Claude and Codex programs. This Labby gets both and sends them over SSH, so a
device needs no way to nodejs.org, npm or GitHub, and the second device does not
download anything again.

1. `install` with `ask` checks the device and ends in `wants PLATFORM labby kit`,
   with only what it lacks. It has installed nothing by then. It may have let the user's
   services run without a login (`loginctl enable-linger`), which it needs to check them,
   and deleted what a setup that was cut off left. `PLATFORM` is `linux-x64`,
   `linux-arm64` or `darwin-arm64`.
2. This Labby gets what is missing. A device of its own platform gets the program
   this Labby runs. For another one it downloads the release of its version, or the
   newest one of its channel if there is none, with the provenance GitHub signed
   checked as always. It makes the kit by running the same script here:
   `kit PLATFORM FILE`, with the versions, checksums and npm options a device would use.
   npm picks the programs for another platform.
3. It sends them to `~/.labby-device/.sent-labby` and `.sent-kit` and runs `install` again
   with their SHA-256. The device checks both before it uses them. That adds no trust:
   whoever sends them already has a shell there.

If this Labby cannot download something, the device does it itself, and `note` in the
list says why until the device is ready.

Downloads are in `agent-host/device-downloads/`, each with its SHA-256, which is checked
again before every use. A kit is about 400 MB and is named after the versions in it; one of
other versions is deleted when Labby starts or downloads the next. A device gets new
versions when it is set up again. After each download what was used longest ago goes, until
the rest is at most 2 GiB. While a kit is being made it needs up to 2.5 GB more. `downloads` in the list has the size and the limit. Everything there can
be deleted at any time, and needs no backup.

Claude Code may not be passed on, so a kit is only ever made by a Labby for its owner's
own devices, from the official sources. None of it is in the repository, a release or the
Docker image.

### A version without a release

This Labby can be a build that was never released, or one that is newer than the
release of the same version, which lacks the agent host. A device of the same platform
gets this very program, so that does not matter to it. If the program does not run there,
as one that was built on a newer system may not, the script prints `unusable PLATFORM` and
the device gets the release after all. Another one, such as a Mac added
from Linux, gets the newest release of the same channel in place of it. The device's
`version` then differs from this Labby's, as it can when a device already has a Labby. If
that release has no agent host, the setup ends in `unsupported`.

The script prints `unreleased PLATFORM` where a release is missing or lacks the agent
host. It counts as missing only when GitHub answers 404 for it (`install.sh` exits
with 4): any other failure is `download_failed`.
