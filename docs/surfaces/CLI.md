---
title: "Use the labby command"
created: "2026-07-30"
updated: "2027-01-02"
---

# Use the labby command

`labby` does in a terminal what the web page does in a browser: manage your servers, look for problems and run Labby itself.

[All commands with their options](../generated/cli-help.md) are in one list, made from the program. There is the [same list for programs](../generated/cli-help.json), and a [list of the new names of old commands](../generated/cli-migration.md). The names of services and actions in MCP are a separate thing and can differ from the commands.

## Find a command

A command says what it is about, then what to do, then to which one: `labby RESOURCE ACTION [NAME]`. Command names have no hyphens. Options, such as `--dry-run`, and names you give, such as `linear-notification-worker`, may have them.

```bash
labby --help
labby help --all
labby help server --all
labby help --search oauth
labby help --all --json
labby server auth --help
labby completions bash
```

Help works without a running Labby, without settings and without a sign-in. `help --all` shows every command, and each line shows the whole command. Use `help --json` in a program: it gives the description, usage and options of the command, and `commands` lists what is under it. `docs` and `internal` aren't in the list, because only this repository and Labby itself use them.

## Resource groups

| Group | What you do with it |
| --- | --- |
| `context` | Save the address of a Labby under a name, and choose one. It holds no passwords. |
| `gateway` | See how a running Labby is: its state, sessions, addresses and usage. Load its settings again. |
| `server` | Add, test, import, turn on, turn off and restart MCP servers, and sign in to them. |
| `route` | Give a group of tools an address of its own, with a sign-in. `replace` replaces everything about it. |
| `loadout` | Choose sets of things for agents to use. `set` changes only what you name. |
| `auth` | Sign in to Labby, set up the first owner offline, link an owner, move people to another sign-in, pass on OAuth callbacks, and take back a sign-in that several share. |
| `code` | Search what Code Mode can do, run scripts and change its settings, its page and the hints about servers. |
| `snippet` | Save and run scripts: on the Labby server you chose, or else on this computer. |
| `skill` | Read the skills on this computer, and choose which servers' skills to trust and offer. |
| `doctor` | Find out what is wrong with settings, sign-in, sharing and callbacks. |
| `logs` | Read the log files on this computer, or the service's log in the system. |
| `setup` | Set Labby up, check the setup and repair it. |
| `host` | Install and update the program, and run it as a service. |
| `config` | Look at the settings with the secrets hidden, check them, drop a draft, and set how one server is shared. |
| `state` | With Labby stopped: update the access database, and save, check or restore all data. |
| `serve`, `mcp`, `proxy` | Run Labby, connect an app on this computer, or share one MCP server for a while. |
| `cli` | Linux only: offer [command line tools that you allowed](../guides/CLI_MCP.md) as an MCP server. |
| `help`, `completions` | Find commands, and complete them with Tab. |

Your `labby` may have fewer groups, if it was built with fewer features.

```bash
labby server add docs --url https://example.invalid/mcp
labby server get docs
labby server set docs --url https://new.example.invalid/mcp
labby server test docs
labby server restart docs
labby server auth login docs
labby server auth status docs
labby route list
labby loadout list
labby host service status
labby host update --dry-run
```

Four commands show how things are, and each tells you something else:

