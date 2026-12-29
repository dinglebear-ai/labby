---
title: "Serve selected CLI tools as MCP"
created: "2026-11-21"
updated: "2026-12-29"
---

# Serve selected CLI tools as MCP

On Linux, `labby cli serve` runs a standalone MCP server over stdio. It needs
neither a Labby daemon nor access to Labby's credentials. A standard MCP
client may launch it directly. Register it with a Labby gateway as a regular
stdio upstream to use the normal admin, authorization, exposure, and Code Mode
surfaces. It does not advertise resources or prompts.

## Describe the tools

Place a manifest in an operator-managed directory outside credential and user
homes, for example `/var/lib/labby-upstreams/my-cli/tools.toml`. Confirm that
every configured command does what its `effect` says. The adapter does not prove
the intent of a binary. Only approve native application executables you trust,
not process launchers, interpreters, or daemons.

```toml
[[tools]]
name = "hello"
description = "Print one of the approved greetings"
executable = "/usr/bin/printf"
args = ["%s"]
read_only = true

[tools.choices]
world = ["Hello world"]
labby = ["Hello Labby"]
```

Without a `choices` table the tool takes no input and runs the fixed arguments.
With choices, the tool takes one enum field and appends the configured argument
sequence for that value. The caller cannot supply an executable, args, shell,
environment or working directory. The server runs at most four calls at once and
lets others wait. It caps the output and runs each tool without ambient
environment or stdin, under a deadline.

| Field of a tool | Meaning |
| --- | --- |
| `executable` | An absolute path. Or: |
| `command` | A bare name that each machine looks up in its system folders. |
| `args` | The fixed arguments. `{now}` stands for the time, as `20261229-171500`. `{name}` stands for a value of `values`. |
| `effect` | `read`, `change` or `destroy`. `read_only = true` is the same as `read`. |
| `timeout_seconds` | 10 unless given, at most 60. |
| `output_kb` | 64 unless given, at most 4096. More output than that is an error, never a cut answer. |

## Run a tool on your other machines

Name the machines once, at the top of the manifest. Every tool then takes a
`device`, and one that only reads also takes `all`:

```toml
devices = [
  { name = "here" },
  { name = "nas", ssh = "nas", about = "storage server with the photos" },
]

[[tools]]
name = "pools"
description = "The ZFS pools of a device, with size, use and health."
command = "zpool"
args = ["list", "-Hp", "-o", "name,size,allocated,free,capacity,health"]
effect = "read"
```

`ssh` is a host of the SSH configuration of the account that runs `labby cli
serve`, or `user@host`. A device without `ssh` is the machine itself. `about`
tells the agent what the machine is, so that it can choose one. The other
machine needs a POSIX `sh` and nothing of Labby's. Its host key must be known
already. It enforces the command and the deadline itself, so a lost connection
leaves nothing running.

The answer has the output of each machine under `devices`. A machine that lacks the
command is left out of `all`. One that could not be reached is named under
`unreachable`, and one where the command failed under `failed`, each with the reason.

Commands run as the account that SSH signs in as. For a machine that only has
root, give Labby's key a forced command in that machine's `authorized_keys`
rather than a shell, or leave the machine out. A tool that needs root, such as
`smartctl`, needs a rule in the machine's `sudoers` for that one command with its
fixed arguments, and the manifest then runs `sudo -n`. Labby does not set that up.

## Commands that change something

A tool with `effect = "change"` runs on one device at a time. Its description
tells the agent that it changes something, and its MCP hints say the same.
Whoever writes the manifest approves it.

A tool with `effect = "destroy"` asks the person every time, before it runs, with an
MCP elicitation that names the exact command and the device. If the client cannot
show the question, or the answer is no, the command does not run. The question is for
that one call: an answer cannot be used again or for another device.

The question also reaches the person when an agent calls the tool in Code Mode or
through a linked Labby. It needs a client with form elicitation that speaks MCP
2026-07-28, or an older one that connects through `labby mcp` to a running Labby. An older
client that connects straight to `/mcp`, or to `labby cli serve` itself, gets the refusal.

Things to act on come from the device, never from the caller alone:

```toml
[[tools]]
name = "restart_container"
description = "Restart one container."
command = "docker"
args = ["restart", "{container}"]
effect = "change"
[tools.values.container]
description = "The container's name"
list = ["ps", "--all", "--format", "{{.Names}}"]
```

The same command, with the arguments of `list`, must print the value on a line of its
own. Anything else is refused, and so is a value that starts with a dash.

`docker`, `zfs`, `zpool` and `systemctl` have more rules, because access to them can
be as good as root. Only a fixed set of their subcommands can be approved: no `exec`, `run`,
`cp`, `inspect`, `send` or `receive`. Lists of containers and units must name
their fields, and fields that can hold secrets, such as the environment, are
refused. A subcommand that loses data has to be `destroy`; Labby refuses the
manifest otherwise. Unknown options are rejected.

## Add it to the gateway

For the browser's **Add Server → Add CLI** flow on Linux, the host operator
sets `LABBY_CLI_MCP_MANIFEST_ROOT` in the gateway process environment to a
trusted, absolute, canonical directory, for example
`/var/lib/labby-upstreams`. The manifest and its parent directories must be
owned by root or the gateway's effective user, must not be group- or
other-writable, and must not have set-ID bits. The runtime account also needs
read and directory-traversal access. Use canonical paths, not symlinks.

An installation administrator enters the absolute manifest path and confirms
in Add Server. This is a host path, not a browser file or upload. The
gateway writes a restricted launch selector, then rechecks it on connect
and reconnect. It only starts the running Labby executable as
`cli serve --manifest <path>` and accepts no extra arguments, injected
environment or credentials, or lifecycle override. Keep the spawn guard
enabled. **Do not add the Labby binary to `extra_stdio_commands` for Add CLI.**

Manual operator-authored stdio registration is separate. It still uses
the ordinary command allowlist and retains its existing semantics. If you
intentionally approve this generic invocation, use the installed Labby
binary's exact path rather than allowing by basename:

```bash
labby server add my-cli --command /usr/local/bin/labby \
  --arg cli --arg serve --arg=--manifest --arg /var/lib/labby-upstreams/my-cli/tools.toml
labby server test my-cli --json
labby code search 'my-cli hello'
```

This creates the same upstream as [any configured stdio MCP server](../services/UPSTREAM.md#stdio-upstream).
For other data paths, configure only the explicit read-only sandbox grants
the command requires. Standard MCP listing and invocation use the same
gateway scopes and visibility as other upstreams. If Code Mode hides raw
upstream tools from the root MCP listing, discover and invoke them with
Code Mode or with an appropriately scoped MCP route.
