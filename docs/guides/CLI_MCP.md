---
title: "Let agents use chosen command line tools"
created: "2026-11-21"
updated: "2027-01-02"
---

# Let agents use chosen command line tools

On Linux, `labby cli serve` turns commands that you choose into tools for your agents. You write each command down in a file. An agent can run those and nothing else: it can't change the program, its options, the folder or the environment.

An AI app can start it directly, without a running Labby and without Labby's passwords. Or add it to Labby like any other MCP server, so that Labby's rules and Code Mode apply. It offers tools only, and no files or prompts.

## Describe the tools

Put the file, called a manifest, in a folder that you manage and that holds no passwords and isn't anyone's home, for example `/var/lib/labby-upstreams/my-cli/tools.toml`.

**You vouch for what each command does.** Labby can't tell whether a program really does what its `effect` says. Choose only normal programs that you trust, and no shells, script runners, program starters or background services.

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

With `choices`, the agent picks one of the names, and Labby adds the arguments you wrote for it. Without `choices`, the tool takes no input and always runs the same way.

At most 4 calls run at once, and others wait. Each has a time limit, a limit on its output, and gets neither input nor the environment of the program that started it.

| Field of a tool | What it is |
| --- | --- |
| `executable` | The full path of the program. Or: |
| `command` | Only its name. Each machine looks it up in its system folders. |
| `working_directory` | A full path, `/` if you don't give one. It has to exist on every machine the tool runs on, or nothing runs there. |
| `args` | The arguments. `{now}` stands for the time, as `20261229-171500`, but not in a tool that loses data. `{name}` stands for a value of `values`. |
| `effect` | `read`, `change` or `destroy`. `read_only = true` is the same as `read`. |
| `timeout_seconds` | 10 if you don't give one, at most 60. Labby itself waits 30 seconds for a call, unless `upstream_request_timeout_ms` says more. After that the call has failed, though the command can go on until its own limit. |
| `output_kb` | 64 if you don't give one, at most 4096. More output than that is an error. You never get a part of the answer. |

## Run a tool on your other machines

Name the machines once, at the top of the file. Every tool then takes a `device`, and a tool that only reads also takes `all`:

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

- `ssh` is a host from the SSH settings of the account that runs `labby cli serve`, or `user@host`. Without `ssh`, it is the machine itself.
- `about` tells the agent what the machine is, so that it can choose the right one.
- The other machine needs a normal `sh` and nothing from Labby. Its host key has to be known already.
- It keeps the time limit by itself, also when the connection breaks, and then ends the command and what that started. If the connection breaks while a command runs, the answer says that the command may have done its work.

**This doesn't work from a Labby that closes its servers off from the rest of the machine.** The Linux service does that (see [local servers](../services/UPSTREAM.md#stdio-upstream)): SSH's keys and settings are out of reach there, so a file with an `ssh` device is refused. Tools on the machine itself still work.

Elsewhere, the server gets neither `SSH_AUTH_SOCK` nor `LABBY_HOME` from Labby. So the key has to work without an SSH agent. Host keys that you confirmed on the Devices page of a Labby with its own home don't count either: add them to `~/.ssh/known_hosts`.

The answer has each machine's output under `devices`. With `all`, a machine without the command is left out. One that couldn't be reached is under `unreachable`, and one where the command failed is under `failed`, each with the reason.

Commands run as the account that SSH signs in as. **If a machine has only root**, give Labby's key one fixed command in that machine's `authorized_keys` and no shell, or leave the machine out. A tool's command can't be `sudo`.

## Commands that change something

**`effect = "change"`** runs on one device at a time. The agent is told that the tool changes something. You approve it by writing it into the file.

**`effect = "destroy"`** asks the person every time before it runs. The question names the exact command and the device. If the app can't show the question, or the answer is no, nothing runs. A yes counts for that one call only. Up to 8 questions can wait, for 2 minutes at most. All callers share those 8, because the server can't tell them apart.

The question also reaches you when an agent uses the tool in Code Mode or through a linked Labby. Your app has to be able to show such questions, and either speak MCP 2026-07-28 or connect through `labby mcp` to a running Labby. An older app that connects straight to `/mcp`, or to `labby cli serve` itself, gets a no.

**What a command acts on has to come from the device's own list,** not only from the agent:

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

The same command, with the arguments in `list`, has to print the value on a line of its own. Anything else is refused, and so is a value that starts with a dash.

A program or argument that looks like it loses data, such as `rm` or `--delete`, has to be `destroy`. That only catches slips. You know what a command does, and Labby doesn't.

**`docker`, `zfs`, `zpool` and `systemctl` have more rules**, because they can be as good as root:

- Only some of their subcommands are allowed. `exec`, `run`, `cp`, `inspect`, `send` and `receive` aren't.
- Lists of containers and services have to name the fields they show. Fields that can hold secrets, such as the environment, are refused.
- A subcommand that loses data has to be `destroy`, or Labby refuses the file.
- Each subcommand has a list of options it may have. Every other one is refused, `--` and shortened names too.

`docker stop` and `docker restart` count as `change`. **But a container that was started with `--rm` is deleted when it stops, with its anonymous volumes.** Leave such containers out of `list`, or make the tool `destroy`.

## Add it to Labby

### In the web page

Use **Add Server**, then **Add CLI**. It works on Linux, and needs some preparation on the machine:

1. Set `LABBY_CLI_MCP_MANIFEST_ROOT` in Labby's environment to a folder that you trust, with its full path, for example `/var/lib/labby-upstreams`.
2. Make root or Labby's user the owner of the file and of every folder above it. Nobody else may write to them, and they must not have set-ID bits. Labby's user has to be able to read them.
3. Use the real path and no symlinks.

An admin then types the file's full path in Add Server and confirms. This is a path on Labby's machine, not an upload. Labby checks it again each time it connects. It only ever starts itself, as `cli serve --manifest <path>`, without other arguments, environment or passwords.

Keep the guard for started commands on. **Do not add the Labby binary to `extra_stdio_commands` for Add CLI.**

### With a command

Adding it by hand is separate and follows the normal rules for commands. If you allow it there, allow the exact path of the installed `labby` and not only its name:

```bash
labby server add my-cli --command /usr/local/bin/labby \
  --arg cli --arg serve --arg=--manifest --arg /var/lib/labby-upstreams/my-cli/tools.toml
labby server test my-cli --json
labby code search 'my-cli hello'
```

This adds it like [any other local MCP server](../services/UPSTREAM.md#stdio-upstream), with the same rights and the same rules on who sees it. If a command needs other files, allow it to read exactly those. When Code Mode hides the tools of your servers, agents find these through Code Mode too, or at a protected address that offers them.