- **`server list`**: the servers you set up. One that nothing has tried yet reads `not contacted yet`, and a failed one shows its error. If no Labby answered, the list comes from the settings on this computer and says so (on standard error with `--json`).
- **`server status`**: the details of each connection.
- **`gateway status`**: asks the running Labby. When Labby answers, that doesn't mean that all your servers are well.
- **`host service status`**: the service on this computer. It ends with 0 only when the service is installed and ready. Scripts can read [its JSON fields](../runtime/HOST_GATEWAY.md#system-service).

`server set` and `loadout set` change only what you name. `route replace` replaces everything, but keeps the project as before.

**Signing in to Labby and signing in to a server are 2 things.** `auth login` is for Labby, `server auth login NAME` for a server. Taking back the shared Google sign-in is under `auth provider google revoke` and asks first, because it ends every sign-in that depends on it.

## Choose which Labby a command uses

Commands that talk to a running Labby take `--server URL` or `--context NAME`, but not both. That counts first, then the address in your environment variables, then the context you saved with `--use`.

`--team-id` chooses a Team in place of the one saved in the context. It never gives you more rights. When you name a Labby, the command uses the OAuth sign-in for that one, and never a token from your environment that is meant for another.

```bash
labby context add homelab --server https://example.invalid --use
labby context list
labby context get homelab
labby --context homelab server list
labby context set homelab --team-id personal
labby context clear
labby context remove homelab
labby auth status --server https://example.invalid
labby auth logout --server https://example.invalid
```

- Contexts are saved under `[cli]` in `config.toml`, and the rest of the file stays as it is, comments included.
- The address can't contain a password, a `?` part or a `#` part. Plain HTTP works only for this computer.
- To remove the context you are using, clear it or choose another first. Choosing the same one again changes nothing.
- `auth status` says whether a sign-in is saved here, not whether it still works. `auth logout` removes only that saved sign-in, not your account at Google or elsewhere.

**`config show` hides secrets that it knows:** the values of environment variables and headers of servers and agents, options that hold a secret, passwords in addresses, and known kinds of keys in `command` and `args`, such as a database login. `server get` does the same. It can't know every kind, so **read the output before you share it**.

`config check` looks for mistakes. It fails when something would keep `labby serve` from starting, names the setting and line but not the value, and lists settings that Labby ignores under `warnings`. It doesn't look at environment variables and changes nothing.

`config show`, `config check` and the contexts work without a running Labby. If you name another Labby for something that can only be done on this computer, the command is refused. A saved context never moves such a command elsewhere.

**Snippets are in one place at a time.** If you chose a Labby, by `--server`, `--context`, a saved context or `LABBY_SERVER_URL`, then every `snippet` command works there and never here, `add` and `remove` included. The question before a change, the dry run and the result name that Labby, in JSON as `server`. Without one, they use this computer. `skill` always reads the skills on this computer. For private or shared skills from the library, use an app that is signed in.

**A script runs in one place only.** When `code run` was sent to a Labby and fails, it isn't run again here. If the connection broke, the script may have done something before that. Look at the state and the logs before you run it again.

```bash
labby code search "oauth" --limit 10
labby code catalog status
labby code catalog set --source personal_labby --kind skill --kind command
labby code describe example.tool
labby code run --file ./task.js
labby code run --file - < ./task.js
```

`code catalog set` chooses what Code Mode search looks at, and changes only the lists you give. Repeat `--source` and `--kind` for several. `--clear-sources` and `--clear-kinds` empty a list. It counts from the next search, without a restart. The same settings are on the Settings page under Code Mode search.

What you search for is never run as code. `--file -` reads from a file or another command, and doesn't wait for you to type.

## Questions and times

In a terminal, `labby server add` asks for what you left out, shows the whole command with the secrets hidden, and asks before it adds the server. If you cancel, nothing is added. If you gave everything, it doesn't ask.

With `--no-input` or `--json`, or in a script, nothing is asked. The command then fails and says what is missing.

Write times with a unit: `ms`, `s`, `m` or `h`, in whole numbers, and up to 24 hours unless a command allows less. A restart can wait from 1ms to 5m.

```bash
labby --no-input server add docs --url https://example.invalid/mcp
labby server auth login docs --wait --timeout 2m
labby server restart docs --timeout 30s
```

`server auth login --wait` ends well only when the sign-in is done. With `--json` it gives one result at the end, with `authenticated` and `timed_out`, and a failed exit status when time ran out. If no browser opens, it prints the address. With `--no-browser` it prints the address at once, on standard error.

## Complete names with Tab

Your shell can always complete commands. It can also complete the names of your servers and other things, from a list that you save first. Pressing Tab never uses the network.

```bash
labby --context homelab completions refresh
labby completions zsh --resources
labby --context homelab completions query -- server get doc
labby --context homelab completions clear
```

- The list holds only names and never passwords. It belongs to one Labby, one Team and one sign-in.
- It lasts 15 minutes, with up to 2048 names of each kind and 256 KiB in all. When it is too old, damaged or for someone else, you get only the commands.
- If a part of a refresh fails, that part is empty and no old names stay. The command then ends with an error and says which.
- Names of snippets on this computer stay here. `clear` empties only the list of the Labby you chose.

## Turn servers on and off, and restart them

Name the servers, or use `--all`. Leaving the name out never means all.

```bash
labby server restart alpha beta --timeout 30s
labby server restart --all --dry-run
labby server restart alpha --no-wait
labby server disable alpha beta --dry-run
```

Labby checks the whole list first and refuses unknown or repeated names before it changes anything. Then it does one server after the other, up to 128. `restart --all` takes only the servers that are on.

**A restart waits** until the server is back and connected, for as long as you allow for each. `--no-wait` only says that the restart was accepted. If time runs out or the answer is lost, Labby doesn't send it again, and the restart may still go on. Turning on a server that is on already changes nothing, unless its sign-in changed or it isn't in the state it should be.

You get one result with the number chosen, the number that failed, and a line for each server. If one fails, the exit status says so, and **the others aren't undone**. Look at each line before you try again. The same lines are in the log, with the request ID and the time each took.

## Errors, output and logs

**An error says** what kind it is, which command failed and where, whether something may have changed, and what to do next. Most have a request ID, to find it in the logs. When Labby isn't sure whether something changed, it says so.

**With `--json`**, results go to standard output, and an error is one JSON object on standard error. Commands with several results, such as `server test`, `server import`, a refresh of completion or a restart of several, give what they have on standard output and show a failure by their exit status. `labby mcp` uses standard output only for the app it talks to. What comes after `--` belongs to the other program, its `--json` too.

**`--quiet` and `LABBY_LOG=off` never hide the error itself.** `-v` shows more, and `-vv` shows everything. A log filter that you set yourself still counts.

**If you cut the output off**, as in `labby logs | head`, the command ends quietly, with the status it would have had. A change that it makes is still made. If the output can't be written for another reason, such as a full disk, the command ends with 1. **It may have done its work all the same**, so look before you repeat it.

**A mistake in what you typed changes nothing.** `setup`, `config`, `state`, `auth login` and `auth owner link` check their options, paths and environment variables first, and every command does so for a `LABBY_HOME` that isn't a full path. The error is then `invalid_param`, with `side_effects` `none_expected`, and names what to correct. `internal_error` is for what Labby can't explain by your input. In a script, look at the kind of error and not at the exit status: that is only promised not to be 0.

Logs keep the request ID, the command, the time it took and how it ended. They never keep the options you typed, scripts, input or the raw error.

```bash
labby logs --lines 50
labby logs --level error --query REQUEST_ID --json
labby logs --service gateway --action gateway.mcp.restart --json
labby logs journal --lines 100
labby logs journal --follow
```

`labby logs` reads the log files on this computer and ends. You can filter by level, service, action, file name, text or request ID. `labby logs journal` reads the service's log in the system, and `--follow` keeps showing new lines. It gives plain text, so it refuses `--json`. If one of the two fails, Labby doesn't switch to the other.

**Before something that can't be undone, `labby` asks.** In a script, where it can't ask, `server remove` and `snippet remove` answer `confirmation_required` until you add `-y` or `--yes`. If you say no, you get `cancelled` and nothing has changed.

**A dry run changes nothing.** It shows what would be sent, with the secrets hidden, and says `dry_run: true` and `executed: false`. `server import --dry-run` asks the running Labby, so that you see exactly what the import would choose, and nothing is saved. Not every command has a dry run.

## Move from an older version

Old commands no longer work. They tell you the new one. Before you update, change your scripts, saved commands, completion files and update schedules. Updating Labby doesn't do that for you.

`labby host install` copies the program you are running into `~/.local/bin` and prints `installed -> PATH`, or `{"path":"PATH"}` with `--json`. If that folder isn't on your `PATH`, it says so on standard error.

`labby host update` installs a release on this computer. Automatic updates are now `labby host update auto enable|disable|status`. **If an older version made your update schedule, run `labby host update auto enable` once**, because the new one runs `labby host update --automatic`.

When we test an update from the version before, the test first looks at which commands the installed program has. That is only for the test: no old names are hidden in the program, and a failed change is never tried again under another name.

## How we test it

`crates/labby/tests/cli_contract.rs` tests the names, the help for every command (also with broken settings), the messages for old names, clean JSON, hidden secrets, logs and request IDs. It compares the whole list of commands, adds wrong names to see that the test notices, and checks the files before and after: a dry run or a refused removal changes nothing, and a confirmed one does. It also checks that snippet commands never fall back to this computer.

- `cli_workflows` tests contexts, keeping Labbys, Teams and sign-ins apart, adding a server without questions, hidden secrets and times.
- `cli_completion` tests old and damaged lists, keeping them apart, partial refreshes and the shell scripts.
- `cli_lifecycle` tests restarts, results for each server, and what is in the log.
- The gateway's own tests cover repeated changes, time limits, double restarts, and restarts that finish after nobody waits.

After you change a command, run `cargo run -p labby --features all -- docs generate`, then `docs check`, both from the repository's folder.

## Not in the command line

There are no commands for chats, for browsing registries or marketplaces, or for the old Fleet, Deploy and Agent Artifact Manager. Git history has those. Stash has no commands either: use the web page, an app that is signed in, or the web API.
