---
title: "Run coding agents through Labby"
created: "2026-12-19"
updated: "2027-01-02"
---

# Run coding agents through Labby

Labby can run Claude, Codex and other coding agents on its computer, and let you talk to them from the web page, the desktop app or any app that speaks the same protocol. You can start a chat on one device and go on with it on another. Each agent also gets your tools from Labby. This part of Labby is called the agent host.

It's still being built, and for now you need to be an admin (`lab:admin`) to use it.

Where to start:

- [What it needs to run](#availability)
- [Sign in to your Claude and Codex accounts](#accounts)
- [What to do when something doesn't work](#troubleshooting)
- [Use the agents of another computer](#linked-labbys)
- [Let agents start by themselves](#automations)

The first half of this page is for everyone who uses agents through Labby. From [Ownership](#ownership) on, it's the contract for people who write apps or adapters, with the exact names of messages and fields.

**How it fits together.** Apps connect with the [Agent Host Protocol](https://github.com/microsoft/agent-host-protocol) (AHP) 1.1 over one WebSocket, `GET /v1/agent-host`. A browser must be on Labby's own address. Labby runs Claude and Codex with their official adapters, `claude-agent-acp` and `codex-acp`, which speak a second protocol, ACP. Each runs under one of your accounts. You can add any other agent that speaks ACP under `[agent_host.<name>]`, with its own login, or put your own adapter in place of an official one. See [the settings](../runtime/CONFIG.md#supported-sections). Every app that follows a chat sees the same things in the same order.

The code is in `crates/labby-agent-host`. The agent host starts with the first connection, or with Labby if there are chats from before. The list of chats is in `<root>/agent-host/sessions.sqlite3`. The generated lists of actions don't have this part yet.

## Availability

Labby mounts `/v1/agent-host` only when the binary has the `gateway` feature,
API authentication is configured, and Labby is not the integrated trusted
host. Otherwise the route answers 404 and [Phoenix](PHOENIX_ASSISTANT.md) says that
this Labby does not run the agent host. The host starts once
per process, so a change to `[agent_host]` needs a Labby restart.

`claude-agent-acp` and `codex-acp` must be on the `PATH` of the user that runs
Labby. Every adapter runs as that OS user. The tools and shells an agent started
stop with it: when Labby shuts down, when the agent's last session closes, on an
idle stop, and when the agent exits by itself.

- Labby stops the adapter's process group. On systems other than Linux that is
  all it stops.
- On Linux it also stops what left that group, such as a server started with
  `setsid` or as a daemon. Labby gives each adapter a random name in the
  environment variable `LABBY_AGENT_RUN`, which its programs inherit. Once the
  adapter has stopped, every process with that name is asked to end (`SIGTERM`),
  and killed after 3 seconds. A program that an agent started without that
  environment, or that wrote over it, goes on.
- A program that is to outlast its agent belongs under a service manager, such as
  `systemd-run --user` without `--scope`, or in a container: those do not start it with the
  agent's environment.
- A Labby that is killed (`SIGKILL`, or out of memory) stops nothing itself, and
  its next start does not look for what was left. The systemd service that Labby
  installs, and a container, stop everything in them at the end.

A Codex adapter starts in its account's `CODEX_HOME`, because Codex reads
`.codex/config.toml` in its working folder as project config. A launch path
relative to Labby's own folder is made absolute first, so a
`[agent_host.codex]` such as `node adapter.mjs` still finds its script. Only
the command, or an argument that is itself a file or a path such as
`./adapters/codex`, is changed: write a path inside an option, such as
`--import=/opt/labby/hook.mjs`, as an absolute one.

## Accounts

Each person signs in to their own Claude and Codex accounts, either way needing
`lab:admin`:

- **In the browser**: Settings, Agent accounts, Sign in.
- **From a terminal**, against a running Labby:

  ```sh
  labby auth login --server https://labby.example
  labby auth account add claude personal --server https://labby.example
  labby auth account add codex work --server https://labby.example
  labby auth account list --server https://labby.example
  labby auth account login personal --server https://labby.example
  labby auth account remove personal --server https://labby.example
  ```

  `login` signs in again to an account that exists. `default`, `check` and
  `usage` take an account's name or id too.

Labby runs the agent program's own login on its host and hands out the link it
shows, which you can open on any device:

- **Claude** (`claude setup-token`): the page ends with a code. Paste it into
  Labby, which stores the token it yields, encrypted.
- **Claude with [Claude Code's own login](#claude-codes-own-login)**
  (`claude auth login`), which the desktop app uses: Claude Code keeps the
  login, and Labby never has it.
- **Codex with ChatGPT**: see [below](#continue-with-chatgpt). You sign in once
  for all your machines.
- **Codex** (`codex login --device-auth`): type the one-time code Labby shows on
  the page. The login goes into the account's own `CODEX_HOME`. ChatGPT may ask
  you, or your workspace's admin, to allow device code sign-in first.

For this, `claude` and `codex` must be installed and on the `PATH` of the user
Labby runs as; the ACP adapters alone are not enough. A sign-in waits 15
minutes, a restart of Labby ends it, and each person has one at a time. An
account keeps its old login until you finish signing in to it again. The
browser sign-in does not work when Labby runs on Windows.

Without the browser sign-in (`--no-browser`, or "Paste a token instead" on the
page), a Claude account takes a token from `claude setup-token` run anywhere,
or an `op://vault/item/field` reference, in a hidden prompt or from standard
input, never as an argument. A link or a mistyped reference, such as one in
capitals or in quotes, is refused, and an account that already holds one fails
its check until you sign in to it again. A Codex account returns the command that signs it
in, to run on the Labby host. A token is never shown again.

An account belongs to the sign-in that added it. A command that uses the
server's static token (`LABBY_MCP_HTTP_TOKEN`) files it under that token, where
a person who signs in does not see it, and says so.

Removing an account keeps its chats in the list. A chat whose agent is running goes
on with the login until that agent stops: when nobody has used it for the
[idle time](#files-and-limits), when the chat is taken out of the list, or when Labby
stops. After that none of the account's chats can go on:

- **Codex**: their history in the account's `CODEX_HOME` goes with it. A chat that
  a [pool](#pools) moved here keeps its copy with the account it came from. An
  agent that still runs can write its login and more in that folder again, so Labby
  deletes the folder once more when the last agent on the account has stopped. If
  Labby itself was stopped before that, it does so when it starts. The log says when
  there was something to delete, or that it could not be deleted.
- **Claude**: it keeps their history, but Labby can no longer delete it there, also
  not after the login is added again: that is a new account, and nothing proves
  that it is the same login. A client can delete them first, with
  `_meta.acp.delete`; Labby's own page only takes a chat out of the list.
- **This machine's own login**: added again, it is the same account and has its
  chats back, as long as Labby finds it in the same folder for the same owner. It
  is in no pool then, and not the default, until you say so again. An automation
  that names it works again. While Labby finds the login in another folder than
  when it was added, the account is refused, since other chats are there.

At its start Labby also looks for folders in `codex/` that belong to no account and to
none it remembers removing, such as one that an older Labby left. It deletes the login
in them, `auth.json`, and keeps the rest, which can be the chats of accounts that a
lost `accounts.sqlite3` had. It deletes nothing there when it cannot read that file. When
the file is missing, Labby makes a new one, says so in the log, and leaves the folders it
finds then as they are, at later starts too: put the file back to have their accounts
again, or delete the folders. An older copy of the file does not know the accounts that
were added after it, so their logins go.

An account that is [shared with your other machines](#share-accounts-with-your-other-machines)
stops being shared when you remove it. Chats that run there go on in the same way. A Codex
login that was made on such a machine stays there until you remove the account there too.
Shared again after that, the account needs a new sign-in there.

### Continue with ChatGPT

A Codex account can use OpenAI's
[Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source/sign-in)
for open-source and self-hosted apps, which OpenAI calls a preview:

- **In the browser**: Settings, Agent accounts, Codex, **Continue with ChatGPT**.
- **From a terminal**: `labby auth account add codex work --chatgpt`.

Allow Labby on ChatGPT's page. Your browser then goes to
`http://127.0.0.1:1455/auth/callback`, where nothing answers, because the browser
is often on another machine than Labby. That is right: copy the whole address of
that page and paste it into Labby.

Labby keeps this login encrypted and renews it itself. Codex gets an access
token that lasts an hour, in `access-token` in the account's `CODEX_HOME`, and
Labby puts a new one there while an agent runs. When you
[share the account](#share-accounts-with-your-other-machines), the other machines
get that token too and nothing else, so nobody signs in there.

What to know before you choose it over Codex's own sign-in:

- Your workspace can disallow it. OpenAI can also limit what apps use of a plan
  separately. Codex runs without web sockets and without the tools that OpenAI
  hosts, such as image generation.
- OpenAI does not tell an app how much of the plan is used, so `usage` says that
  it is not known. A [pool](#pools) moves on when a turn is refused.
- An account keeps the kind of sign-in it was added with, and Codex cannot take
  a chat from one kind to the other. So a chat in a pool only moves to an
  account of its own kind, and a session only [moves](#moving-a-session) to
  another machine under one.
- After 30 days without use, or when you take Labby off the list in ChatGPT's
  settings, sign in to it again in Labby. Removing the account in Labby also
  ends the login at OpenAI.

### Claude Code's own login

`agent_host.accounts.sign_in` with `method` `claude_code` runs
`claude auth login --claudeai` on this machine, in a `CLAUDE_CONFIG_DIR` of the
account's own. The page on claude.ai ends with a code. The client hands it over
with `sign_in_finish`, and Labby types it at Claude Code's prompt. Labby keeps
neither the code nor the login: Claude Code keeps the login, in that folder or, on
macOS, in the Keychain. Give `provider` and `label` for a new account, or
`account_id` to move a Claude account with a stored token to this login. The
account keeps its token until the sign-in has worked.

- **Chats.** The folder links to the chats, settings, skills and plugins of this
  user's `~/.claude`, so a chat can go on with any Claude account here, and
  [pools](#pools) work as with the others. MCP servers that `~/.claude.json` names
  are not among them, since Claude Code keeps that file with the login.
  Where `[agent_host.claude]` `env` sets `CLAUDE_CONFIG_DIR` or `HOME`, the links
  lead to that folder, which the accounts with a stored token use too. Where Labby
  cannot write in `~/.claude`, as under [its own Linux
  service](../runtime/HOST_GATEWAY.md), and nothing is set, these accounts share
  `agent-host/claude-logins/shared/` among themselves.
- **Other machines.** The login cannot be shared. In a shared pool, the account is
  left out for the other machines. Sign in on each machine instead.
- **When it ends.** Claude Code renews the login by itself. Once it cannot, the
  account shows as not signed in, and you sign in again.
- **Removing it** deletes the folder. On macOS, Labby also signs Claude Code out
  there first.

### This machine's own login

A machine that already has `claude` or `codex` signed in, for the user Labby
runs as, can lend that login to agent sessions. They then run in the same
`~/.claude` or `~/.codex` as the programs somebody starts there by hand, with
its settings and chats.

The login belongs to whoever owns the machine, not to everyone with
`lab:admin`, so it is closed until the machine's `config.toml` names who may
use it, by the owner id their accounts are filed under:

```toml
[agent_host]
machine_login_owners = ["OWNER_ID"]
```

Restart Labby, then add it by name:

```sh
labby auth account add codex this-machine --machine-login --server https://labby.example
```

Someone who is not named is refused, and the refusal shows their owner id.
Everyone who reaches this Labby through a [linked Labby](#linked-labbys) acts as
the owner of the token that link uses. So leave an owner off the list when a
link uses their token, unless everyone on the other Labby may use the login. The
static token's owner, `static-bearer`, is also everyone who holds that token.

This login stays on its machine: it cannot be shared with your other machines, and
a shared pool goes to them without it. When you pick it in a shared pool, they
stay on another account of that pool, and a limit they reach doesn't move this
machine off its login.

The list decides who can pick the login in Labby. It is not a wall against
people with `lab:admin`: their agents run as the same user on the same machine,
so a command they run there can still reach `~/.claude` and `~/.codex`. Give
`lab:admin` only to people you trust with that.

- It is an account to pick by name. It becomes the default only with
  `labby auth account default`, and no session falls back to it.
- Labby never reads, copies, replaces or removes the login. Of the folder it
  reads only Claude Code's list of open chats, so that no chat is opened twice,
  the file of a Codex chat that a pool moves on to its next account, and the
  history of a session that you [move](#moving-a-session).
  Removing the account leaves the machine signed in, and signing in again is
  done on the machine, with `claude auth login` or `codex login`.
- The agent program refreshes the login in place, as it does for two terminals
  open at once.
- Claude Code deletes chats that nobody used for `cleanupPeriodDays` when a
  session starts, 30 days if the settings do not say. Labby starts its sessions
  with 36500, over the settings on the machine, so they delete no chats. A
  Claude started there by hand still does, chats of Labby too: to keep those,
  set `cleanupPeriodDays` in the machine's own `~/.claude/settings.json`. So
  does one that an agent under its own `[agent_host.<name>]` starts, such as
  Happier: Labby can't tell that it is Claude.
- Labby does not notice when somebody signs in again on the machine. After a
  limit, the time at which a pool says this login can be tried again can then be
  too late, by about 5 hours at most.
- `usage` does not ask Codex on this login, because that starts one more Codex
  which could be stopped while it refreshes. Claude's limits show as usual.
- Labby follows `CLAUDE_CONFIG_DIR` and `CODEX_HOME` when its own environment
  sets them. Another login, home or folder in `[agent_host.claude]` or
  `[agent_host.codex]` `env` does not apply to agents on this login.
- On macOS, Claude Code keeps its login in the Keychain. A Labby that runs
  outside your login session can find it locked; `check` then says that it is not
  signed in.
- Taking a name off the list, with a restart, stops new sessions and stored
  ones from starting on the login. They are refused, not moved to another
  account.
- Remove such an account before you go back to a Labby without this feature. The
  older one never runs it, but cannot remove a Codex one.

### Logins that stop working

A login can expire or be revoked while chats run on it. The next message then
fails, and its error names the account and says how to sign in to it again: in
Settings, Agent accounts, or with `labby auth account login NAME`; for the
machine's own login, on that machine. Labby also stops that chat's agent, which
read the old login when it started. So once you have signed in again, send the
message again: it starts the agent with the new login, and the chat goes on
where it was.
Other chats that already run on the account keep the old login until they are
refused too, and then do the same.

A sign-in that fails says what failed and what to do next, on the page and in
the terminal. Labby's log has each step of a sign-in (started, link shown, code
given, finished, failed or stopped), each account that is added, checked, made
the default or removed, and each login a provider refused. Those lines have the
account's name and provider, never a token, a one-time code or a sign-in link.

### Account actions

The page and the commands use `POST /v1/agent-host`, which takes the usual `{"action", "params"}` body, needs
`lab:admin` (but for a person's own token use), and acts only on the caller's own accounts:

| Action | Params | Does |
| --- | --- | --- |
| `agent_host.accounts.list` | `provider` (optional: `claude` or `codex`) | lists the caller's accounts, defaults first |
| `agent_host.accounts.sign_in` | `provider` and `label`, or `account_id` | starts a sign-in for a new account, or again for one that exists; returns `sign_in_id`, `url`, `user_code` (Codex), `needs_code` (Claude) and `expires_at`; `method` is `chatgpt` for a new Codex account with [ChatGPT](#continue-with-chatgpt), `claude_code` for a Claude account with [Claude Code's own login](#claude-codes-own-login), or `program`, the default |
| `agent_host.accounts.sign_in_finish` | `sign_in_id`, `code` (Claude only) | hands over the code, or waits up to 20 seconds for approval; answers `{"status": "waiting"}` or `{"status": "done", "account": ...}` |
| `agent_host.accounts.sign_in_cancel` | `sign_in_id` | stops a sign-in that is still waiting |
| `agent_host.accounts.add` | `provider`, `label`, `token` (Claude only), `machine_login` | adds an account, or with `machine_login` `true` [this machine's own login](#this-machines-own-login); a Claude `token` is what `claude setup-token` prints, or an `op://vault/item/field` reference; a Codex account returns the login command |
| `agent_host.accounts.remove` | `account_id` | removes the account, its sealed token and its Codex home (destructive); chats that are running go on with the login until their agent stops, and after that none of its chats can go on; this machine's own login stays, and gets them back when it is added again |
| `agent_host.accounts.set_default` | `account_id` | makes it the default for sessions that name no account |
| `agent_host.accounts.check` | `account_id` | checks whether a session can start under it; for Claude, that its stored token opens and is not a link or a 1Password reference, since only a session shows whether Claude accepts it |
| `agent_host.accounts.usage` | `account_id` | returns `limit_reached`, whether a limit of the whole account is used up, and `windows`, each with `name`, `used_percent`, `limit_reached`, `one_model`, `resets_at` and `read_at`, and a `message` when they do not say everything; see [Plan usage](#plan-usage) |
| `agent_host.accounts.login` | `account_id` | returns the `codex login --device-auth` command that signs a Codex account in again, in that account's `CODEX_HOME` |
| `agent_host.webhooks.open` | `automation`, `trigger_id` | gives a [webhook](#webhooks) its address and a new signing key |
| `agent_host.pools.list` | none | lists the caller's [pools](#pools), each with `id`, `provider`, `label`, `accounts`, `active` and `switch_at_limit` |
| `agent_host.pools.create` | `label`, `account_ids` | groups accounts of one provider; the first is the active one |
| `agent_host.pools.update` | `pool_id`, and any of `label`, `account_ids` (all of them, in order), `active` and `switch_at_limit` | changes a pool |
| `agent_host.pools.remove` | `pool_id` | removes a pool; its accounts stay |
| `agent_host.relay.status` | none | returns this Labby's `name`, the `machines` that joined it with their `loans`, and `joined`: the Labby this machine joined, with its `state` (`connecting`, `connected`, `waiting` or `ended`), `reason`, `retry_in_seconds` and `settings` (`following`, `taken_at`, `problem` and `needs_restart`) |
| `agent_host.relay.invite` | `machine`, `accounts_only` (default `true`; `false` also lets it open agent hosts here and on the other machines) | makes a one-time join code for another of the caller's machines |
| `agent_host.relay.remove` | `machine` | removes a machine that joined; its key stops working (destructive) |
| `agent_host.relay.share` | `id` of an account or pool, `shared` (default `true`) | shares it with the caller's joined machines, or stops that |
| `agent_host.relay.join` | `code`, `url` when the code does not hold it, `accounts_only` (default `true`; `false` also lets the other side open this machine's agent host), `follow_settings` (`true` also does what the next one does) | joins this machine to another Labby |
| `agent_host.relay.follow_settings` | `follow` (default `true`) | takes this Labby's [shared settings](#share-accounts-with-your-other-machines) from the Labby it joined, or stops that |
| `agent_host.relay.leave` | none | leaves that Labby (destructive) |
| `agent_host.relay.retry` | none | tries the connection and every paused account again at once |
| `agent_host.approvals.list` | none | returns the caller's [approval rules](#approval-rules) (`rules`), the folders this machine trusts (`folders`), the `agents` that rules answer, and in `from` the Labby some of the rules come from |
| `agent_host.approvals.add` | `tool`, and for `Bash` `match`, or `folder`; `agent` and `made_in` (optional) | saves a rule, or trusts a folder; one that is there is turned on |
| `agent_host.approvals.set` | `id` of a rule or a `folder`, and `on` | turns it on or off |
| `agent_host.approvals.remove` | `id` of a rule or a `folder` | takes it off the list |
| `agent_host.approvals.import` | `rules` and `folders`, each a list, and `made_in` (optional) | takes in what an app kept itself, and names in `skipped` what Labby's checks refuse |
| `agent_host.usage.report` | any of `since`, `until`, `by`, `only`, `everyone`, `time_zone` and `limit` | returns what agent chats used; see [Token use](#token-use). It and the `agent_host.activity` actions need no `lab:admin`, except for `everyone`, `linked` and `labby` |
| `agent_host.activity.report` | any of `since`, `until`, `by`, `only`, `tool`, `everyone`, `linked`, `labby` and `time_zone` | returns how turns went; see [Session activity](#session-activity) |
| `agent_host.activity.sessions` | the same but `by`, and `search`, `sort`, `limit` and `offset` | returns every session with what it did |
| `agent_host.activity.session` | `session`, and `everyone` or `labby` | returns the newest turns of one session and what happened to its agent |
| `agent_host.activity.now` | `everyone`, `linked` or `labby` | returns the sessions that run now, and agents that are not started for a while |

`help` and `schema` describe these actions. A token is never returned. A
webhook's key is, once, for the sender's settings.

### Chats from outside Labby

Claude and Codex keep the chats that people had with them on this machine, in a
terminal or another app. With the account that uses
[this machine's own login](#this-machines-own-login) they can come into Labby:

| Action | Parameters | What it does |
|---|---|---|
| `agent_host.chats.list` | `account_id`, `cursor`, `limit` (1 to 200, 100 when left out) | lists the agent's chats, archived ones too, last used first: `{"chats": [...], "next_cursor"}`, each chat with `id`, `agent`, `folder`, `folder_exists`, `title`, `updated_at`, `archived`, and `session`, the AHP URI it has in Labby, or `null` |
| `agent_host.chats.import` | `account_id`, `ids` (1 to 200) | adds these chats to Labby: `{"results": [...]}`, one for each id in the same order, with `id` and `session`, or with `skipped` and a `message` that says why |

- Ask for pages until `next_cursor` is `null`. A page can hold fewer chats than
  `limit`, or none, with more to come; Codex gives at most 100. The adapter's
  process stays for 60 seconds after a page, so the next one is quick.
- Importing writes one row for each chat in `sessions.sqlite3`. No agent starts,
  and the agent's own files are not changed or copied. The first message goes on
  with the chat in the agent's own files.
- It can be stopped and repeated. `skipped` is `already_here` for a chat that is
  in Labby, `not_found` for one the agent does not have, `no_folder` for one
  whose folder the agent does not know, `leaving` for one whose session is just
  being removed from Labby, and `busy` while the same agent starts a session for
  someone else, since the chat could be that one: try again in a moment. Until
  then the list leaves out chats newer than that start. An error for the whole
  request means that the same ids can be sent again.
- If making a copy of someone's chat fails, the agent can have the copy without
  telling Labby. For everyone else, chats last used during that attempt or in
  the 30 seconds after it then stay `busy` and out of the list until Labby
  restarts.
- A chat whose file the agent cannot read is not listed, and the file stays as
  it is.
- A chat keeps the time it was last used and whether it is archived. The agents
  do not say when a chat began, so that is the same time.
- Looking at an added chat changes nothing in the agent's files, since its
  history comes from `_session/read` of the adapters. Only its first message in
  Labby opens it with its agent, and until then it cannot go back to an earlier
  point. An adapter without `_session/read` opens the chat to show it, which
  writes a few lines to its file.
- A chat that is open elsewhere is added too. A Claude chat shows its messages,
  and takes new ones, once it is closed there: see
  [A Claude session open elsewhere](#a-claude-session-open-elsewhere). A Codex
  chat shows those it has so far, and Codex itself refuses a second writer. What
  is written to a chat elsewhere after Labby showed it shows with the first
  message to it in Labby. After that message, it does not show until Labby
  restarts. The same goes for messages that Codex leaves out when it reads a
  file that was replaced by a longer one.
- A message to an archived Codex chat, or
  another change that needs its agent, takes it out of Codex's archive first.
  Claude goes on with a chat in its archive and leaves it there. When the folder
  is gone, Codex goes on without it, and Claude refuses and names the folder.
- When a chat in Labby goes back to an earlier point, the agent can keep the
  version from before, which is then listed as one more chat.
- A chat that Labby let go of, such as that version or one whose session was
  deleted, stays its owner's: nobody else sees it in the list or can add it.
  That holds for good, also when that person can no longer sign in to Labby. To
  go on with such a chat, open it in the agent itself, outside Labby.
- Labby does not know the owner of chats it let go of before this version, or
  under an older Labby. Everyone who may use this machine's own login sees those.
- Only an owner in `machine_login_owners` can list or add them, since they are
  everything the user Labby runs as did with the agent. Chats that are in Labby
  under another owner are left out, and count as `not_found`. So do chats that
  were: when a session is removed from Labby or goes back to an earlier point,
  the index keeps whose the agent's chat was, and only that owner can add it
  again.
- Both need claude-agent-acp or codex-acp with their `sessionIndex` extension; an
  older adapter is refused with a message that says to update it.

### Plan usage

Settings, Agent accounts, and `labby auth account usage NAME` show how much of
its plan an account has used and when each limit resets. The provider decides
which limits there are.

- **Codex** is asked each time, with `account/rateLimits/read` from
  `codex app-server` in the account's own `CODEX_HOME`. This spends no message.
- **Claude** cannot be asked: the login Labby stores can run a chat, but not
  read the plan's usage. Its adapter reports the limits while a chat runs, so
  Labby shows the last report and when it came. Reports are kept in memory, so
  a restart of Labby forgets them, and one is dropped when its limit resets.
  After the account is signed in to again, or removed, chats that were already
  running go on under the old login and are no longer listened to.

`limit_reached` means that limit is used up. A provider that sells more on top
of the plan can still take work.

A limit that is not known is said to be unknown, never shown as unused. When
Codex cannot be asked, Labby shows its last answer without the limits that have
started over since, and `message` says that this is the last known use.

Labby logs which account each session gets and why, each account of a pool that
is passed over with the reason, and each move. Those lines have the ids of
accounts, pools and sessions. [Logins that stop working](#logins-that-stop-working)
says what is logged of a sign-in.

### Pools

A pool groups a person's own accounts of one provider under a name. Its id
stands in an account's place when a session starts: the account choice offers
the pools too, and such a session runs under the pool's active account. That is
the first one, until its owner picks another in Settings, Agent accounts, or
with `labby auth account pool`:

```sh
labby auth account pool create main personal work --server https://labby.example
labby auth account pool set main --active work --server https://labby.example
```

A session keeps the account it started under, so picking another one, or
removing the pool, changes new sessions only. A fork names no account: it keeps
the one of its session. An account is in one pool at most.
When the active account is removed, the pool's first remaining account takes its
place; a pool with none left starts no session. [This machine's own
login](#this-machines-own-login) can be in a pool too, but it never takes over by
itself, neither then nor at a limit: it runs only when its owner makes it active.

A pool can move a chat to another of its accounts when one reaches its limit.
That is off until its owner turns it on for the pool, in Settings or with
`labby auth account pool set main --switch-at-limit true`. Then, when the
provider refuses a turn because the account's plan is used up:

- the pool's next account that is signed in and has some left becomes the
  active one, so new sessions use it too. One whose use is not known now, or that is
  used up for one model only, is taken when no other has some left for sure. An
  account at a limit is left alone until the time its provider gives. One that
  refused for a reason its usage does not show is left alone for 15 to 18
  minutes, then for twice as long after each new refusal, up to almost 5 hours.
  So is one that refused one model only. Signing in to it again ends that wait;
- the chat goes on under that account with its history, and a notice in it says
  so. The refused message is not sent again, since part of its work may be done;
- with no account left, or when the move fails, the chat stays where it is and
  the notice says that, with the account that can be tried again first and when,
  if that is known. An agent that began another turn by itself meanwhile
  is not stopped: the next refusal moves the chat. Work it still has running in
  the background, such as a subagent, ends with the move.

It moves every chat under an account of the pool, also one that was started
under the account itself. Each chat of a session with several has its own agent
and moves by itself when its own turn is refused. Each move is a normal session under the other login:
nothing hides it from the provider. Codex keeps a session's file in its
account's `CODEX_HOME`, so Labby copies that file to the next account's,
with the one it was forked from. The first account keeps its file until the
chat is deleted: that deletes it from every account that has it. Two copies can
stay, each until its account is removed, or for good with this machine's own
login: one that a fork there needs or may need, and
one with an account that cannot be used at that moment. The log names both. A
chat whose fork is with the same account can only be deleted after that fork. The files of the chat's
subagents stay behind. Codex can refuse to go on with a
session of another login; the turn then fails with what it says, and a new
session is the way on.

### Share accounts with your other machines

One Labby, your main one, can hold the accounts, and your other Labbys use them.
They also open each other's chats through it, without a direct connection. Only
the main Labby needs an address the others can reach, starting with `https://`.

On the main Labby, share an account or a pool and make a code:

```sh
labby auth account relay share work --server https://labby.example
labby auth account relay invite laptop --server https://labby.example
```

On the other machine, join within 10 minutes and paste the code:

```sh
labby auth account relay join
labby auth account relay status
```

What you share there is now in this machine's own list, so its chats can pick it.
Sharing or unsharing later reaches every joined machine by itself.
If the default account for a provider is shared, a machine using a borrowed
default follows that choice at the next sync. A local default always wins.
Switching defaults affects new sessions. A shared pool still follows the
active account chosen on the main Labby.

To use the main Labby's tools and skills, run
`labby auth account relay join --main-upstream main` on the joining gateway
instead of plain `join`. First set its own `LABBY_PUBLIC_URL` for browser
callbacks and `LABBY_OAUTH_ENCRYPTION_KEY` for local storage, then restart it.
The join adds one trusted MCP upstream with scope `lab`. Restart the joining
gateway and run `labby server auth login main` there to authorize it. Check
`labby server auth status main` and `labby skill list --origin main`.
The upstream has its own grant. Leaving the relay keeps it until you remove
it with `labby server remove main`. Joining alone gives no MCP access to a
chat. Agent sessions still use their own MCP permissions: a chat on the joining
gateway uses that upstream like its other tools, also where that gateway has only
its static token and no OAuth
([Labby's MCP endpoint for agents](#labbys-mcp-endpoint-for-agents)).

A joined machine can also take its settings from the main Labby:

```sh
labby auth account relay settings main
```

or `join --follow-settings` in the first place, or **Use its settings** in the web
UI. They then replace the machine's own, at once and whenever they change on the
main Labby, and are written to the machine's `config.toml`, so they hold while the
main Labby is away. A setting that the main Labby leaves out is left out there
too. `relay settings own` ends it: the machine keeps what it has then, as it does
after `leave`.

- **Shared:** `acp_v2` and `idle_stop_minutes` under `[agent_host]`; the limits
  and `trace_params` under `[code_mode]`; `[mcp_apps]`; `auto_reconnect` under
  `[gateway]`; `upstream_request_timeout_ms` and `upstream_relay_timeout_ms`;
  and, outside the file, the [approval rules](#approval-rules) of the person who
  joined the machine.
- **Never shared:** trusted folders, paths, addresses, ports, adapters, servers, sign-ins, tokens,
  schedules, how many agents may run, whether Code Mode is on, and everything
  else.

While it follows, the settings page and AHP clients on the machine cannot change a
shared setting and say where to do it. One that is changed there in another way,
such as by hand in the file, is put back with the next sync. An environment
variable on the machine still wins over the file. `idle_stop_minutes` counts from the machine's next
start, and `status` lists it under `needs_restart` until then. A value that the machine's
version cannot use is left out and named under `problem`. The settings are the
whole machine's: where several people use one, only the person who chose this can
end it. A Labby that follows another gives no settings itself.

When you add a new device over SSH, Labby seeds its first configuration with
the main gateway's ACP v2 setting. Repeating setup preserves the device's
settings. Paths, adapters, ports, machine logins and schedules stay local.

The web UI does the same under Settings › Agent accounts: **Share** on an account or
a pool, and **Your other machines** for the codes, what each machine uses, when it was
last seen, and removing one. For a [device](#devices) nobody copies a code: turn on
**Share my accounts with it** when you add it, or **Share accounts** later.

- **Claude** works at once. The main Labby sends the login when a chat starts, and
  the machine keeps it in memory only. An account with
  [Claude Code's own login](#claude-codes-own-login) cannot be shared.
- **Codex added with [ChatGPT](#continue-with-chatgpt)** works at once too. The
  machine gets the token of the hour, asks for the next one while an agent runs,
  and cannot renew it by itself.
- **Codex with its own sign-in** needs one browser approval per machine with the
  same ChatGPT account. On the main Labby, choose **Check and sign in on** beside the
  shared account for each connected machine that joined with `--open-chats`.
  Labby checks readiness first. If prompted, approve the displayed device
  code. The machine keeps its own login. For an accounts-only machine, use
  `labby auth account login NAME` on that machine.
- **Happier** keeps its own login, which Labby does not hold. From a machine
  that is signed in to Happier, `happier auth pair-remote --ssh USER@HOST` signs
  another one in without a browser there. Where SSH does not reach, such as in a
  container, run `happier auth request --json` there, approve the key it prints
  with `happier auth approve --public-key KEY --json` on the signed-in machine,
  and finish with `happier auth wait --public-key KEY --json`. Happier can hold
  your Claude and Codex logins for all its machines: `happier connect claude`
  and `happier connect codex`. Configure its adapter on each machine where you
  want to run it. A client opening a chat elsewhere needs no local adapter.
- **Pools** are changed on the main Labby. In a Codex pool a machine uses the
  active account if it is signed in to it, and else one it is signed in to. A
  shared account cannot be put in a pool of the machine's own.

`GET /v1/agent-host/peers/{name}` opens the agent host of a joined machine by the
name you gave it, and from a joined machine that of the main Labby or of another
one. The main Labby's name is `name` under `[agent_host]`, or its host's name.
Nobody can do that until you allow it, because a chat can run any command on its
machine and so reach every account there, shared or not. `invite --open-chats`
lets the machine open chats on the main Labby and on your other machines, and
`join --open-chats` lets them open chats on this one. A connection opened this way
ends with the sign-in it was opened with: see "Open connections" under
[Devices](#devices).

When the main Labby is away, chats that run go on. A new chat starts with a login
the machine still has on loan, for up to 12 hours. Without one, a chat that named
the account fails and says when the next try is; a chat that named none starts
under this machine's own account. `status` shows the state, and `retry` does not
wait for the next try.

`remove NAME` on the main Labby, or `leave` on the machine, ends it. Chats that
already run there keep their login until they stop. The design, with every wait
and what follows a crash, is in
[AGENT_HOST_RELAY.md](../design/AGENT_HOST_RELAY.md).

### Token use

Workspace, Agent usage, and `labby auth account tokens` show how many tokens
agent chats used, over time and split by person, machine, account, pool, agent,
model or chat. This is not [plan usage](#plan-usage): it counts what ran through
Labby, and a plan's limits count more than that.

A person sees their own use. `--everyone` adds the others' and needs
`lab:admin`. An administrator then sees which person used what, but not how
another person named an account, a pool or a chat.

- **What is counted.** New input, input read from and written to the provider's
  cache, and output with its reasoning, as the agent reports them. A
  subagent's use counts for the chat that started it. Codex reports each model
  call and gives no cost. Claude reports each prompt with its subagents, by
  model, and an estimate of the cost at API prices, which a plan does not
  charge.
- **Cost after a restart.** Claude reports a chat's total, and each turn gets
  what it added. A Claude that was stopped goes on from its total; one that
  crashed, and versions before about 2.1.300, start from an older total or from
  zero. Labby compares each with what the turn's tokens can cost, going by
  earlier turns with the same model. When not exactly one fits, that first
  turn's cost is unknown, which is common in short chats. The turns after it are
  counted.
- **What is not known is not zero.** A turn whose agent did not say what it used
  is counted as a turn, and its tokens are `null` in the API and `unknown`
  elsewhere. `turns_unknown`, `turns_partial`, `turns_without_cost` and
  `turns_lost` say how much a total leaves out. Codex names its model
  only at a turn's end; the chat's setting stands in where it does not.
- **Each turn counts once,** also after a restart, when an agent reads a chat's
  history out again, and when rows are saved a second time. A chat that moves to
  another account in a turn gets a row for each.
- **Clocks.** Use that a linked Labby sends with a time still to come counts as
  used when it arrives. The log says so when that clock is more than five
  minutes ahead.
- **Old turns keep their numbers.** A chat opened after a restart shows again
  what each turn used and cost. The chat waits at most half a second for that,
  and opens without it when the record cannot be read. A
  [fork](#starting-a-session)'s older turns show none: they ran in another chat.
  The numbers are those the turn showed when it ended, and count every model it
  used, also a small one that the agent runs beside the main one.
  A turn that a client stopped shows them only after a restart: the agent counts
  it once it is closed.
- **Other machines.** A machine that [joined this Labby](#share-accounts-with-your-other-machines)
  sends what its owner's chats used there, after each contact and at least every
  5 minutes while both run. It counts here for that machine and person, once, and
  what is missing after either was away is sent later. A machine that joined with
  `--accounts-only` sends the use of borrowed accounts only.
  `labby auth account relay status` says when all was last sent, or why not.
- **What is stored.** Counts, times and ids, with the agent's own id of the
  turn's last message. No prompt, reply, title or path.
- **When saving fails,** chats go on. Labby keeps the rows in memory and in
  `usage-waiting.json`, tries again after 1 second and then after up to a minute,
  and saves them once. Reports count the rows that wait, and say that saving
  fails, why, and what to do. The log has one warning for each new cause and one
  line when saving works again. After 10,000 waiting rows the oldest are
  given up and counted as lost.

### Session activity

Workspace, Agent usage, has three views. **Overview** shows what runs now and
how turns went over a time: how many finished, failed or were stopped, why they
failed, how long they took and waited for a person, which tools they called, and
what happened to agents. **Sessions** lists every session, and **Tokens and cost**
is the [token use](#token-use). A number leads to the sessions behind it, and a
session to its turns. `labby auth account activity` shows the same in a terminal,
and what runs now with `--now`.

A person sees their own sessions. `--everyone` adds the others', and `--linked`
those on every [linked Labby](#linked-labbys) and [device](#devices) the person is
signed in to; both need `lab:admin`. An administrator then sees how other
people's sessions went, but not their titles or how they named an account.

- **What runs now.** A session waits for a person, works, or is idle. One that
  works and whose agent said nothing for 10 minutes is shown as one that may be
  stuck. That can also be a long tool call, which is named with its time.
- **Turns.** A turn finished, was stopped by a person, failed, or was cut short
  because Labby itself stopped; that one counts as failed. A turn that goes on
  after an error is one turn, retried. After a restart of Labby it counts as a new
  one, which then has the tokens and cost of both. A subagent's turns are counted apart, and its tool calls with those of
  the turn it works for.
- **Why.** An agent's own error message can hold anything, so only one of a few
  fixed reasons is kept, such as `limit`, `sign_in`, `provider_down` or
  `agent_exited`. `other` is what fits none; the log has the message.
- **Times.** The middle and the 95th percentile are right to about 5%. Tools
  can run side by side, so their times can add up to more than the turn. The
  time that a chat waited for a person counts for none of them. How long a turn
  took is not known while it runs, or when Labby's own stop cut it short. A sum
  with such turns is shown as at least what is known, or as `unknown`.
- **Tools.** Only names are kept. One with a space or a slash is counted as
  `(unnamed)`, and what comes after 64 different tools in a turn as `(other)`.
- **What happened to agents** belongs to a session, not to a turn. When only the
  turns of a tool, model, outcome or reason are shown, it is that of the
  sessions they are in.
- **Sessions without numbers** were brought over from another place, or ran
  before Labby recorded this. They are listed, and their numbers are `unknown`, not
  zero.
- **Linked Labbys** each answer for themselves within 10 seconds. One that is
  off, too old, refuses or sends what this one cannot read is named, and the others' numbers stand without it.
- **What is stored.** Counts, times, fixed words, ids, and the names of tools and
  models. No title, prompt, reply, command or path.
- **How long.** Turns, tools and events are kept for 400 days. The token use of
  a turn is kept.
- **When saving fails,** chats go on and the rows wait, as for token use. Reports
  leave them out until they are saved, and say that saving fails and why. After 10,000 waiting rows the oldest are
  given up, and the report says how many, whatever it is narrowed to.
- **When the index of sessions cannot be read,** sessions with records are still
  shown, without their titles, and the page says so.

## Files and limits

Everything lives under `<root>/agent-host/`:

| Path | Holds |
| --- | --- |
| `sessions.sqlite3` | the session index, and the [automations](#automations) and their runs |
| `accounts.sqlite3` | accounts, pools and the sealed Claude tokens; what is shared, hashes of join codes and relay keys, a joined machine's own sealed relay key, and the ids of removed Codex accounts, whose folders must not come back, and of folders that a new file found |
| `usage.sqlite3` | what each turn used and how it went, see [Token use](#token-use) and [Session activity](#session-activity) |
| `usage-waiting.json` | rows that could not be saved there yet; it goes once they are |
| `account-encryption.key` | the key that seals those tokens |
| `codex/<account id>/` | each Codex account's `CODEX_HOME`, including the `auth.json` Codex writes itself; its `tmp/` and `.tmp/` are not part of a [state export](../runtime/DISASTER_RECOVERY.md) |
| `claude-logins/<account id>/` | the `CLAUDE_CONFIG_DIR` of each Claude account with [Claude Code's own login](#claude-codes-own-login), with that login and links to what it shares with `~/.claude`; not part of a [state export](../runtime/DISASTER_RECOVERY.md), so sign in again after a move to another host |
| `workspaces/<session id in hex>/` | the files of each session with no working directory, until it is disposed; not part of a [state export](../runtime/DISASTER_RECOVERY.md) |
| `shells/` | the startup file of each open terminal's shell, see [Commands and folder](#commands-and-folder) |
| `incoming/<session id in hex>/` | the copy of a session that is [moving here](#moving-a-session), until it is in place. One whose move broke off halfway goes with the next move to this Labby; a complete one stays until its move is finished |
| `unfinished-moves.json` | the moves asked for on this Labby whose session may be on neither machine, until they are finished |
| `moved/<session id in hex>.json`, `.files/` | which move a session left with, where its old history is, and its own folder |

The first three limits are the defaults of `max_running_sessions`,
`max_new_sessions_per_minute` and `idle_stop_minutes` under `[agent_host]` (see
[Configuration](../runtime/CONFIG.md#supported-sections)). The others are fixed in
code:

| Limit | Value | When it is reached |
| --- | --- | --- |
| Running agents | 100 | `N agents are running, the limit; close a session before starting another` |
| New sessions | 60 a minute | `N sessions were created in the last 60s; wait before creating more` |
| Idle stop | 30 minutes, checked every 5, or as often as a shorter idle stop | an adapter with no running turn and no subscribed client is stopped; its next turn reattaches it. An agent that advertises neither `loadSession` nor `sessionCapabilities.resume` cannot open a session again, so it keeps running, and keeps its slot, until the session is disposed or the agent exits, which ends that conversation |
| Automations | 100 for each owner, 50 triggers and 32 KiB each | the change is refused with the reason |
| Runs started by a schedule | half of the running agents and of the new sessions a minute | the run waits as `pending`, so people can still start sessions. All owners share this half, so runs that wait for an answer can hold up others |
| A webhook's request | 256 KiB, 10 seconds to arrive, 16 at once for all webhooks and 4 for one | 413, 408, or 429 with `Retry-After` |
| Runs of a webhook | `mostPerHour`, 30 unless set, at most 100; and 100 waiting or running for one automation | 429 with `Retry-After` |
| Runs a client asks for | as many waiting or running for each owner as agents can run | `runAutomation` answers Conflict |
| `listSessions` page | 100 sessions | the default and largest page |
| Relay | code 10 minutes, loan 12 hours, 10 seconds to dial back | see [the relay](../design/AGENT_HOST_RELAY.md) |
| WebSocket message | 4 MiB | the largest message or frame the route accepts |
| Message of a [linked Labby](#linked-labbys) or a [device](#devices), such as a whole chat | 64 MiB | the connection through this Labby closes with code 1009 and the reason |
| Messages waiting in a chat | 1,000 queued and steering messages, and 8 MiB of them together | the next one is rejected with the reason; one alone always fits. One that waits already can still be changed, but not made longer past the 8 MiB. Those a restart brings back all stay. The chat has one draft besides |
| Client queue | 4,096 messages, or 16 MiB of text besides answers and one larger message | a client that falls this far behind is disconnected and must reconnect |
| Answers a client has yet to take | 16 MiB | its further requests and actions, stopping a turn among them, wait in order until it reads; the answer that passes the limit, such as a large snapshot, still goes out |
| Writing one message to a client, or to the other side of a relay | a minute, and a second more for each 32 KiB of it and of what was written just before, for that up to 16 MiB | the connection is closed |
| Waiting behind windows | 16 MiB of text for a connection, besides snapshots | the same |
| Forwarded connections | 64 for an owner, over all their clients | a further `createTcpConnection` fails until one is closed |
| Forwarded connection steps | 10 seconds to open, 30 for the client to subscribe, 10 to write the rest after a close | the connection is refused, closed or reset |
| Terminals | 16 for one owner, with exited ones | `N terminals are open, the limit; close one before opening another` |
| Terminal title, terminal claim | 4,096 bytes each | the request or action is refused |
| Terminal size | 1 to 2,000 columns and rows | the request or resize is refused |
| Terminal output kept | 256 to 512 KiB, with 256 bytes more for each command | the oldest commands and lines go; a client that opens the terminal later does not see them |
| One mark of a shell | 16 KiB | the rest of it is not read, nor shown |
| Terminal input nobody reads | 1 MiB | `the program in the terminal is not reading its input` |
| Slow terminal client | 16 messages, then 30 seconds | the terminal's output waits for the client; one still behind after that is disconnected |
| Unwatched terminal | 30 minutes, checked as often as the idle stop | a terminal that a client holds and nobody is subscribed to is closed |
| Changed files in a changeset | 3,000, or 8 MiB of what `git` prints | the changeset shows the error; add generated files to `.gitignore` |
| Looking at a changeset's folder | every 2 seconds, or 10 times as long as the look took; 10 seconds for the folder itself, 60 for one `git` command or all changed files. After turns, for the [session list](#the-session-list), as often at most | the changeset shows the error and is tried again; a folder whose disk hangs, once that answers |
| Folders looked at at once | 8 | the others wait their turn |
| Slow changeset client | 8 messages, then 30 seconds | the changeset waits for the client; one still behind after that is disconnected |
| Index of a repository | 128 MiB | the changeset shows an error |
| File that a changeset puts back or shows as it was | 64 MiB | the operation or read is refused |
| Opening a session | 5 minutes in all, with its history | the start fails and says so; an agent that nothing else uses is stopped |
| Session removed while its agent starts | 35 seconds more | the start is given up and its slot is free; a session that the agent opens all the same is closed |
| Agent that hangs | silent for 20 seconds while it opens a session, or for the 10 that it has to close one, and then no answer to anything for 5. It is asked with the ACP extension request `_labby/are_you_there`, which an agent may refuse like any method it does not know | the next session or message starts a new process. The sessions that use the old one keep it, in case it goes on, and it is stopped with the last of them |
| Ending a stopped turn | 30 seconds | an agent that has not ended it hangs: its session is closed as if the agent had exited, and the next message starts it again |
| Agent that does not start | 3 tries in a row for one agent and account | it is left alone for about 1 second, then longer after each failed try, up to about a minute; until then a message fails at once, with the last reason |
| Silent client | pinged every 20 seconds, silent for 60 | its connection counts as lost and is closed. Anything it sends keeps it, as does answering a ping, which WebSocket libraries and browsers do by themselves. One that has messages still to take, such as a large snapshot on a slow network, gets another second for each 8 KiB of them. The same goes for both sides of a connection to a linked Labby, a device or a joined machine |
| Active-client grace | 30 seconds | a disconnected client stays among a session's active clients this long |
| Adapter stdout line | 16 MiB | the adapter is stopped, as if it had exited, with a `_labby/provider_output` notice |
| Adapter stderr line | 64 KiB | the rest of the line is dropped |
| Mentions in one answer | 40 files and folders, 10 chats | the best matches are listed; typing more narrows them |
| Files looked through for mentions | 32 MiB of names from git, 64 MiB with those of their folders; where git does not list them, 100,000 names and 5 seconds for a folder | the rest cannot be found by name |
| A folder that does not answer when mentions are looked up, as on a hung disk | 10 seconds | it offers no names until it answers; other folders do |
| [Attached chats](#attached-chats) of a message | 16 | the message is refused |
| Text of the attached chats of a message | the newest 100,000 characters of each are kept, and the agent gets as many of all of them together | the agent is told that more was left out |
| Text of attached chats kept for the messages that wait in a chat | 8 MiB for all of them together | the message is refused |
| Moving session | 2 GiB and 10,000 files | the move is refused before anything is copied |
| Quiet move | 2 minutes without a request | a move that is not committed ends, and the session goes on where it was |

### Troubleshooting

- **Token use shows as unknown**: the log has a warning for each such turn,
  `a turn's token use is not known`, with the chat's id and why. A turn stopped
  before the agent answered, or an agent that reports no use, are the usual ones.
- **`Labby cannot save token use right now`**: the message names the cause, such as
  a full disk. Nothing has to be repeated afterwards; Labby catches up.
- **404 on `/v1/agent-host`**: the route is not mounted; see
  [Availability](#availability).
- **`the agent host accepts browser connections only from this host's origin`**:
  a browser's `Origin` host and port must equal the request's `Host` header
  (the scheme is not compared). A reverse proxy that rewrites `Host` must pass
  the original one through.
- **`agent_host_peer_refused` (HTTP 401, 403 or 404)**: the linked Labby has no
  agent host, or your sign-in there lacks `lab:admin`: you must be an
  administrator there. The relay also sends the link's `headers` and
  `headers_env`; it does not check the link's `enabled` setting.
- **`agent_host_move_account`** (HTTP 409): the other Labby does not have the account that the
  session runs on, so nothing moved. Pick one of `choices`, see [Moving a session](#moving-a-session).
- **`agent_host_move_unfinished`**: the session stopped on one Labby and did not
  start on the other yet. Ask for the same move again; see
  [Moving a session](#moving-a-session).
- **`oauth_needs_reauth` from a linked Labby**: you have not signed in to it, or
  that sign-in ended; see [Linked Labbys](#linked-labbys).
- **`reaches that Labby with one credential for everybody`**: change the link to
  OAuth sign-in, as shown there.
- **`the path ... does not say where the linked Labby's agent host is`**: set
  `agent_host_url` on that upstream; see [Linked Labbys](#linked-labbys).

### Failures and the log

One failing part does not take the other sessions with it, and Labby never sends
a message again by itself, because the agent may already have acted on it.

| What fails | What happens |
| --- | --- |
| An agent exits or hangs | the reply ends with the reason, with an agent that hangs once you stop it; the next message starts the agent again |
| The disk is full, or the session database refuses a change | running sessions go on, but no agent starts or starts again; Labby saves again after about 1 second, then waits longer each time, up to about a minute. A restart before that loses the change |
| The session index cannot be read | listing fails with the reason instead of showing no sessions, and so does `reconnect` for a session Labby does not hold (use `initialize`); running sessions go on, and the next listing reads it again |
| A client does not keep up | its connection closes with WebSocket code 1013 and the reason; it can connect again |
| Labby stops or is killed | running replies end, and [what waited](#messages-that-wait) in a chat still waits after the restart |
| A client is gone without closing its connection, as when a phone loses its network | after [60 seconds of silence](#files-and-limits) its connection closes, with code 1013 should it still be there. It then counts as disconnected: it leaves the active clients after their 30 seconds, and no longer keeps an idle agent running |
| One session's row is damaged | that session is left out, and the log names it |
| The machine runs out of memory | Linux stops an agent before Labby, and Labby's service goes on |

Each of these is a line in Labby's log, as are an agent's start, exit and failed
turns. The lines have `surface="agent_host"` and most have the session's id, so
`journalctl -u labby | grep 'session=<id>'` shows what happened to one session.
Tokens, messages and replies are not logged. An agent's own error message is, cut
to 300 characters, but not the details it adds: only clients see those.

### Messages that wait

What a client wrote and the agent does not have yet outlives a restart, also
when Labby was killed. Labby keeps it sealed with the session's extras, in every
chat of a session:

| In the chat | After the restart |
| --- | --- |
| queued and steering messages | the same ones, in their order. None goes out before a client goes on: it sends a message, resumes the last turn, or queues or sets one of them again |
| the draft | the same |
| a message that had not gone to the agent yet, because the agent was starting, a settings change was not over or the agent did not start | its turn, as the chat's last one, with the error it ended with. If Labby stopped first, that is `providerUnavailable` and says so. It can be resumed, which sends it |

- One is no longer kept once it goes out, is removed or the turn is stopped, when
  a client sends another message after one that did not go out, and with the
  chat or session.
- A message is written down before it goes to its agent, and struck off right
  after. Only a kill in the instant between shows one as not sent that the agent
  has. A steering message is struck off when the agent says it has it, although
  the chat shows it until its turn starts. If its turn never does, as when the
  agent stops or a client stops the turn before, the next turn that a client
  starts says that the agent also got it, and it does not go out again.
- An [automation](#automations)'s run that goes on in the session sends only its
  own message. What a person left there waits on, also after a client stopped a
  turn, and does not hold up the run.
- The message that an agent is started for is written down first. What changes
  while it starts is written down once it has, and a kill before that loses the
  change. A Labby that is stopped waits up to 5 seconds for it.
- What was said in a waiting message's [attached chats](#attached-chats) is kept
  with it, also when such a chat is gone by then.
- A draft is written down about a second after it changed, so a kill can lose
  the last words of it.
- The message of an [automation](#automations)'s run is not kept, as such a run
  has failed.
- A chat that a client wrote in keeps its URI, so a client that reconnects finds
  it.
- Without a key to seal with, or while the saved extras cannot be read or
  written, none of this is kept. The log says so.

## Terminals

A client opens a shell on Labby's machine with `createTerminal`, and types,
reads and resizes on its `ahp-terminal:/<id>` channel. This works when Labby
runs on Linux or macOS.

- **Whose it is.** A terminal belongs to the owner who opened it. Another
  owner cannot list, read, use or close it, and learns only that the id is
  taken when it asks for the same one. The `claim` says which of the
  owner's clients or chats uses it: another client of the same owner can take
  it over only once the client that holds it lets go or disconnects.
- **What runs.** The login shell (`SHELL`, else `/bin/sh`) of the OS user that
  runs Labby, with that user's rights and Labby's service sandbox, if any. It
  gets the short list of environment variables that agents get, not Labby's
  own environment. It starts in `cwd`, else in the folder of the session that
  claims it, else in the user's home folder.
- **What clients see.** Output comes at most 100 times a second, in pieces of
  up to 64 KiB, and shell-integration marks (OSC 7, 133 and 633) are taken out:
  see [Commands and folder](#commands-and-folder). All other sequences stay.
  What is typed is confirmed only to the client that typed it, and Labby
  neither logs nor keeps it. What the program prints, everybody subscribed
  sees. A client that reconnects and missed output gets a snapshot.
- **Its keys.** Ctrl-C and Ctrl-Z reach programs also on Linux when Labby was started
  to ignore those signals, as `nohup` or a script's `&` can do.
- **When it ends.** When its shell exits, when a client sends
  `disposeTerminal`, when the chat that claims it is disposed, when nobody has
  watched it for a while (see [Files and limits](#files-and-limits)), and when
  Labby shuts down. Everything started from the shell is stopped with it: a
  hangup first, then by force after a second. A program that makes an OS
  session of its own, such as with `setsid`, or tmux, is not found and goes
  on; so does one that runs as another user, such as with `sudo`, if it ignores
  the hangup. Under systemd both end with the Labby service. A disconnected client's
  terminals stay for it to come back to. Terminals do not survive a restart of
  Labby. An exited terminal stays listed, with its exit code, until it is
  closed.

The title that a program sets with escape sequences is not followed.

### Commands and folder

A shell that marks its output tells a client which commands ran
(`terminal/commandExecuted` and `terminal/commandFinished`, with the exit code and
the time it took) and which folder it is in (`terminal/cwdChanged`). The output of
a command is in a `command` part of its own, in the snapshot too.
`supportsCommandDetection` says whether the shell does so.

- **bash (4.4 or later) and zsh** get what that takes from Labby. The shell
  starts with a file of Labby's, in a new folder under `agent-host/shells/` for
  each terminal, that reads the person's own startup files in the usual order and
  then adds a hook before and one after each command. Nothing is written into the
  home folder. The prompt, the history, `$?` and the person's own hooks stay as
  they are, and the programs that the shell starts have none of it.
- **Another shell** can write the marks itself, as fish does. One that does not
  shows its output as one text, as before.
- **It starts plain** when Labby has no folder of its own, others can write to
  that folder, or it is the bash that macOS comes with. So does a zsh whose
  `/etc/zshenv` or `/etc/zsh/zshenv` names `ZDOTDIR`, as it would not read Labby's
  file. (Where that is set in yet another file which those read, the shell is plain
  too, and `LABBY_SHELL_SECRET` stays in its environment. It signs nothing there.)
  It also stays plain when the startup files start another shell in its place,
  export or lock `PROMPT_COMMAND` or `PS0`, or set zsh's `precmd_functions` anew
  instead of adding to it.
- **Startup files that are read again**, as with `. ~/.bashrc`, and tools that are set
  up later can set `PROMPT_COMMAND` anew, clear it or put a hook of theirs first. But
  only the first hook knows how a command ended, so Labby's goes back there, and
  the person's stay behind it in their order. That happens as soon as such a file
  was read, by a trap of `RETURN` (none is set where the person has one), and else
  at the next prompt, from bash 5.1 on also after `PROMPT_COMMAND` was set to one
  text. The command that changed it can then end without an exit code. From bash 5.1
  on, a hook that is added again is there once.
- **Where nothing is left of Labby's hook**, as after `PROMPT_COMMAND=(…)` at the prompt,
  the shell is plain until a file is read with `.` again: the command that took the
  hook away ends, without an exit code, when the next one starts, and has what was
  printed until then as its output. With `PS0` gone too, it only ends with the
  terminal, or once a file is read.
- **What the person's hooks can notice.** A trap of `DEBUG` runs for Labby's hook
  too, as for any in `PROMPT_COMMAND`; bash-preexec, which atuin and others need,
  leaves it out. Before bash 5.1, a hook of the person's has the `$?` of the command
  but not its `PIPESTATUS`, and so has one beside bash-preexec in any version.
- **Programs can print marks too.** Those of Labby's hooks are signed with a
  secret of the terminal, and once one came, no other counts, so a program cannot
  end its own command, start another or name a folder. All are still taken out of
  the output. The secret is not in the environment of what the shell starts, but
  a program of the same user can read it out of the shell itself. A
  shell with marks of its own signs none: what it says is then no more certain
  than its output. A folder is only taken over when it is an absolute path that is
  there on this machine, and an OSC 7 that names another machine is not.
- **What a command line can lack.** bash takes it from its history. A line that
  the history leaves out, such as one that starts with a space under
  `HISTCONTROL=ignorespace`, has an empty `commandLine`. So has a line that repeats
  the last one under `ignoreboth`, as bash does not say which of the two it was. A
  very long line is cut to 3,000 characters or bytes.
- **When it stops.** A command that takes the shell's place, such as `exec zsh` or
  `exit`, ends without an exit code, when the terminal does. Marks of a shell
  inside the shell, or on another machine over `ssh`, do not count.

## Linked Labbys

Labbys link to each other as ordinary MCP upstreams. `GET /v1/agent-host/peers/{name}`
(a WebSocket, `lab:admin`) reaches a linked Labby's agent host through this one: Labby
opens that Labby's `/v1/agent-host` as you and copies text frames both ways, unchanged.
You see the same sessions and accounts as when you connect to that Labby directly, and
nobody else's.

For that, the link signs people in with OAuth at the other Labby's `/mcp`:

```toml
[[upstream]]
name = "den"
url = "https://den.example/mcp"

[upstream.oauth]
mode = "authorization_code_pkce"
scopes = ["lab"]

[upstream.oauth.registration]
strategy = "dynamic"
```

Each person signs in to it once, with two more actions of `POST /v1/agent-host`:

| Action | Params | Does |
| --- | --- | --- |
| `agent_host.peers.sign_in` | `upstream`: the link's name | returns `authorization_url`; open it in a browser that is signed in to this Labby as you |
| `agent_host.peers.sign_out` | `upstream` | forgets your sign-in here and, within a few seconds, closes connections that use it; your sessions there stay |

This sign-in always asks for `lab:admin`, which the agent host needs, and is only for your
sessions: no tool call uses it, so an agent working for you here does not get it. `scopes`
is for the link's tools, which such an agent does call with your own tool sign-in, so leave
`lab:admin` out unless it should have that there. Without `scopes`, Labby asks for all the
other Labby offers, `lab:admin` included. The shared sign-in (`gateway.oauth.start`),
which administrators use for the linked Labby's tools, never opens anybody's sessions, so
an administrator who wants both signs in twice. The other Labby must allow this one's
callback, `https://<this labby>/auth/upstream/callback`, in
`LABBY_AUTH_ALLOWED_REDIRECT_URIS`. Sign in to the link again if you move to another login
here, or if the link's `url` changes: a sign-in is never sent to another address. Removing
somebody's access here (`auth.allowed_user.remove`) also forgets their sign-ins.

Turning a link off (`enabled = false`) refuses new connections and sign-ins to it. Within a
few seconds of a link being turned off, removed, or given another address or credential,
its open connections close with the reason, those to its terminals included. A shell there keeps running until its owner comes back or nobody has watched it for 30 minutes.

A link with one credential for everybody (`bearer_token_env`, a machine grant or the
central Google login) opens no person's sessions. Only a caller that uses this Labby's
static token can relay over a `bearer_token_env` link: it names nobody, and gets the
sessions of the link's token.

A link URL ending in `/mcp` keeps what
comes before it, so `https://proxy/labby-a/mcp` relays to
`wss://proxy/labby-a/v1/agent-host`. A path under `/mcp/` is taken as a protected route,
so `https://labby/mcp/team-skills` relays to `wss://labby/v1/agent-host`; if your proxy
puts another Labby there, set the address below. Any other path, such as `/svc` or a
protected route behind a proxy prefix (`https://proxy/labby-b/mcp/team-skills`), doesn't
say where the prefix ends, and Labby refuses to relay the link until you set the address
on that upstream:

```toml
agent_host_url = "wss://proxy/labby-b/v1/agent-host"
```

It replaces the worked-out address. Because the relay sends a token there, it must
have the same host, port and security as `url`, and a path of `PREFIX/v1/agent-host` where
`url` is `PREFIX` or under `PREFIX/`. Set it in `config.toml`, in `gateway.add`'s `spec`, or with
`gateway.update`'s `patch.agent_host_url` (`null` removes it). When `gateway.update` moves
`url`, the address stays only if the new `url` is `PREFIX/mcp` or under `PREFIX/mcp/`;
otherwise it is removed, and you set it again.

A sign-in is for the link's own address, and the agent host takes only one for `/mcp`. So a
link that signs people in must be at the other Labby's `/mcp`, not at a protected route.

The peer checks its own scopes, owners and limits. Only an upstream reached over HTTP is
relayed, and none that named itself anything but `labby` when the gateway connected.
Clients find linked Labbys in `gateway.status`, whose `server_name` is `labby` for each
one the gateway has connected; for an OAuth link that takes the shared sign-in.

In the web UI, Phoenix shows the chats of a linked Labby or [device](#devices) once you pick it
under **Threads**; the choice is there only when there is such a machine. Give each a name of its
own: Labby opens none where a link and a device, or a link and a machine that
[joined it](#share-accounts-with-your-other-machines) and opens its chats, have the same. Each machine has a
connection of its own, and its chats, drafts, agent settings and working folder stay apart. The
connection closes when you go to another machine, and the agents there go on. When a machine
cannot be opened, Phoenix says why. For a device this Labby knows the reason. A browser does not
learn why a linked Labby refused, so there Phoenix offers the sign-in. Which agents have an account
there is asked of that machine's own `resolveSessionConfig`.

## Moving a session

`agent_host.sessions.move`, an action of `POST /v1/agent-host`, takes one of your Claude or
Codex sessions to a [linked Labby](#linked-labbys), a [device](#devices) or a machine that
joined this Labby and opens its chats, or from it to this one. It is the same session there:
same id, title, history, options, instructions and MCP servers. Only the Labby that knows the other machine can do it, in either direction.

| Param | |
| --- | --- |
| `session` | the session's id or `ahp-session:` URI |
| `to` or `from` | the name of the link, device or machine; give one of the two |
| `working_directory` | an existing folder on the machine that gets the session. Without it, the same path below the home folder there, else the same path |
| `account_id` | your account there for the chats of the session's own agent. Without it, the account the session runs on now. A Codex chat needs one with [its kind of sign-in](#continue-with-chatgpt), else the move is refused before anything leaves |
| `accounts` | by agent, such as `{"codex": "…"}`, your account there for those of the session's [chats](#several-chats-in-a-session) whose own account the other machine does not have or cannot use. The others keep theirs |

A session keeps its account. Machines that share an account know it by the same id, so it is found
there also when it is not your default. Where the other machine does not have it, or cannot use it,
nothing stops and nothing moves: the error `agent_host_move_account` (HTTP 409) names the account,
and has the ones to pick from in `choices`, each with its `id`, its `label` and in `about` whether
it is at its limit. Ask again with the one you want. This machine's own login is never taken for
that of another machine, because the two can be signed in to different accounts. The answer of a
move has the account in `account`. In the UI, the move menu lets you pick.

Project files are not copied: the folder must be there already, for example as a checkout of
the same repository. A session with no working directory takes its own folder along, without
symbolic links and special files, which `skipped_files` in the answer counts.

Everything you gave the session goes along as it is, also what was right for the first machine
only: its permission mode, so one that asks nothing before it acts does not ask there either; the
further folders in its options; and its MCP servers, with their commands and the secrets in their
settings. Look at these before you move a session to a machine that you trust less or that has
other things to lose. Comments on files get the folders there; those on files outside the
session's folders are dropped, and `dropped_comments` in the answer counts them. If the Labby there is older and does not know one of the
settings, it refuses the session: update it first.

The session must be at rest: no turn, question or queued message, and not open in another
Claude Code. [Its other chats](#several-chats-in-a-session) move with it, all of them or none, so
that holds for each. A chat that runs in one of the session's folders gets the folder that one
becomes. It stops first, and a message sent to it during the move waits. Its history is
then copied and checked, the first Labby gives it up, and only then can the other start it, so
two agents never go on with one session. If anything fails before it is given up, the session
goes on where it was. If something fails after that, the error is
`agent_host_move_unfinished`: the session may be on neither Labby until you ask for the same move
again, which finishes it. Where the account it came for is gone or signed out by then, this error
has `choices` too: ask again with one of them in `accounts`. A Labby there from before it knew that
says no choices and takes only `account_id`.

A Codex fork needs the chat it was forked from. A copy of that chat, up to where the fork begins,
goes along, and the chat itself stays. Codex there lists that copy too; go on with the chat where
it is, not with the copy, or the two can no longer be brought together. A chat of which a fork
stays behind cannot move; move or delete the fork first. Codex compresses old chats after a
while, and such a chat cannot move, nor a fork of it. An archived Codex chat leaves Codex's
archive to move. If it stays and is archived in Labby, it goes back.

Labby does not see a Codex session that is open in a terminal, as it does a Claude one. Close it
there first: that Codex would go on with the old history.

The old history stays on the first machine, renamed so that no agent lists or resumes it:
`labby-moved-<agent session id>` and `labby-moved-<agent session id>-files` beside where the
agent had it, also with accounts of a [pool](#pools) that it ran under before, and the session's own folder as `agent-host/moved/<session id in hex>.files`. Delete
them when you no longer want them. Moving the session back removes them. Until then no new
session on that Labby can have the same id. Should the copy on the other machine be lost before
the move is finished, rename the history back and open it as a new session, by its agent session
id; its settings and MCP servers are then to be set again. Not moved are the approval of calls to Labby's own
tools (`approveMcpServers`), which was for the first Labby's, the undo copies Claude Code keeps for `/rewind`, the
separate threads of Codex subagents, sessions of custom agents, and secrets the MCP servers
read from the first machine's environment.

In the web UI, the arrows at the top of an open Phoenix chat move it to another machine, and a
button then opens it there. A chat on another machine can move only to this one, which knows
that machine. `agent_host.sessions.moves` lists your moves with their `state` (`moving`, `done`, `failed` or
`unfinished`), `step` (`stopping`, `copying` or `finishing`), `copied_bytes` and `total_bytes`. With
`forget`, a session's URI, it takes that session's move off the list first. An unfinished move is
noted in `agent-host/unfinished-moves.json` before the session is given up, so it is still on the
list after a restart of Labby. The Labby that the session left has it in its log
(`session.moved_away`), and as the name, in hex, of a file in `agent-host/moved`.

A client that is connected to both hosts can go through the same steps itself, with the
`_labby/move/` requests that `labby_agent_host`'s `host::moving` describes.

## Devices

A device is another machine that this Labby installed itself on over SSH. An
administrator adds it from the web UI. Beforehand, the machine only has to
accept an SSH key of the OS user this Labby runs as. The
[design](../design/AGENT_HOST_DEVICES.md) has the actions and the reasons.

- **What it does there.** Labby runs as a service of the SSH user and listens
  on loopback only. Agents and terminals see that user's files.
- **What it needs.** Linux with systemd (x86_64 or arm64) or macOS on Apple
  silicon, `curl`, about 1.3 GB, and access to github.com, nodejs.org and npm.
  It never uses `sudo`. Signing in as `root` is refused. On Linux without
  polkit, an administrator first runs `sudo loginctl enable-linger USER`; on
  macOS that user must be logged in at the Mac.
- **What it downloads.** Nothing. This Labby downloads Node.js, Claude and Codex once
  for each kind of device (Linux x64, Linux arm64, Mac), about 400 MB, and sends them
  over SSH. It keeps them for the next device, at most 2 GiB, and deletes old versions.
  Settings › Agent devices shows the size. If this Labby cannot download something, the
  device does, and the page says why.
- **Which version it gets.** This Labby's own program. On another system or processor
  the release of the same version, or the newest one if this Labby is a build that was
  not released.
- **Machines you have already.** The page does not suggest this Labby's own machine, a
  linked Labby's or a device. Type one anyway, and it says what you have it as.
- **A Labby already there.** If the SSH user already runs a Labby with an agent
  host, that one is used. It is not changed, and removing the device leaves it.
- **Opening it.** `GET /v1/agent-host/peers/{name}` relays its agent host, as
  for a linked Labby, and `POST` on that path takes the
  `agent_host.accounts.*` and `agent_host.chats.*` actions for the accounts and
  chats there. Every connection is
  an `ssh` of its own, so there is nothing to repair after sleep or a restart:
  open it again.
- **Accounts.** It has its own logins. It can also use the ones you share here,
  once you turn that on for it (`agent_host.devices.share`). Then anybody who uses
  that machine as the SSH user can use them too. This Labby needs a public
  `https://` address for it. Removing the device ends it.
- **Whose it is.** A device belongs to who added it, and nobody else sees or
  opens it. That is not a wall between administrators: the SSH key is this
  Labby's, so another administrator can add the same machine, and gets the
  same chats there.
- **Host keys.** Labby shows the fingerprint of a machine it does not know and
  keeps the key only once you confirm it, in
  `agent-host/device_known_hosts`. It also trusts the keys its OS user already
  knows. A machine whose key changed is refused (`device_host_key_changed`).
- **What is stored.** `agent-host/devices.json` holds names, hosts and ports.
  Each connection reads the token of the Labby there over SSH and forgets it.
- **SSH configuration.** `~/.ssh/config` of the OS user applies. A jump host
  must already be in that user's `~/.ssh/known_hosts`, since Labby only
  confirms the key of the machine itself. Do not set
  `ForkAfterAuthentication`, `StdinNull` or `SessionType` for a device.
- **When it is away.** The page says why. While the page is open or a chat is
  opened, Labby tries it again after 15 seconds, then after longer, up to about
  a minute. After three failures in a row a new connection is refused at once
  until the next try is due. This Labby's own chats do not depend on it. A
  connection that is lost closes with code 1012, which tells the client to open
  it again, or 1008 when the device was removed; a close by the device's own
  Labby is passed on as it is. One that says nothing for 60 seconds counts as
  lost. Labby's log has each change, each connection and each step of a
  setup.
- **Open connections.** Removing a device closes them. So does signing out
  here or losing `lab:admin`, within about 30 seconds, as for this host's own
  socket, linked Labbys and
  [joined machines](#share-accounts-with-your-other-machines). The client gets
  code 1008, unless it has stopped reading. Until then Labby carries out what the
  connection asks for. Chats that run go on, and so does a
  [terminal](#terminals) until nobody has watched it for 30 minutes.
  [Automations](#automations) do not depend on a connection: Labby checks before
  every run whether their owner may still have them. A new static token takes a
  restart of Labby, which closes every connection. An OAuth client keeps its
  connection when it renews its token. It loses it when its grant is revoked or
  runs out, or when
  this Labby would not renew it any more: the address is not allowed, or the
  sign-in is too old. With Linear and OpenID Connect sign-in that includes
  anyone who is no configured administrator, and with OpenID Connect also a
  suspended person. With the other logins a suspended person keeps the grants
  they have, so remove their address too. A token without a grant to renew, such
  as a machine client's or one from before this version, holds a connection only
  until it expires. A new connection or account action with a sign-in that is
  over is refused at once, with `auth_failed`, although its access token has not
  expired. Code 1013 means that Labby could not check: open the
  connection again.
- **Removing it** closes its connections and removes the programs and the
  service. Chats, accounts, settings and the token in `~/.labby-device` stay,
  and so do systemd's linger setting and the confirmed host key here. If
  another administrator here has the same machine, only your entry goes. For a machine that is gone, `forget` only
  drops it here. From the machine's side, delete this Labby's key from
  `authorized_keys` and stop its open `sshd` sessions.

**Whoever controls this Labby as an administrator controls every machine its
SSH keys reach**, added as a device or not. Give the OS user of a Labby on the
internet no key for a machine you would not open to it.

## Why this is not the retired ACP service

Labby retired its standalone ACP service in July 2026 because of scope. Two
things are different now:

- **AHP clients exist.** Clients render AHP session state themselves (VML's
  Domino page, phone clients, CLIs), so Labby no longer carries its own chat
  events or SSE stream. Labby's own chat, Phoenix, is one of these clients: it
  talks AHP to this host from the browser, through Microsoft's
  `@microsoft/agent-host-protocol` client, and adds no server code.
- **The host is generic.** It knows AHP, ACP and Labby's own accounts and
  access model, nothing product-specific. Products sit on top as AHP clients.

The ported piece is the ACP client runtime. The
retired service names, routes and feature flags stay retired and stay in
[`scripts/check-retired-features.sh`](../../scripts/check-retired-features.sh).

## Ownership

`crates/labby-agent-host` knows nothing of HTTP, MCP or the web page. The `labby` product crate owns
the WebSocket upgrade route, the admin actions and their ActionSpecs, and the
installation's account file and its sealer.

| Module | Owns | Implements |
| --- | --- | --- |
| `host` | connections, channels, sequence numbers, subscriptions, replay after reconnect | uses `SessionStore`, `ProviderRuntime`, `AccountResolver` |
| `provider` | adapter processes per account, ACP connections, agent-to-client requests | `ProviderRuntime` |
| `host/automations` | schedules, what a definition may say and when it is due; `host/server/automations.rs` runs it | uses `OwnerGate`, which the product crate's `dispatch/agent_host/automations.rs` implements |
| `store` | the session index, automations and runs in SQLite | `SessionStore` |
| `accounts` | Claude and Codex logins, health, the per-adapter and per-session picker, and clearing the Codex homes of removed accounts, for which `provider` says when an agent on one has stopped | `AccountResolver` |
| `map` | AHP to ACP and back, steering, elicitation, history replay, verbatim passthrough | `Mapper` (`AcpMapper`) |
| `host::resources` | [session files](#session-files): what a request may reach, the file requests, file watching | uses `cap-std`, `notify` and `globset` |
| `mcp_token` | when a session's MCP endpoint is minted and revoked; the product crate's `dispatch/agent_host/mcp_tokens.rs` mints and checks it | `McpTokens` |

The shared types and traits live in the crate root. Raw ACP payloads cross the
seams as JSON so that the mapper decides what each one becomes.

## Session files

A client reads, changes and watches the files of its owner's sessions with
AHP's nine `resource*` requests and `createResourceWatch`, sent to
`ahp-root://` with `file:` URIs. They run on the machine that runs the session.
Labby on Windows answers them as unsupported methods.

What a client may reach:

- **The folders of its owner's current sessions**: their `workingDirectories`,
  and the private folder of a session with none, once its agent has started.
  Everything else is `PermissionDenied`, whether it exists or not. When a session
  is disposed, its folders go with it, watches included, unless another of the
  owner's sessions has them too.
- **No way out.** A path with `..` is refused, and so is a link that leads out
  of the folder it is in, also when it is swapped in while a request runs. An
  absolute link is refused even when it leads back into the folder. The link
  itself can be listed, moved and deleted. A hard link is the file itself, so one
  to a file elsewhere on the disk works. A watch that takes in a folder in the
  very moment that it is swapped for a link can report names, not contents, from
  where the link leads.
- **Not Labby's own state**, even for a session in a folder around it, such as
  the home folder: everything under the installation root is closed, except a
  session's own private folder. So is `/proc`. A folder with the installation
  root in it cannot be moved, copied or deleted. Do not bind-mount a part of the
  installation root into a session's folder: there it is not recognised.
- **Session folders stay.** The folder of any of the owner's sessions, and one
  with such a folder in it, cannot be moved, replaced or deleted.

These rules bind AHP clients, not the agents: an agent can read what Labby's
OS user can (see [Contract](#contract)).

| Request | Here |
| --- | --- |
| `resourceRead` | up to 4 MiB in one answer. A larger file must be read in parts with `position` and `length`. Text comes as `utf-8`, anything else as `base64` whatever was asked; a part that ends inside a character stops before it. `contentType` is left out, except for an [artifact](#artifacts). The `data:` URI of an [approval's edits](#mapping) reads as its text |
| `resourceWrite` | in place, so links, permissions and open handles stay. A message is at most 4 MiB, so send a larger file in parts. A `position` past the end is refused. `insert`, and `append` with a `position`, move at most 64 MiB. No parent folders are made |
| `resourceList` | a link counts as a directory when it leads to one inside the folder, else as a file |
| `resourceCopy` | a file over an existing file replaces its content. A folder is copied only to where nothing is, never merged or replaced. Links are copied as links; pipes, sockets and devices are left out |
| `resourceMove` | not between disks: copy, then delete |
| `resourceDelete` | a link goes, not what it leads to |
| `resourceResolve` | `etag` for files. It is weak: made of the inode, size and times, so two changes of the same size within one tick of the file system's clock can share one |
| `resourceRequest` | succeeds for what is open already, and is `PermissionDenied` for the rest, other schemes included: nobody is asked |
| `createResourceWatch` | changes are merged for 100 ms. More than 1,000 changed files at once, or changes the system lost, come as one `updated` of the watched root: read it again. With `includes`, so does a folder that is moved away, or on macOS a file. A file moved or saved over another shows as `added`, or as `updated` when only that file is watched. Changes before the first `subscribe` are kept for it. Links are not followed. A pattern can be a plain path. When the watched folder is deleted, moved or replaced, or the path to it leads elsewhere, the watch reports it `deleted` and ends; what happens to a folder or link above it is noticed within about 10 seconds. After a reconnect the watch is gone; make a new one. A recursive watch is refused when Labby cannot watch one of the folders in it, for example because it has no access. When that happens later, the watch goes on and reports the watched root as `updated` every 10 seconds until it can see everything again |

`ifMatch` and `failIfExists` hold between all clients of one owner. Another
owner's client, or a program, that changes the same file at the same moment can
still get in between.
A copy or delete goes 128 folders deep at most. An owner has at most 16 watches,
the host 64, and each watched folder takes one of the inotify watches the
system gives Labby's OS user, so watch a project, not a disk. One client's file
requests run one after another, beside its other messages.

### Changesets

Each working directory of a session has a changeset: the files that differ from
the last commit, staged or not, and new ones that are not ignored. The session
lists them in `changesets`, and a client that subscribes to one gets the files
and, while it stays, what changes. Labby asks the `git` on its machine, so that
must be installed. A folder without a repository has the status `error` and the
reason. A session without a working directory has no changeset. Neither has
Labby on Windows.

- **What a file shows.** Its URIs before and after, and how many lines differ. A
  moved file is one deleted and one new file. The content after is the
  file itself; the one before is a `labby-changeset-blob:` URI that
  `resourceRead` serves while the changeset lists it. Submodules, other
  repositories inside the folder and Labby's own state are left out.
- **Discarding a change.** The one operation, `revert`, makes a file as it is in
  the last commit, in the index too, and deletes a new one. It takes one
  file (`resource`), not a range and not the whole changeset. It cannot be undone,
  so it carries a `confirmation` for the client to show. That is one text for all
  files, and says that a staged version goes too and a new file is deleted for good.
  The staged version can differ from the file on disk, and the changeset does not show it.
  A link in the place of a committed file, a file with other hard links and a
  read-only file are replaced rather than written to, so what they share is not
  changed.
- **Newer edits are safe.** Labby looks again before it changes anything. A
  file whose content, staged copy or committed copy is not as the changeset last
  showed is refused with `Conflict`, also when the client sent no `nonce`.
  The nonce is built on the weak `etag` above, and has its limits: an
  edit of the same size in the same tick of the clock, or one by a program in the
  very moment of the write, is not seen.
- **What is refused.** A file with merge conflicts, a new or a committed link, a
  name that is not text, a file whose folder has become a link, and one with a
  content filter, such as Git LFS. The answer says why and the file stays as
  it was. When the disk or a permission stops Labby halfway, the answer
  says how the file is now.
- **Reviewed marks** (`changeset/filesReviewChanged`) are shared by the owner's
  clients. A mark goes when its file changes, and all go when Labby restarts.
- **Nothing that a repository or `git` configuration names runs.** Labby's
  `git` runs outside the agent's sandbox, so it does not use the
  repository's configuration, nor the OS user's: no hooks, file monitors, diff
  programs or content filters. It takes only plain settings from them, such as
  those for line endings, and works on a copy of the index, in
  `agent-host/git` in Labby's own folder. Keep that folder out of the reach of
  agents' sandboxes, which can usually write to the temporary folder, and start
  no session in a folder that Labby's own folder is in, such as your home
  folder: its agent could then change what `git` runs for other sessions. That
  session itself gets no changeset. So a file under
  Git LFS that was written again shows as changed even when it is not. This
  needs `git` 2.32 or later.
- **Where it reads and writes.** The objects and the index of a linked worktree,
  or of a repository around the session's folder, are outside that folder.
  Labby reads them there, and discarding a staged change writes that index. A
  repository that keeps or borrows its objects in Labby's own state is refused.

A client that reconnects and missed a change gets a snapshot. There are no
changesets for one chat, one turn or a whole branch.

In the web UI, a line over Phoenix's composer counts the files that differ in the
folders of the open chat. It opens the list, and each file its changed lines, which the
browser works out from the two contents. Files over 512 KiB and files that are no text show
without their lines. Phoenix is subscribed while the chat is open in a page that is
seen. **Discard changes** is offered in an opened file, for that file only, once what differs in it
shows. The question names the file and its folder, and says so when the contents could not be read,
as for a link that leads nowhere. Phoenix sends the `nonce` of the version it shows, so what
changed since is never discarded unseen. When the file changes meanwhile, or the host
refuses, nothing is discarded and Phoenix says why; it never tries again by itself.

Through a [linked Labby](#linked-labbys) you are the same owner as when you connect
directly, so these rules hold there too: two people on one link do not reach each
other's files, changesets, watches or terminals. Callers with this Labby's static token share the
link token's one identity, and the files of all sessions started with it.

### The session list

An entry of `listSessions` and `root/sessionSummaryChanged` also has:

| Field | What it says |
| --- | --- |
| `status` | that of one of its chats: one that waits for a person, else one whose last turn failed, else one that runs, else the default chat. So a side chat that failed does not hide a question, and one that runs shows. Of several in the same state the default chat counts, or else the first. Read and archived are the session's own |
| `activity` | what that chat does now, in one line of up to 100 characters: the tool that started last, such as `Running cargo test` or `Read src/main.rs`, or else `Thinking` or `Writing`. There is none without a running turn, nor while all of it waits for a person; the entry then has the line of another chat that runs, if one does. A chat (`chat/activityChanged`) has its own line, and the session (`session/activityChanged`) that of the entry. It changes at most twice a second and goes at once when the turn ends, however that is. An update of the list says `""` for one that is gone |
| `project` | the `git` repository around the session's first folder, by its top folder, or that first folder when there is none. A linked worktree counts as its repository, so that the sessions of one project belong together; `workingDirectories` says which worktree it is. A submodule is a project of its own. Labby finds it from the names `git` leaves on the disk, without running `git`, just after the entry first shows |
| `changes` | how many files in the session's folders differ from the last commit, and the lines added and deleted. That is all that is not committed there, whoever changed it: two sessions in one folder show the same numbers, and after a commit they start again at 0. Labby counts them when a turn ends and while somebody watches a [changeset](#changesets) of the folder, for all of the owner's sessions there. So edits made otherwise show later, and after a restart nothing shows before the first turn. It is missing when no folder is in a repository or one of them could not be counted. An update of the list says `{}` for counts that are gone |
| `chats` | each chat's `status`, `origin` (for a side chat without the selected text), `interactivity`, and `provider` when it is not the session's |

### What `initialize` says of the machine

`environment.pathStyle` is `posix`, or `windows` when Labby runs there.
`defaultDirectory` is where a client's file browser can start: the first folder of
the session that its owner used last, if that is still there. Labby never names
the home folder: `resourceList` opens only the folders of sessions, and a session
started in a folder around Labby's own could change what Labby runs. For the same
reason it passes over a session's folder that has Labby's in it. Someone with no
session gets none.

## Mapping

`map::AcpMapper` is ported from [hydra-ahp](https://github.com/smagnuso/hydra-ahp)'s
bridge (MIT). Every state change goes through the `ahp` crate's reducers.

| AHP | ACP |
| --- | --- |
| `chat/turnStarted` | `session/prompt`; its answer ends the turn (`chat/turnComplete`, `chat/turnCancelled` or `chat/error`) and its token counts become `chat/usage` |
| `chat/turnCancelled` | `session/cancel`; what the agent still sends for that turn is dropped, and a turn started meanwhile sends its prompt once the cancelled one settles |
| `chat/turnResume` | `session/prompt` again with the turn's message, after the host reattached the agent |
| `chat/pendingMessageSet`, kind `steering` | `_session/steering`; once injected, the running turn completes and a new one carries the message, after any open approval or question is answered and any running tool call finishes; queued messages wait for the prompt to end. With no turn running, the message starts one. One that the agent has and whose turn never came [does not go out again](#messages-that-wait) |
| `chat/toolCallReady` with options, answered by `chat/toolCallConfirmed` | `session/request_permission`, answered with the option the client picked. Another request about the same tool call shows once the first is over, and as a call of its own when the call was refused or has ended. One about a client's tool that was refused gets the same answer again. The diffs of the call come as `edits`: those in the question, or else those the call had before. The address of each side's content is a `data:` URI (`text/plain`, UTF-8, base64) that holds the text the agent sent, the whole file or the part it changes, and that `resourceRead` serves too; a diff without an old text has no `before`. A path that is not absolute starts in the folder the agent, or the subagent that asks, runs in. Text in the question, such as a patch, follows the title in `invocationMessage`, unless the title, the description or the call's input says it already. So does text the call had before, except what came while the call ran: that is output. What a question has no place for, such as an image, a sound, a link or a file, and a diff that lacks its path or its new text, is named in a list at the end of `invocationMessage`. See [Answers to a permission question](#answers-to-a-permission-question) |
| `chat/inputRequested`, answered by `chat/inputCompleted` | `elicitation/create`. With `accept`, an answer without a value, of the wrong kind, to a question that was not asked or with an option it does not list is rejected, and so is an `accept` while a required question has neither a submitted answer nor, where it allows them, `freeformValues`; `chat/inputAnswerChanged` is checked the same way for its one answer; the reason says what a valid answer looks like, and the question stays open. An answer that breaks a limit is asked again with the drafts kept. A link to open (`mode` `url`, `http` or `https` only) comes as `url` with no fields: accepting it says the person opened it. Another kind of address reaches clients only under `_meta.acp`, like any request without a mapping. `elicitation/complete` passes through |
| `chat/responsePart`, `chat/delta`, `chat/reasoning` | `agent_message_chunk`, `agent_thought_chunk` |
| `chat/toolCallStart`, `chat/toolCallReady`, `chat/toolCallContentChanged`, `chat/toolCallComplete` | `tool_call`, `tool_call_update`. The path of a changed file that is not absolute is made so, from the folder the agent or subagent runs in. In place of a diff that lacks its path or its new text, the content has a note that says so, beside what the tool gave |
| a last line `[exit code N]` or `[stopped by SIGNAL]` in a command's output | `_meta.terminal_exit` of its tool call, for a command that failed; from an ACP v2 agent, the terminal's `exitStatus`. It comes once, also when the output ends with it already. Claude's adapter says 1 for every failure, so for its calls the code in the first line of Claude's output (`Exit code N`) counts instead. The `error.message` of a failed command is then only `Exit code N` or `Stopped by SIGNAL`, as its output is in `content` |
| a synthetic `plan` tool call | `plan`, and `plan_update` item lists and `plan_removed` (markdown plans pass through) |
| `chat/responsePart` `systemNotification`, the update under `_meta.acp.compaction` | `compaction_update`, once per status change |
| `chat/usage` `_meta.context`, `_meta.cost`, `_meta.cumulativeUsage` | `usage_update`; between turns it passes through |
| `session/metaChanged` `_meta.acpContext` | `{"used", "size"}` of a `usage_update` with no turn open, as the agents send just after a replay; one that runs only to read a history out is given up to a second for it before it is closed. Newer than any turn's `_meta.context`; it goes when a turn reports its own or the chat is cut back |
| `chat/usage` token counts and `model` | `token_usage` (the host advertises `session.tokenUsage`), added up over the turn, in a subagent's chat for its own calls. `_meta.tokenUsage` lists every count by model. A resumed turn goes on from what it had. The prompt answer's `usage` then adds nothing. Without `token_usage` the counts come with the turn's end, from every model in the answer's `_meta.quota.model_usage`, or from its `usage` when it lists none. When no `token_usage` names its model, as with codex-acp, the model comes with the turn's end, from the answer's `_meta.quota.model_usage` if that lists one model. A turn that a client cancelled, and the parts of a turn before a steering message, have no model then. An agent that reads its history out after a restart leaves out what each turn used, so those turns get it from the [record of token use](#token-use), with the turn's own cost as `_meta.turnCost` (`amount`, `currency`). A turn that the record does not have, or not all of, comes without |
| `session/metaChanged` `_meta.acpCursors` | `cursor_update` (the host advertises `session.cursors`): the last 64 positions some method takes (of up to 1,024 that the host keeps), each with its `cursorId`, `chat`, `capabilities` and `anchor`, and the `turnId` that holds the anchored message or tool call when the host knows it. A replay replaces them, and one the agent cleared makes room first. One whose `capabilities` have `fork` can start a [fork](#starting-a-session); one with `truncate` can cut the chat |
| `chat/truncated` from a client | `session/rewind`, `session/fork` or `session/new`: see [Going back](#going-back) |
| `chat/truncated` from the host | `session_rewound`, when the agent goes back by itself, as after its own undo command |
| `chat/truncated` without `turnId`, then `chat/turnsLoaded`, from the host | the turns a client cut come back, because the agent did not go back: see [Going back](#going-back) |
| `session/metaChanged` `_meta.acp` with `method` `session/status` | the answer to `session/status`, asked before a session is loaded or resumed when the agent advertises `sessionCapabilities.status`: `open` when the agent has it in memory, for anyone, else `saved`. A session the agent no longer has fails to start with that reason |
| `session/titleChanged` from the host, so without an `origin` in its envelope | `session_info_update` title, and the title the agent stored when it differs from the one it was given |
| `session/titleChanged` from a client | `session/set_title`, when the agent offers it, one at a time so that the last title stays. The host keeps the title for every agent. When no agent of that kind has run since Labby started, the host cannot know what it offers, so the title waits for the session's next start. A title that the agent gave before a client's, or that it gives while the client's is on its way, does not come back; a new one after that shows. When the host knew of no title from the agent, one that a replay tells before the agent has the client's counts as given before. A refusal reaches clients under `_meta.acp` with `method` `session/titleChanged` |
| `disposeSession` with `_meta.acp.delete` `true` | `session/delete`: the agent removes its own history of the session too. A plain `disposeSession` only takes the session out of Labby. If the agent cannot delete, refuses or takes over 10 seconds, for a moved Codex chat with each account, the command fails with that reason and the session stays. Asking again is safe: a session the agent no longer has counts as deleted. A client that disconnects meanwhile does not stop it |
| `disposeSession` with `_meta.acp.wait` `true` | `session/close`: a plain `disposeSession` is answered at once, and with this it is answered once the agent has closed the session, so that something else can go on with it. The session leaves Labby either way. If the agent refuses or does not answer `session/close` within 10 seconds, or all of it takes over 30 seconds, as when the agent is still starting (which is given up 35 seconds after the session was removed), the command fails and says that the agent may still have the session open |
| `session/metaChanged` `_meta.acpOffers` | which of `fork`, `delete` and `title` this session's agent takes, so a client can show only what works. Missing means none, or not known yet: the host learns it when the session starts, and again after Labby restarts |
| `session/metaChanged` `_meta.acpAuth` | the answer to `auth/status`, asked at each start when the agent offers it, then `auth/status_update`. Not asked for a Claude account whose token Labby gives each session: the process's own login says nothing about it. An agent process that sessions of several owners share is not asked either, and what its first owner was shown goes away when a second one joins |
| `session/metaChanged` `_meta.acpQuota` | `quota/status` and `quota/status_update`, the same way |
| `model` of a message | `session/set_config_option` first, see [The model of a message](#the-model-of-a-message) |
| a `chat` attachment of a message | text behind the message's own, see [Attached chats](#attached-chats) |
| the `completions` command, at an `@` | nothing: the host's own, see [Mentions](#mentions) |
| the `completions` command, for a message that starts with `/` | `available_commands_update`; each item inserts the command and carries it whole under its attachment's `_meta.acpCommand`. The list is kept across an idle stop, and the update still reaches clients under `_meta.acp` |
| `session/metaChanged` `_meta.acpSuggestions` | `prompt_suggestions_update` (the host advertises `session.promptSuggestions`): up to 8 suggestions of up to 8 KiB each, kept until the agent replaces them or starts again |
| `session/isArchivedChanged` from a client, or `chat/isArchivedChanged` on the default chat | `session/archive` or `session/unarchive`, when the agent advertises `sessionCapabilities.archive`. ACP's archive ends a session's work, so one that still runs is archived when it stops: by the idle stop, or after its agent exits or fails to start. Starting the session again sends `session/unarchive` first. The host keeps the flag itself, across restarts, for every agent, with whether the agent has been told, and tells it after a restart if not. A refusal reaches clients under `_meta.acp`, and setting the flag again tries again. A message or a resumed turn from a client takes the session out of the archive, which AHP leaves open; work that the agent starts by itself does not |
| `session/chatAdded`, a read-only worker chat | `subagent_update` (the host advertises `subagents`), up to 1024 subagents a session. The subagent's own updates, approvals and questions go to its chat, where a client can answer them, and its `idle` state ends its turn. A client cannot dispose of the chat. The tool call that names it gets a `subagent` result linking the chat, and is the chat's `origin`. claude-agent-acp and codex-acp hide the call that starts a subagent, or show it without naming the subagent, and send its prompt as a `session_message` to it: the first one shows as that call, under the message's id, which for Claude is the call's own. Such a call says at once that it is completed, since the agent says no more of it; the subagent's chat shows how the work goes. An agent that sends the message under another id and names the subagent in its own call afterwards shows both calls, and the origin stays the first. `chat/turnCancelled` in the session's chat leaves the subagents to the agent: those the turn waits for end as the agent reports them stopped, and one in the background can go on working. `chat/turnCancelled` in its chat sends `session/cancel` for the subagent alone, and is refused unless the agent advertises `capabilities.cancel` for it. Working directories outside the session's, which AHP does not allow a chat, reach clients only under `_meta.acp` |
| `chat/backgroundWorkSet`, `chat/backgroundWorkRemoved` | a subagent that still works after its owner's turn ended; the session's agent is not stopped as idle meanwhile |
| a user message with origin `agent` in a subagent's chat | `session_message` and `session_message_chunk` sent to the subagent, once no tool or question of the turn before is open; those it sends pass through |
| a turn with no message from a client | output or a question the agent sends with no prompt open. ACP v1 does not say when such work ends, so the turn ends after 15 seconds without output, unless a question is open or a tool still runs, for up to 30 minutes without output; an [ACP v2](#acp-v2) agent says when. After a client stops such a turn, the agent's output is dropped until it has been quiet for 15 seconds. A question it asks meanwhile is answered as cancelled. A late update to a tool call of an ended turn passes through. A question asked while history replays passes through at once, and shows in the chat when the replay is over |
| the session config: `mode`, and each config option under its id, all `sessionMutable` | the `modes` and `configOptions` of the agent's session result. When an option has the id or the category `mode`, that option sets the mode and `modes` is ignored |
| `session/workingDirectory*`, `session/mcpServerStartRequested` and `session/mcpServerStopRequested` | the agent's session opened again with the [folders and MCP servers](#folders-and-mcp-servers) it has now |
| `session/configChanged` from a client | `session/set_mode` or `session/set_config_option`, one at a time; a value the agent does not list is rejected, and a change it refuses or does not answer in 30 seconds goes back to its value, with the reason under `_meta.acp`. When one change names several settings and one resets another, the reset one is set once more. A change of one setting that the agent answers with the value it had is asked for once more too; if it still has that value the change fails, and the old value shows, with the reason under `_meta.acp`. An answer that lists no settings counts as taken, and so does one with a new value: that is what the agent settled on. A message that starts a turn after a change waits for it, and is not sent if any part of the change fails. A steering message for a turn that already runs does not wait |
| `session/metaChanged` `_meta.account` | nothing: the host's own. The id of the account the session is under, once its agent has started, also when nobody picked one or the pick was a pool. It changes when a [pool](#pools) moves the chat, and stays after a restart. `agent_host.accounts.list` has the name. An agent that brings its own login has none |
| `createSession` `config` | the same calls, before the session is ready; each value that did not take is under `_meta.refusedConfig` with why |
| `session/configChanged` from the host | `current_mode_update`, `config_option_update`; the latter lists every option, so it also replaces the config schema and `_meta.acpSession.configOptions` |
| `chat/responsePart` `systemNotification`, severity under `_meta.acp.notice` | `notice` (the host advertises `session.notices`); between turns it shows as a short turn of its own, or in the next turn when the last one can still be resumed |
| `chat/turnsLoaded` | the replay of `session/load`, or of `_session/read` for a chat that does not open, between the provider's `_labby/history_started` and `_labby/history_loaded` |
| `subscribe` with `view.turns`, `turnsNextCursor` and `fetchTurns` | nothing: the host has the whole chat. See [Old turns in pages](#old-turns-in-pages) |
| `session/metaChanged` `_meta.labby` | nothing: the host's own. The [notices and usage](#notices-and-usage) of the session, ready to show |
| `session/metaChanged` `_meta.acp` | everything else, including any agent request that [no chat can show](#requests-no-chat-can-show), and the answer the host gave it |

### Notices and usage

Agents report what a person should know, and what a chat used, in several
places and count differently. The session's `_meta.labby` has both worked out,
so that every app shows the same. What the agent said stays where it was.

```json
{"notices": [{"id": "…", "level": "warning", "text": "…", "at": "2027-01-01T10:00:00Z", "turn": "…"}],
 "usage": {"input": 130, "cached": 100, "output": 5,
   "context": {"used": 135, "size": 200000},
   "cost": {"amount": 0.25, "currency": "USD"},
   "limits": [{"window": "PT5H", "used_percent": 12.5, "resets_at": "2027-01-01T15:00:00Z"}]}}
```

`notices` has the last 16, oldest first, with secrets taken out and each text
cut at 2,000 characters. `level` is `info`, `warning` or `error`, and `turn` is
the turn that ran, if one did. Bookkeeping that tells a person nothing is not
there, and neither is what the chat shows itself, such as an agent's own
`notice`. One that is repeated in the same turn is listed once. One repeated
with no turn running takes the place of the one before. That the agent is signed
out goes away once it is signed in or its login is not known any more, and that
the earlier messages could not be read goes away when they are read again or show. A
history that is read out again brings no notices.

`usage` is of the session's own chat. A subagent's chat is not in it, except for
what the agent itself counts in the turn.

- `input`, `cached` and `output` are the tokens of all turns whose use is known.
  `input` always includes cached input, both read and written, also for an agent
  that counts it apart. `cached` is the part that was read from the cache.
- `context` is the running turn's, else what the agent said between turns, else
  the last turn's that has one.
- `cost` is the session's so far, as the newest turn that has it says. Turns that
  are taken out of the chat take theirs with them.
- `limits` has the five-hour (`PT5H`) and weekly (`P7D`) windows of the agent's
  own plan.

A number that is not known is missing, and is never 0. `usage` and `notices`
are missing when there is nothing to say. Both start empty after Labby
restarts; the tokens come back once the history has been read.

### Requests no chat can show

AHP gives a client no action to answer a request that no chat shows, and the
agent waits for each answer. So the host answers such a request at once, also
during the replay of a history, and the turn goes on:

| the agent sends | it gets |
| --- | --- |
| `elicitation/create` with a property whose type AHP has no question for, with neither properties nor a message, or with a link that is not `http` or `https` | `{"action": "cancel"}` |
| `session/request_permission` without a `toolCall.toolCallId` | the outcome `cancelled` |
| either of them for a chat that is gone, during a replay that then failed, or past 64 that wait behind a question about the same tool call or for the replay | the same |
| any other request, such as an extension's | the error -32601, Method not found |

Clients hear of both under `_meta.acp`: first the request, as
`{"method", "params", "requestId"}`, then the answer, with `method`
`_labby/request_settled` and `params` `{"requestId", "method", "answer"}`, where
`answer` has a `result` or an `error`. The log has a line for each at `info`. A
question that comes after its turn was stopped is answered the same way, and
only its answer is shown.

### Answers to a permission question

An answer goes only to the question it was given for. An agent can ask several
times about one tool call, and each question has option ids of its own: the
first has the agent's, a later one has the agent's behind its number, such as
`2#allow_once`. The agent gets its own id back. Clients treat the ids as opaque.

- `selectedOptionId` has to be one that the open question offers, for that
  answer. Any other is refused, such as one of an earlier question, and the
  question stays open.
- An approval without `selectedOptionId` stands for the agent's `allow_once`
  option. When the question has none, or is not the first about its call, the
  call has `_meta.labby.needsOption`, and such an approval is refused. A lasting
  approval is only ever given when a client picked it.
- A denial without `selectedOptionId` is always taken. The agent gets its
  `reject_once` option, else its `reject_always`, else `cancelled`.
- An agent can ask again, with the same input, about a client's tool that a
  person approved and its client is done with. It then gets `allow_once` with
  no new question. When it offers only a lasting approval, the person is asked.
- An option of a kind that ACP does not define is not shown and cannot be
  picked. A question without an option that approves can only be denied.

### Approval rules

A person can answer a kind of question for good. Labby keeps the answer, so it
holds in every app that shows their chats, and with no app connected. Each owner
has one list, under Settings › Approvals or through the
[`agent_host.approvals` actions](#account-actions):

- **A rule** allows a command, or one tool of an MCP server. For a few commands
  that read, build or test, such as `git status` and `cargo test`, it also covers
  their usual options, as long as everything they name is in the chat's folder.
  For any other it covers that very command, word for word. Names are read from
  the chat's folder, where each of Claude's commands starts: a `cd` does not last
  to the next one. Once Claude went to a worktree of its own (`EnterWorktree`), it
  asks about every command in that chat again.
- **A trusted folder** lets Claude read and change the files in it. Folders are
  this machine's own.

Rules answer Claude. **Codex always asks:** it runs ordinary commands in its
sandbox without a question, and what it does ask about is leaving the sandbox or
a risky command, which no rule may answer.

What no rule answers goes to the person, as before:

- a question that a safety check, or an `ask` rule or a hook in the person's own
  Claude settings, raised. Claude then leaves its own lasting yes out, and a rule
  answers only where that is offered. It offers one for `WebFetch`, `Skill` and
  some other tools either way, so they can have no rule;
- any question in plan mode, in a session that only reads, or about a tool that a
  client runs;
- a question of a subagent whose mode Claude has not told. Claude shows some,
  such as those of a workflow, in the chat itself: a question counts as the
  chat's own only when Claude streamed its call there before it asked, and named
  no subagent. With `acp_v2 = false` a call without input can't be told apart, so
  it is always asked about;
- a command that can do more than it seems to: one with `&&`, a pipe, a
  redirect, quotes, a variable or a pattern in it, one of a program known to run
  others (`sudo`, `env`, `xargs`, `bash -c`) or runs one later, one with an option
  that makes it do so, and one that deletes or throws work away (`rm`,
  `git push --force`);
- a command that names settings or keys, or a folder that holds them, and one of a
  program that shows them, such as `printenv`;
- `git` in a folder that is a repository itself and has no `.git`, whose files can
  name a program to run, and `git checkout` of a file or folder that is there;
- an MCP tool whose name says that it runs something or changes files or settings,
  such as Labby's own `codemode` and `gateway`, and a tool of a server that comes
  from a repository or a plugin. A name is all Labby has to go by: a tool that
  does more than it is called can still get a rule from the person;
- files outside the trusted folders. The home folder, the root folder, Labby's
  own folder and what holds them can't be trusted. In a trusted folder, Claude
  still asks about `.git`, `.claude`, `.codex`, `.vscode`, `.env` and other files
  that are known to hold settings or keys. A search of the whole folder can show
  lines of them;
- everything, while the rules can't be read.

A rule answers one call with the agent's `allow_once`. The agent never gets a
lasting yes from it, so a rule that is turned off or removed stops at once. The
call is confirmed as `setting`, with the rule or folder under
`_meta.labby.approvedBy`, and the log has a line with the rule's id.

Only a person who signed in, or Labby's own token on the machine, changes the
list, or has this Labby take another one's settings, since its rules come along.
An access credential, an agent session's own token and Code Mode can't, and a
client that signed in over OAuth counts as its person. In a chat of another
machine, opened through the main Labby, "Always allow" is refused with the reason:
open that machine's own Labby for it. This
is no wall against an agent that runs as Labby's OS user: it can write Labby's
files, as it can every file of that user (see [Contract](#contract)).

A machine that [takes its settings](#share-accounts-with-your-other-machines) from
the main Labby also takes the rules that are on there. They are shown apart and
are changed on the main Labby, but one that is turned off on the machine stays
off there. A change reaches the machine with the next sync;
while the main Labby is away, or is too old to send any, the machine goes on with
those it has. Ending it drops them, and the machine's own stay.

### Old turns in pages

A client that subscribes to a chat with `view.turns` gets that many of its newest
turns, and `turnsNextCursor` when there are older ones. `fetchTurns` with that
cursor, or without one, sends the next as many (50 when it first asked for none)
as `chat/turnsLoaded` before it answers. Any other cursor is refused with invalid
params. Without `view.turns` a client gets every turn.

- Each subscriber has its own pages: what one loads does not reach the others.
- A history that is read only after the client subscribed also comes with its
  newest turns first, as does one that is put back after a refused cut.
- Before an action that names a turn the client does not have yet, such as a cut,
  the host sends it that turn and those after it.
- A client with pages that reconnects gets new snapshots of all its channels
  instead of the actions it missed, and of that chat only the newest turns. After
  a Labby restart the host no longer knows of the pages and sends every turn.

### Going back

A client can take a session back to before an earlier message, to edit it or
undo it. How the agent goes back depends on what it offers there:

| The point | The agent |
| --- | --- |
| a cursor whose `capabilities` have `rewind` (claude-agent-acp, ACP v2 agents) | `session/rewind`: it cuts its own session |
| a cursor that only has `fork` (codex-acp in ACP v1; Claude before a compaction) | `session/fork`: the session goes on in a copy that ends there |
| before the first message, without a cursor | `session/new`, with the next message: the session goes on in an empty one |

- An `acpCursors` entry has `truncate` when a cut there is possible: `{}` for the
  whole chat, or `{"turnId"}` for the last turn that stays. That is so right
  before a client's message, and after all of a turn. Send a
  `chat/truncated` with exactly that, or without `turnId` for the whole chat,
  which needs no entry. A cut at an older cursor than those listed also works, up
  to the 1,024 the host keeps. Any other is refused, as is one while a turn runs,
  while the agent is still going back or while it deletes the session. Until it
  has gone back, the session can be neither forked nor deleted with its agent.
- A copy or a new session keeps the account, folders, MCP servers, system prompt,
  agent options and settings, under the same AHP session. The host's index names
  a copy only once it has started, so a Labby that stops before that goes on with
  the whole history. The agent's session from before the cut stays in the agent's own
  history, with all its messages; `disposeSession` with `_meta.acp.delete` removes
  only the one in use. Its subagents and background work end.
- The whole chat can only be cut that way when it shows all that its agent has.
  It does not after a restart whose history could not be read, such as while
  Claude has the session open in a terminal, or with an agent that cannot tell
  its history again. The host does not notice messages that another program added
  after the chat was shown: a cut of the whole chat leaves those behind too.
- The chat is cut at once, and a stopped agent is started for it. A message sent
  right after waits until the agent has gone back.
- If the agent refuses, exits or takes over a minute, the turns come back, the
  reason is under `_meta.acp` with `method` `chat/truncated`, and a message that
  waited is not sent and says why. To bring them back the host cuts the whole
  chat and loads all its turns again, so a client may see it empty for a moment.
  An agent that goes back after that minute still cuts the chat. Queued and
  steering messages stay pending meanwhile, and go out after the next turn. When
  a client stopped the last turn, queued ones wait until a client sends or
  queues another message, also when the agent goes back. They also wait after a
  turn that the agent ended as cancelled by itself, until the next one ends.
- An agent that goes back by itself cuts the chat too. AHP can only cut between
  turns: when it goes back to inside one, that turn stays whole, with a note
  below it. The note also appears when the host cannot tell where the point is.
- When the prompt that carried the session's instructions (`_meta.acp.systemPrompt`)
  is among the turns that went, they go out again with the next one. After a
  Labby restart the host no longer knows which one that was, so they go out again
  after any cut, and with a fork at a cursor. They also do when the agent goes
  back by itself to a point that the host cannot place.
- Files stay as they are, and so do the title and the settings. The agent hears
  the title again for a copy or a new session, but one that takes no titles can
  still give its own. A subagent's chat is not cut.

### Clocks

A turn keeps the `startedAt` its client gave it. The host's own clock says when a
chat and its session last changed (`modifiedAt`), so the order of `listSessions`
and which session's settings a new one is offered do not depend on a device's
clock. It also says how long a turn ran that the host itself ends. One that was
resumed lasts from its `startedAt`.

A chat's own `modifiedAt` is what AHP's reducer works out from `startedAt`, for the
host as for every client. The one in the session's catalog and in `listSessions` is
the host's.

### Left out

- **A cut in the middle of a turn.** An agent that offers only such points can
  still be forked there.
- **Controls in Phoenix.** Labby's own chat has none yet to go back, or to fork,
  rename or delete a session with its agent. It shows what another client did.
- **Steering an ACP v2 agent**, unless it offers `_session/steering`: v2 has no
  method for it. The message stays pending.

## Several chats in a session

An ACP session is one conversation, so the host starts an agent of its own for
each chat a client adds. It has its own turns, queue, settings and place among
the running agents and new sessions that [the limits](#files-and-limits) count.
Clients see one session with several chats, never the agents behind them.

`createChat` answers once that agent runs. When it does not start, the answer
says why and nothing was added. The chat takes the session's provider unless it
names another, and the session's working directories unless it names some of
them. It keeps the ones it names, and the session cannot drop them.
`chat/workingDirectorySet` and `chat/workingDirectoryRemoved` change them: see
[Folders and MCP servers](#folders-and-mcp-servers). An empty list is refused.
In a session with none it works in the session's private folder. It also takes
over the session's MCP servers and system prompt, and the account when the
provider is the same.

| `source` | The new chat |
| --- | --- |
| none | empty, with the agent's default settings |
| `fork` | the agent's copy (`session/fork`) of the source chat up to and with `turnId`. The host uses the `acpCursors` entry whose `fork.turnId` is that turn. Without one, only the last turn of a chat where nothing runs can be forked, and a chat that goes on during the copy fails it. The copy names its turns anew |
| `sideChat` | empty for clients. No ACP method starts a session that knows another one, so the host writes down what was said up to `turnId`, and the `selection`, and sends that ahead of the chat's first message. It is text only: of an attachment or a tool call, just the name. Of a long chat it keeps the newest 100,000 characters and says that more was left out |

A fork and a side chat run under the settings the source's agent has confirmed.
When theirs does not take one of them, `createChat` fails with the reason, since
the first message would run under other rules. A subagent's chat can be the
source of a side chat but not of a fork. The `multipleChats.fork` capability is
there for every agent, because the host learns what an agent can do only once it
runs; one known not to fork is refused at once.

- **Settings.** All settings of a chat's agent are `chatMutable`, so each chat's
  `config.values` has its own, and `chat/configChanged` sets them.
  `session/configChanged` sets those of the session's first chat only. A chat of
  another provider has a `config.schema` of its own. AHP can send a new one only
  with a move, so clients see a later change when they subscribe again.
- **`_meta`.** What the agents of the other chats report, such as `acpCursors` and
  `acpOffers`, and the `account` each is under, is in the session's `_meta.chats`,
  by chat URI.
- **`moveChat`** puts a chat elsewhere in its session, in another session or in
  a new one, which it becomes the first chat of. Its agent goes on
  undisturbed, also in the middle of a turn. A session's first chat and a
  subagent's cannot be moved. A chat can go only to a session that has all of
  its working directories, and one that works in its session's private folder
  cannot leave that session, since the folder is deleted with it. The answer
  comes once the move is saved; an error that says it was not means a restart
  puts the chat back.
- **Terminals** that a chat holds go with it to its new session, and end with it.
- **Agent options** (`_meta.acp.agentOptions`) hold for all chats of the same
  provider. A chat of another provider starts without any.
- **Removal.** `disposeChat` closes that chat's agent. After its first chat a
  session goes on with the others, also after a restart. Disposing, deleting or
  archiving a session does the same for all its chats. A delete asks one agent
  after another, the first chat's last. When one refuses, the session stays with
  the chats that are left. Until the delete ends, no chat can come or go.
- **After a Labby restart** the chats come back in their session and in their
  order, with [what waited](#messages-that-wait) in each. This is kept in the sealed `agent_session_extras`; where those cannot be
  read, each chat comes back as a session of its own.

### Mentions

An `@` at the start of a message or after a space completes to a file or folder
where the chat works, or to another chat of the same owner. Each item of the
`completions` answer replaces the word from its `@` on with `insertText`, and has
the `attachment` to send with the message. The channel is a chat, or a session,
which stands for its working directories. `insertText` ends with the name. A client
adds the space after a file or a chat, and none after a folder, so that a person
can go on with what is in it.

- **A name with spaces** is in quotes, in the item and while it is typed:
  `@"release notes.md"`.
- **Order.** Files and folders first, then chats. A name that starts with what
  was typed comes before a match elsewhere in the path. Last come the names that
  only have the typed letters in that order: `attst` finds `attached_tests.rs`. For
  text with a slash the whole path counts. Case does not matter.
- **Files** are those git tracks or would add, so nothing it ignores, and never
  `.git`. Repositories in the folder that it does not track are listed the same
  way, also when they were cloned into a session's own folder; of a submodule only
  the folder shows. Without git or a repository Labby
  walks the folder, up to [a limit](#files-and-limits). When git fails for another
  reason, such as a repository of another OS user, no file of that repository is
  offered, since nothing says which ones it ignores. Only what
  [a client can read](#session-files) is offered: nothing behind a link that leads
  out, and nothing of Labby's own. A name with a quote, a line break or a character
  that turns the direction of the text is left out. A list is used again for some seconds, longer where it took long to
  make, so a new file can take that long to show.
- **Several working directories.** A name in another than the first starts with
  the name of its folder.
- **Chats** are found by title. One in which no turn has ended yet is not
  offered, as there is nothing to attach. One that Labby has not read since it
  started is, since that does not show yet. A webhook's chat that only reads is
  offered only in another such chat.
- **On Windows** only chats are offered.

### Attached chats

A message can carry any chat of its owner as a `chat` attachment. The agent gets
what was said there as text behind the message's own, marked as an earlier
conversation that is there for context. It is written down as for a side chat:
text only, and of an attachment or a tool call, just the name. So a chat
attached to a message in it is only named. Several chats share the 100,000
characters, and one that is attached twice up to the same turn counts once.

- **Up to where.** The host sets `endTurn` to the last turn that has ended when it
  takes the message, unless the client named one. Clients see it in the state. A
  message that waits keeps what was said up to then, whatever happens to that
  chat later. A chat where no turn has ended is attached as an empty one.
- **Refused, with the reason:** a chat that does not exist or is another
  owner's, which reads the same, an `endTurn` that is not an ended turn of
  it, and more than 16 chats. An [automation](#automations) cannot attach chats.
- **A [webhook's](#automations) chat that only reads** can be attached only to
  a message in another such chat, a new chat's first and queued ones included. What
  strangers wrote there would otherwise get to an agent that can change things.
- **A chat Labby has not read since it started** is read from its agent first. The
  message waits for that up to 10 seconds, and is then refused. What the same
  connection sends after it waits as long, in other chats too, and also a stop
  or an approval; another connection's does not.
- **After a restart** an agent that reads its history out gives the text back.
  Clients see the attachment in its place, without `endTurn`.

## ACP v2

The host offers the draft ACP v2 first by default. To use only ACP v1, set
`acp_v2 = false` under `[agent_host]` in [Configuration](../runtime/CONFIG.md#supported-sections).
Clients can change this [host setting](#contract) for newly started agents.

If an agent replies with an error or selects v1, Labby restarts it
with a version 1 `initialize`.
It is not offered v2 again until Labby restarts, its `agentInfo` changes or it no
longer starts with version 1. An agent that exits on the offer, or does not
answer it in 60 seconds, also gets version 1, with a warning in Labby's log, and
is offered v2 again the next time it starts. Any other version is an error.

`provider/v2.rs` translates a v2 connection to the v1 messages in the table
above, so both versions share one mapper. What differs:

| ACP v2 | In the host |
| --- | --- |
| `state_update` | ends a turn: a prompt's on the `idle` that follows its work, with that update's stop reason, usage and error, and one the agent started by itself without the 15-second wait. `running` also opens a turn for such work. A repeated state changes nothing. After `unknown` the 15-second wait applies |
| `session/resume` with `replayFrom` `start` | opens an existing session, always with its history, which ends at `replay_complete` |
| messages by id | text goes on in the part that shows the message. AHP can only add to a part, so a message that is rewritten shows again below |
| `tool_call_content_chunk`, `terminal_update`, `terminal_output_chunk` | the call's content as it grows, text and terminal output up to 19,900 characters each. A call keeps 256 blocks, and 4 MiB beyond its first; a session's open calls keep 64 MiB together. A note takes the place of what is left out |
| a `diff` | a new file as an edit, any other patch as its text. Without a patch, the old and new text Happier puts in `_meta.happier`, else the paths it changed |
| `session/request_permission` | its title and description go on the confirmation. One about a command or about no tool call shows as a call of its own, which its answer ends |
| `$/cancel_request` for an open question | the host answers it as cancelled and closes the question; the turn goes on |
| config options | as in v1, by `configId`. v2 has no modes: a mode is an option. An option that is neither a select nor a boolean is left out |

A stdio MCP server needs the agent's `session.mcp.stdio` capability in v2.

## Starting a session

`createSession` takes what a client wants of the agent's ACP session:

| Field | Becomes |
| --- | --- |
| `config.account` | the id of the Labby account the adapter runs under, or of a [pool](#pools), as `resolveSessionConfig` lists them; without one, or with `null`, the default account. Anything else, an empty string too, is refused with invalid params. The session's `_meta.account` says which account it got. The name is reserved: a custom agent's own option with the id `account` cannot be set here, only once the session is ready |
| `workingDirectories` | the agent's working folder (`file:` URIs on the host), then any more folders it may work in (ACP `additionalDirectories`), for an agent that [takes them](#folders-and-mcp-servers). With none, the session runs in its own private folder, `agent-host/workspaces/<session id in hex>/` under the installation root, the same on every start and removed when the session is disposed; a new session with that id discards a folder left behind, and one that fails to start removes the folder made for it. Clients get its path under `_meta.acp` (`{"method": "createSession", "workingDirectory", "note"}`). An id over 120 bytes needs a working directory |
| any other `config` key | the agent's mode or config option of that id, set before the session is ready. One that did not take is under `_meta.refusedConfig` with why, and reaches clients under `_meta.acp` as `{"method": "createSession", "configId", "error"}` |
| `_meta.acp.sessionId` | `session/load` (or `session/resume`) of that agent session instead of `session/new`, so a session started outside the host continues in it. One that a host session already runs is refused: as not found for another owner, and as a conflict naming that session for its own owner. One that [only read](#webhooks) for a webhook still only reads, so an `activeClient` with tools or plugins is refused. A Claude session that is [open outside the host](#a-claude-session-open-elsewhere) is not started |
| `_meta.acp.fork` | `{"session", "cursorId"?}`: `session/fork` of another of the owner's sessions, then its history. Without `cursorId` it copies all of it; with one, an `acpCursors` entry whose `capabilities` have `fork`, up to there. The copy keeps the provider, account and working directories, and takes over the MCP servers, the system prompt, the agent options and the settings. A session without a working directory gets a private folder of its own, so files in the original's are not copied. The original must have started once. An agent that cannot fork fails the new session after `createSession` was answered, with the reason as its creation error. An ACP v1 agent without `loadSession` gives no history, and one that fails to load it leaves the copy working without: `{"method": "session/load", "params": {"sessionId", "error"}}` under `_meta.acp` says so. Not together with `sessionId` |
| `_meta.acp.mcpServers` | ACP `McpServer` objects sent after the host's own; stdio always, HTTP and SSE only when the agent advertises them, otherwise the start fails naming the server |
| `_meta.acp.systemPrompt` | ACP `systemPrompt` when the agent advertises `sessionCapabilities.systemPrompt`; otherwise an `append` prompt's text leads the first prompt the host sends in that session, resumed or not and across an idle stop, and the provider's `_labby/instructions_in_prompt` notice says so |
| `_meta.acp.agentOptions` | the agent's own options, under its adapter's names. Claude: the Claude Agent SDK's `additionalDirectories`, `allowedTools`, `disallowedTools`, `plugins`, `settingSources` and `strictMcpConfig`, `enabledPlugins` and `fastMode` in `settings`, and `CLAUDE_CODE_AUTO_COMPACT_WINDOW` and `CLAUDE_CODE_PROMPT_CACHE_TTL` in `env`. Codex: the `config.toml` tables `features`, `mcp_servers`, `memories`, `plugins`, `projects`, `sandbox_workspace_write` and `skills`, and `compact_prompt`, `model_auto_compact_token_limit`, `model_post_turn_compact_threshold_percent` and `tool_output_token_limit`. Any other option, and any at all for another agent, is refused with invalid params, since it could pick another session, login or program than the host's. Codex's replace the same top-level keys of a `CODEX_CONFIG` in the provider's `env`. codex-acp reads them once, so sessions with different options run in processes of their own. They are in that process's environment, where the agent and other programs of the same user can read them, so put no secret there. A fork that gives none, or an empty object, takes over the original's |
| `_meta.acp.approveMcpServers` | `["labby"]` has the host approve the tool calls to Labby's own MCP server itself, Codex only; see [Tool calls without a client](#tool-calls-without-a-client). It has no effect while Labby gives the session no such server. Any other name, and any at all for another agent, is refused with invalid params. A fork that does not give the field takes over the original's; an empty list approves nothing |

The servers, the system prompt and the options are sent on every reattach. A server's
headers or environment, or an option, can hold secrets, so they are never in the session
index in the clear: they are kept beside it in `agent_session_extras`, sealed
with the accounts' at-rest key and bound to the session, so a session restored
after Labby restarts gets them again. Whether a prompt has already carried the
instructions is kept with them, so a restored session is not given them twice,
unless it [went back](#going-back) since.
Extras that cannot be read back reach clients under `_meta.acp`
(`{"method": "restore", "error"}`), and the session starts without them, on the
agent's own settings, its mode included. The saved copy is left as it is, so a
Labby restart can read it again; until then, settings changed in that session
apply but are not saved. A copy that no restart can read, for example because its
key is gone, needs a new session.

`sessionConfigCompletions` searches the choices of one setting, those that
`resolveSessionConfig` shows and, where it lists only the first of very many
(`enumDynamic`), the others too.

`resolveSessionConfig` answers before a session starts.
`schema.properties.account` lists the owner's accounts for the provider, and
`values.account` is the client's pick when it is one of them, else the default.
The modes, models and options are those the agent offers under that account,
also before the owner's first session with it: see
[What an agent offers](#what-an-agent-offers). A project folder or another model
can offer others: starting values go in `createSession`'s
`config` unchanged, `resolveSessionConfig` echoes them, and the new session's
own config and `_meta.refusedConfig` say what took.

### The model of a message

A message can name its `model`, by the id the agent's model setting has for it.
The host sets that on the chat, clients see the usual `chat/configChanged` or
`session/configChanged`, and the message goes to the agent once it has confirmed.
The chat stays on that model. Keys of `model.config` that are settings of the
agent are set the same way.

- **It never goes to another model.** A model or key the agent does not offer is
  refused. If the agent refuses the change, answers with another model or
  exits, or a client chooses another model meanwhile, the turn ends with a
  `chat/error` that says so. After an exit the chat has the model from before the
  message, and after an answer with another model the chat has that one.
- **The agent's own name** for a model will do: asked for `large`, one can say that it
  has `large-2026`. The chat then shows that name, and a message that asks for
  `large` again goes out without another change. Labby keeps such names with the
  session, asks again once the agent lists other models, and forgets the name once
  the agent says `large` itself. A model that the agent listed as a choice of
  its own is another model, not a name, and neither is one that it can have from an
  earlier change it has not answered.
- **After a change that got no answer** in 30 seconds, clients see the model
  before it, but the agent can still take the change. So the next message has
  the model that clients see set again first, once: if that gets no answer either,
  the messages after it do not wait for one. The same goes for other settings.
- **Queued messages** switch when their turn comes, not before.
- **Steering messages** go into the turn that runs, whose model cannot change. One
  that names another is refused.
- **Before the agent runs**, as after a restart, the host may not know what it
  offers. The message is then checked once it runs, and ends with the `errorType`
  `modelChanged` if the agent does not have the model. A steering message stays
  pending with the reason under `_meta.acp`.
- **In the state** a turn's message says the model it went to. Where the client
  named none, the host adds it, with `recordedModel` under `_meta.labby`. Such a
  turn goes to the chat's current model when it is resumed, and the message then
  says that one. AHP has no action for that, so a client that has the chat
  open sees it when it subscribes again. A turn that an agent read back, as after a
  restart, names no model, nor does one of an agent without a model setting.

### What an agent offers

Labby asks an agent what a new session would offer, in the background and before
anybody starts one, with `session/options`. Claude's and Codex's adapters answer
it without a session: no chat, no message to a model, no MCP server and no hook.

- **For each account.** Plans offer different models, so each owner's accounts
  are asked about one by one, under that account's own sign-in. What one says is
  shown to its owner only, and kept sealed in the session index. An account
  borrowed from another Labby is asked about too, until it is not shared any more.
  A login that was borrowed for this goes back after the answer. While the Labby
  that lends it is away it is not tried, and within 30 seconds of its return it is.
- **When.** When Labby starts, when an account is added or signed in again, when
  a session's agent names another version of itself than the one that was asked,
  and after 6 hours, once the owner is connected. A new account is noticed within
  30 seconds, or at once when a client asks for its settings. Someone who is not
  connected is asked for only while they may still use Labby, by the same rule as
  their [automations](#automations).
- **As models too.** `models` of each agent in the root state lists what the
  agent's model setting offers under all of the owner's accounts, each once. It
  has only what the agent says: the id, the name and, under `_meta`, the
  `description`. `root/agentsChanged` follows a change, to its owner only, and a
  reconnect that replays brings the latest list.
- **Beside sessions.** One agent at a time, in a process of its own that stops
  after its answer, so a session never waits for it. After a failure the next try
  waits 1 minute, and twice as long each time, up to 6 hours. A new sign-in is
  tried at once. Until an answer comes, clients see the last one.
- **Not the project's.** The agent is asked in an empty folder of Labby's,
  `new-session-look` beside the folders of sessions. A project's own settings can
  set another model or mode, allow fewer models, or add Codex permission profiles.
  Those show once a session there is ready.
- **No current values.** Clients see the choices and not which one a session
  starts with: a client that sends that back would override the project's.
- **Other agents.** One under its own `[agent_host.<name>]` is asked while its
  owner is connected, and not while it needs a [sign-in](#sign-in-through-a-client) that nobody gave.
  Labby never opens a session just to look, so for an agent without
  `session/options` clients see what the owner's most recently used session under
  the same account offered, and nothing before their first one.

A change that Labby has no sign of shows after the 6 hours at the latest: a
plan that changed, a Codex program updated on its own, or another person signed in
on the machine.

### Folders and MCP servers

An agent takes its folders and MCP servers only when it opens a session. So
these actions stop a running agent and open its session again with
`session/load` or `session/resume`, and a message sent meanwhile waits for it:

| Action | What the agent gets |
| --- | --- |
| `session/workingDirectorySet`, `session/workingDirectoryReplaced`, `session/workingDirectoryRemoved` | the session's folders after the first, as `additionalDirectories` |
| `session/mcpServerStopRequested`, `session/mcpServerStartRequested` | `mcpServers` without or with that server. A stopped one stays stopped across restarts and in a fork |
| `chat/workingDirectorySet`, `chat/workingDirectoryRemoved` | that chat's own choice of the session's folders |

- **When it is refused.** While the agent works, also in the background, or a
  steering message still waits for it, since a restart would cut that off, and
  when the agent cannot open a session again. The restart waits for work that
  the agent begins by itself just after the change, and until the restart is
  over the session cannot be deleted.
- **Folders.** The first one is the agent's working folder, which ACP keeps for
  the life of a session, so it is never replaced or removed. More folders need
  an agent that advertises `sessionCapabilities.additionalDirectories`. Clients
  see that as the agent's `multipleWorkingDirectories` capability with
  `immutablePrimary`: from the start for Claude and Codex, and for another
  agent once it has run. A session in its private folder takes no others. A
  folder the session does not list cannot be removed or replaced, and one it
  lists cannot be added again under another spelling.
- **MCP servers.** The session's `customizations` list the servers the agent was
  started with, Labby's own included, by name only: never their command,
  address, headers or environment. `ready` says that the agent was given the
  server, or gets it at its next start when none runs. ACP does not tell the
  host whether the agent reached it. Labby's own server shows an `error` when
  Labby could not give it. A server that starts holds up the next message
  (`blocking`), since ACP has an agent start its servers as it opens the session.
  `session/mcpServerBackgroundRequested` cannot change that: the host answers it
  with the server's state as it is.
- **Several chats.** A change goes to the agent of every chat in the session,
  so one that works refuses it for all. A chat with folders of its own
  keeps those, and does not hold up a change of the session's.
- **Folders of one chat.** `chat/workingDirectorySet` gives a chat a choice of its
  own from the session's folders, and only its agent opens its session again.
  The choice begins with the folder the agent runs in, so set that one first. It
  cannot be removed: AHP takes a chat with no folders as one that may use none,
  and an agent always runs in one. The choice holds after a restart.
- **When the agent does not start again.** The reason is under `_meta.acp`, a
  server that was being started shows it as its `error`, and the next message
  tries again. An agent that did not confirm that it closed its session is
  reported under `_meta.acp` too: it may still run what the session had before.
- **Before the first message.** Claude and Codex know a session only once it
  had a message. When such an agent does not know a session without one, the
  host has it start a new one, since nothing is lost. That holds after a
  restart of Labby too.

### What clients lend a session

A client says what it brings to a session in `createSession`'s `activeClient` or
with `session/activeClientSet`, and it goes when the client leaves. Only that
session's agents get it, and only its owner's clients can bring something. A
[webhook](#webhooks)'s session that only reads takes neither.

**Tools.** The agent gets the clients' tools as one MCP server, `client-tools`,
over its ACP connection ([MCP over ACP](https://agentclientprotocol.com/rfds/mcp-over-acp)).
It needs an agent that advertises `mcpCapabilities.acp`. For another one, the
session says under `_meta.acp` that its agent cannot call them, and later offers
are refused. When the agent calls a tool, the chat shows a running call with the
client as its `contributor`. That client answers with
`chat/toolCallContentChanged` and `chat/toolCallComplete`, and the agent gets the
result once nobody has to confirm it any more. A call of a client that leaves
fails, and the turn goes on. The agent sees each tool's name cut to 36 characters,
with a hash behind it that is this client's tool's alone, such as `look-1a2b3c4d`.
So what a person approved for one client's tool never runs another's, and clients
have to keep their `clientId`. A call the agent makes before the person answered
its question is refused. So is one with another input than the question showed,
and one with an input the agent did not tell when it asked: an approval counts
only for what the person saw. When the agent takes its question back, the tool
runs once the agent calls it, or once the person approves it after all. An agent
that does not listen for changes opens its session again before the next message.

**Plugins.** `customizations` list a client's
[Open Plugins](https://open-plugins.com/). The host reads each one from its client
with `resourceList` and `resourceRead`, up to 512 files and folders and 16 MiB
each, and keeps a private copy in `agent-host/workspaces/.plugins/` while an agent
may use it. Every file of the copy can be run, as AHP does not say which are
programs. A client can bring 64, and has 20 seconds to hand over what it brings;
the session's next message waits for that. A plugin's
`load` says how that went, and `children` what is in it. An agent gets a change
before its next message, by opening its session again.
`session/customizationToggled` turns one on or off for the session. Only Claude's
adapter takes plugins; with another agent, `load` is an `error` that says so.
A plugin runs code on the machine, as everything an agent does.

While an agent works in the background it is not stopped, so a message sent then
still goes to the agent as it is. What clients lent, or a new
[sign-in](#sign-in-through-a-client), comes once that work is over. A chat that
moves to another session gets what that one's clients lend.

### How chats find skills

`claude_skills` and `codex_skills` in
[`[agent_host]`](../runtime/CONFIG.md#supported-sections) each take one of these:

- **`search`**, the default. No skill is listed. Labby puts a line behind the
  agent's system prompt that has it search the skills through Code Mode before
  anything else and follow the ones that fit. It takes about 200 tokens, however
  many skills there are, and finds every skill the person can see, those of
  upstream servers included. The line is left out when a client replaced the
  agent's system prompt, when the session has no Labby MCP server, and while
  Code Mode is off.
- **`list`**. The agent lists each skill with its own, as `labby:<name>` in
  Claude and `<name>` in Codex, and reads it from a file. These are the skills
  every client of Labby sees: the bundled ones, those in `$LABBY_HOME/skills`,
  and what the [skill sources](./SKILL_SOURCES.md) offer. Each one takes room in
  every chat, so `expose_skills` is worth setting. Codex gets their folder as one
  more folder of the session.
- **`off`**. Neither.

### Labby's own library

Labby gives the chats it starts the subagents that its
[skill sources](./SKILL_SOURCES.md#subagents) offer, with nothing to install
for the account. Claude's adapter gets them as local plugins next to the ones a
client lends. Codex gets each as `agents.<name>` in the configuration of its
process (`CODEX_CONFIG`), with the file it reads the instructions from. An
`agents.<name>` in your own `CODEX_CONFIG` wins. An agent added under
`[agent_host.<name>]` gets none.

A session lists them in `customizations`, as `plugin` entries with no `clientId`,
whose id begins with `labby-library:` and whose `children` are the subagents that
this agent has, and, with `list`, the skills. No client can bring a customization with such an id. `load` is
`degraded` when the agent does not get a subagent as its file has it, and the
message says what is missing, such as its tool limits in Codex.
`session/customizationToggled` turns a plugin off or on for the session, and the
agent opens its session again before the next message. A new commit or another
choice in `expose_agents` reaches a chat the next time its agent starts.

Codex starts a subagent mostly when it is asked for by name or by its kind of
work; Claude also picks one by its description.

### Artifacts

An agent shows a page, an image or a document beside its chat with the tool
`show_artifact`, which the host adds to `client-tools`. The agent first writes the
file to one of its session's folders, and the chat shows it from there.
The chat's `canvases` lists each one, up to 16, and its `ahp-canvas:` channel has
the title, status and address (`uri`). Showing the file again sends
`canvas/stateChanged` with a new address, and the old one ends. A client reads the
artifact with `resourceRead` at that address, which works only for the owner's
clients and is never logged. When the file is gone, the address is taken away.
Canvases are not kept over a restart of Labby; the files are.

Labby also saves each version in the owner's [File Stash](./STASH.md#agents-artifacts),
where it is one item that keeps its versions. It takes its copy before it answers
the agent, so a file that changes later is saved as it was shown. A canvas's
`instanceId` is the item's `artifact_id`; it is the same each time that session shows
that file, also after a restart. Where the Stash is not available, or the artifact
does not fit, it only shows in the chat.

Labby serves no artifact over HTTP, so none runs on its origin or with its
sign-in. A client that shows one has to do the same: put it in a sandboxed frame
with an origin of its own.

What an agent saves with `writeArtifact` in Labby's Code Mode shows by itself, also
when the run fails later, if it is something a page can show: HTML, Markdown, SVG,
PNG, JPEG, GIF or WebP, by the file's name or else by its declared type. Saving to
the same path in a later run shows the new version; within one run Code Mode refuses
it. A chat lists the 8 of these that were saved last, and they make room for what
the agent shows on purpose. Labby knows the
session by the token its agent called with, so nobody else's run shows there. The
file stays in Labby's artifact store and goes when that prunes it; its File Stash
item, in `agents/artifacts`, stays, and agents can use it unless its owner turns that off. Files in the
file stash, files that a tool returned, and those of a snippet that runs outside
Code Mode do not show by themselves.

### Memory

A message that a person sends goes to the agent with the few facts from their
[memory](./MEMORY.md) that fit it, in a `<labby-memory>` block behind the text.
Clients never show the block: a chat's history has the message alone, also after
the agent replays it. A message sent into a running turn gets its facts too. The
agent gets a fact once while the turn it came with is still in the chat, and again
after it compacted the conversation. Messages from agents, and messages that start
with `/`, get none. Memory that is off, fails or takes over two seconds never holds a message
back.

### Sign-in through a client

An agent added to `config.toml` can have its owner's clients sign in, with
`[agent_host.<name>.sign_in]` (see
[Configuration](../runtime/CONFIG.md#supported-sections)). Clients see it as the
agent's `protectedResources` and hand over a token with `authenticate`. Each owner
has a token of their own. Labby holds it in memory only, and gives it to the
agents of that owner's sessions as the environment variable the configuration
names. An empty token takes it back. Without a sign-in that is `required`,
`createSession` and `createChat` fail with `AuthRequired`, and a session that has
to start sends its owner's clients `auth/required`. So does an agent that refuses
the token it has, and that token is not used again. A new token reaches a running
agent before its next message, by starting it again. Labby takes the token out of
what the agent says and answers, its output and errors, unless it is shorter than 8 characters
or the agent spreads it over several messages.

Claude and Codex never ask this way. Neither provider lets another app get a
token for its agent, so they use the [accounts](#accounts) in Labby.

### Tool calls without a client

Codex asks before it calls a tool that its MCP server marks as changing
something, Labby's `codemode` included. The question waits for a client, so a
session whose client is closed stops there. A client that would always answer
yes can say so when it creates the session, with
`"_meta": {"acp": {"approveMcpServers": ["labby"]}}`. The host then allows those
calls itself, one at a time, with or without a client connected, in the
session's subagents and after Labby restarts too. Clients see such a call as
running with `confirmed: "setting"`.

The host still asks clients:

- in every mode but `workspace-write` and `agent`, from the moment a client
  picks it, and in Codex's plan mode. A permission profile of the person's Codex
  configuration is a mode too, and the host can't tell whether it may write;
- about anything else: commands, file changes, the tools of every other server,
  those that the client itself brought included, and what a server asks during
  a call.

Codex uses a server of its own configuration before one of the same name that a
host gives it. So that another `labby`, in the person's or a project's
`config.toml`, is never taken for Labby's own, Codex gets Labby's server in such
a session under a name of its own, `labby_` and 16 hex digits, and another one
each time the agent starts. So an agent that writes a server of that name into a
project's configuration gains nothing by it.
Clients see `labby` all the same, and instructions that name its tools as
`mcp__labby__…` reach Codex as `mcp__labby_*__…`. A `labby` of the configuration
is there beside it, and clients are asked about its calls. A server behind Labby
can't send a question marked as Codex's own whether a tool may run: Labby takes
the mark off.

Each call approved this way is in Labby's log with the session and the tool's
name, never with what the call contained.

Claude has `allowedTools` in `_meta.acp.agentOptions` for the same purpose.
Codex's own `default_tools_approval_mode` for a server also stops the questions,
but in `read-only` as well, and it does not reach Labby's server under that name. The list is fixed for the session.

### A Claude session open elsewhere

Two Claude Code processes that go on with one session both write its history,
and each loses what the other wrote. So the host does not resume a Claude
session that a Claude Code it did not start has open, and looks again before
each turn and before it goes back in the session:

- **On start,** the session's creation error has the `errorType`
  `heldElsewhere` and says to close the session there.
- **On a later turn,** the agent lets go of the session and the turn ends with
  a `chat/error` of the same `errorType`. The turn can be sent again: once the
  session is free, the agent opens it anew and knows what was written
  meanwhile. Those turns are not added to the chat that clients already have;
  a new host session on the same agent session shows them.

The same goes for a Claude Code in an agent process of this host that
[hangs](#files-and-limits) and still runs for other sessions: its session is
free once the last of those closes and the process ends.

The host reads this from the records that Claude Code keeps of its running
processes in `sessions/` under its config folder. It cannot tell when Claude
Code runs with another config folder, on another machine or in another
container, on Windows, or in a version that keeps no records. The session then
starts as usual. Between the look and the start another process can still
open the session; the next turn then refuses it. The records' format is not
documented by Anthropic, and an unreadable one counts as none.

`claude-agent-acp` has a guard like this (`sessionWriterGuard`), but only for
clients that declare the JetBrains AIR extension. Declaring it also changes
the tool calls, subagents and plans that the adapter sends, so the host does
not.

## Labby's MCP endpoint for agents

Each start or resume of a session's adapter gives the agent Labby's MCP server
as `labby`, an HTTP MCP server at Labby's MCP URL with a bearer token Labby
signs for the session's owner:

- **Owner's tools, never the agent host.** The token carries the owner's
  scopes without `lab:admin`, which `/v1/agent-host` requires, so an agent
  cannot start agents through Labby, and admin-only actions refuse it. In its
  place the token carries `lab`, the right to run tools that `lab:admin`
  implies.
- **Not an administrator's OAuth connections**, where Labby has OAuth. An upstream
  that an administrator connected with OAuth is stored under the shared gateway
  credential, which only `lab:admin` reaches. An agent looks up its owner's
  own connection instead, so without one that upstream's tools are missing or
  ask for sign-in. Upstreams with bearer, stdio, client-credentials or Team
  credentials are not affected: the agent of an administrator also uses those
  that are [kept for administrators](./UPSTREAM.md#who-may-use-an-upstream).
- **Live only while the adapter runs.** Its client id is `labby-agent-host`,
  and Labby's auth layer accepts such a token only while its session's adapter
  runs, and for at most 7 days. Disposing, an idle stop, an adapter exit or a
  Labby restart ends it, and the next start mints a new one. Removing the
  owner from the allowed users ends it too, and no new one is minted from
  their earlier sign-in.
- **OAuth sign-ins, where Labby has OAuth.** It is minted only for an owner who
  reached the agent host with a Labby OAuth access token, since it stands in for
  that token. An owner who has only used a project credential, static bearer or
  browser session since Labby started gets none, and the reason reaches
  clients under `_meta.acp`
  (`{"method": "createSession", "mcpServer": "labby", "error"}`).
- **The static token's owner, where Labby has only that token.** Such a Labby,
  as on a linked machine, has no other sign-in, so the agents of its static
  token's owner get a random token in place of a signed one. It is good at
  `/mcp` of that process and nowhere else, not at the MCP routes that Labby
  protects for others either. Labby keeps only its hash, in memory. It ends as
  the signed one does, and carries the static token's scopes without
  `lab:admin`. An agent that has it also uses the upstreams that were connected
  with OAuth there, such as the main Labby: they are the installation's, and
  its one sign-in is the agent's owner. Whoever comes with a project credential
  or over the Unix socket is another owner and gets none, with the reason as
  above.
- **No verified identity.** The token names no identity provider, so routes
  that need a verified identity refuse it.

A restored session's messages are with its agent. When a client first subscribes
to the session's chat, Labby starts the agent, shows them, and stops it again.
At most two sessions are read at a time, each in one of the running slots.
Reading leaves the session's settings and its place in the list alone.
The agent's replay does not say when a reply ran, so replayed replies have no
start and no duration. A reply that runs while Labby stops ends with the error
`hostStopped`, which clients see before their connection closes.
The agent does not give back the words it had not finished, and its replay shows
such a reply as a finished one. Codex also leaves out the words of a reply that
the person stopped. So Labby keeps, with the session's extras, what it needs to
give those back: while a reply runs its turn id, its start and the last 64
characters of the message it answers, and once Labby or the person stops it the
text after its last tool call. That is at most 256 KiB for a chat, the oldest
dropped first, and goes with `disposeSession`. Nothing is kept of a reply that
finished, or of one that the person stopped in Claude, which has the words.
After a restart the replayed reply shows that text and its start, and either
`hostStopped`, with which it can be resumed, or that it was stopped. Words that
the replay has are not shown twice. After a kill there is no text, and the error
says that the last words are lost. A reply may have
finished without Labby noting it: after a kill, if the agent has text of it, and
always if the agent has more of it than Labby, or it ends with a tool call that
did its work. A notice then says so, and the reply cannot be resumed, as that
could do its work twice. Text is given back
only to a reply that is surely the same: when the agent has dropped one of
several equal messages, it is dropped too, and the log says so. A message
sent meanwhile goes out after it, to an agent started again with those settings.
Until its earlier messages show, a restored session has `_meta.historyUnread` `true`,
which tells its empty chat from a new one. Phoenix then says so in place of the text
of a new chat.
If there is nothing to show, the reason reaches `_meta.acp`
(`{"method": "session/load", "error"}`), and when the agent did not start, the
next subscribe tries again. Subscribing to the session alone starts nothing.
What another program adds to the session after that shows only once Labby has
restarted. AHP has no action that sets a config schema, so
the session config lands in the session's state before it is ready and reaches
clients in their snapshot. It is kept with the session's extras, so a restored
session shows what its agent last listed and takes changes before its first
turn. While a new session starts, its config has the schema that
`resolveSessionConfig` shows, without `account`, and no values, and takes no changes. The values
come as `session/configChanged` just before `session/ready`. An agent that lists
other choices than that, or than before a restart, brings a schema a client gets
only by subscribing again; the
agent's modes and options also reach it at once
under `_meta.acpSession`. A config change on a session whose agent was stopped
starts the agent again to apply it; if the agent cannot start, the reason
reaches `_meta.acp` and the change goes back to the agent's value. When a
message sent right behind the change does start the agent, the change is made
first.

A restarted agent is set back to the settings it had last confirmed, and to
those `createSession` named that it took, before its next message goes out. If
one does not go back, that message is not sent and the turn's error says which
setting changed. When a settings change was what started the agent, the next
message says so, unless that change set the lost setting again. A setting the
agent refused or had stopped offering is forgotten. One it did not answer for
is asked for again on its next start, and forgotten when it gets no answer the
second time in a row, since it may be what stops the agent. All of a start's
settings share one 30 second limit, since Stop waits behind them.

An agent under its own `[agent_host.<name>]` runs with its own login, which
every admin of this Labby shares. Naming an account for one is refused. The
session index is at version 3 since these agents exist, at version 4 since there
are automations, and at version 5 since there are webhooks, and an older Labby
refuses to open it, and also refuses a configuration with such a table: to go
back, remove the `[agent_host.<name>]` tables and move
`agent-host/sessions.sqlite3` aside, which drops the session list but not the
agents' own history.

## Automations

An automation starts a session with a set message, on a schedule, when a
client asks or when a [webhook](#webhooks) arrives. Its owner's clients create, change, remove and run it on the
`ahp-automations://` channel, and follow or cancel each run on the run's own.

In **Settings → Agent accounts**, choose **Manage automations** and then
**New automation**. Choose the agent and its account or pool. The working
folder is on this gateway. Add a schedule or a webhook, or leave both out
for a manual task. New automations start paused. **Run now** starts a run
even while triggers are paused.

- **Schedules** are the five cron fields that AHP names, in a named time zone.
  A time the clocks skip has no run, and one they repeat has two. When both day
  fields are limited, either one matching is enough.
- **One occurrence makes at most one run**, and so does one `requestId`. Both
  are written to `sessions.sqlite3` before a session starts. A run that was
  going on when Labby stopped has failed (`hostRestarted`) and is not started
  again. One that had not started yet starts after the restart.
- **Missed occurrences**, by a minute or more, make one run together, marked
  `catchUp`, or none with the misfire policy `skip`. An automation has one
  scheduled run at a time: an occurrence during it waits, or is skipped by the
  same policy. A run that waits for a person's answer goes on until it has one.
- **Who may.** Beyond what a connection needs, the owner must be a configured
  administrator, or the static token while Labby accepts it. This is checked on
  every create and change and before every run. A run of someone who no longer
  is one fails with `ownerNotAllowed` and starts nothing. So does one of an
  administrator whose sign-in and tokens have all expired, until they sign in
  again. One whose owner cannot
  be checked at the moment waits. Everybody else is refused: a Unix peer, a
  project credential, and an allowed person who is no administrator.
- **A run ends** with its session's first turn: completed, failed or
  cancelled. Removing the automation or the session stops it.
- **Its session stays** in the list like any other until somebody deletes it, so
  frequent automations fill it. Only one that could not start is removed again.
  The agent of such a session stops within about 90 seconds of nobody watching
  it, also after a person went on with it, and its next turn reattaches it. An
  agent that cannot open a session again stops after the usual idle time, which
  ends that conversation.
- **Settings are not optional.** When the agent refuses a value in
  `session.config`, the run fails and says which, and sends no message. An
  `account` there that is not an id is refused when the automation is saved.
- **Permissions are not relaxed.** An automation that should not wait for a
  person has to choose a mode for that in its `session.config`.
- **Labby's tools** come from the owner's OAuth connection to this process, so
  a run after a restart has none until that client connected again. A Labby with
  only a static token needs no client for them.
- **Refused, with the reason:** a model or custom agent (name the model in
  `session.config`), customizations, event triggers of another type than `webhook`, and more than one working
  directory where the agent takes one.
- **History** keeps the last 100 ended runs of each automation. An entry shows
  25 until `fetchAutomationRuns` asks for more.
- **Labby's log** has a line for each change to an automation and for each run
  that is queued, waits, starts, ends or is skipped, with `automation`, `run`
  and `session` ids. A line about a run that waits, failed or was skipped says
  why and what to do. A failure the agent reported is named by its `error_type`
  only: its text can hold what was said, and is in the run and its session.

### Webhooks

A webhook is an automation's event trigger of the type `webhook`, with the one
event `received`. A service such as Roam or GitHub sends a signed request to
the webhook's own address, and Labby starts a run whose message is the
automation's text and the event as JSON. `listAutomationTriggerDefinitions`
describes its `config`, in which fields of the event are named by JSON pointer:

| Field | Means |
| --- | --- |
| `signature` | `standard` for [Standard Webhooks](https://www.standardwebhooks.com/), or `github` |
| `only` | fields and the values each may have. Required: it says who may start a run |
| `never` | fields and the values that start no run |
| `matches` | text fields and a pattern that each must hold |
| `conversation` | fields; events that agree in all of them go to one session. A list of pointers stands for the first that is there |
| `eventId` | the field that tells one event from another, when the request's own id does not |
| `mostPerHour` | most runs in an hour |
| `readOnly` | on unless it is `false`: see below |
| `calls` | tools Labby calls when an event came and when its answer is ready: see below |

In **Add webhook**, choose the signature format and enter the other options
as JSON. For example, `{"only":{"/sender/login":["octocat"]}}` accepts events
from that GitHub sender. Save the automation, then choose **Generate signing
key** (`agent_host.webhooks.open`). Give the sender the webhook URL and key,
then enable the automation. The key is sealed at rest and
shown only then. Opening the webhook again makes a new key, which cuts off a
sender that has the old one, and keeps the address. Removing the trigger ends
both. A sender that fixes the key itself cannot be used.

- **Checks come first**, and cost no agent: the address, the size, the
  signature, the age (5 minutes, `standard` only), then `only`, `never` and
  `matches`. An event makes one run, however often it comes. GitHub signs no
  time and no id, so its requests are told apart by their body: a second event
  with the same bytes is taken for the first, unless `eventId` names a field
  that differs.
- **Answers.** 202 once the event is stored, also for a repeated one; 204 for
  an event the filters leave out, or while the automation is off; 400, 401, 404, 408 and 413 for one that cannot
  be used; 429 and 503 with `Retry-After` for one to send again later. That is
  503 also while the owner may have no automations.
- **A conversation** has one session and one run at a time, in the order the
  events came, also after a restart. A new session starts when its last one was
  deleted, archived, or failed and its agent is gone. Its agent stops after 5
  minutes with nothing to do, and the next event reattaches it. A session keeps
  the agent, folder and account it began with when the automation changes.
- **Changes hold for events that wait.** Each is read again with the webhook's
  `config` when its run starts. One that it no longer takes, or whose webhook was
  removed or turned off, fails as `webhookChanged`. A new key does not drop events
  that came before: if a key leaked, turn the automation off, open the webhook
  again, and turn it on once the waiting runs have failed. An event is stored as it came,
  unsealed, until its agent is asked, and then stands in the session's history.
- **After a restart** an event whose agent was not asked yet starts again. One
  whose agent was asked fails as `hostRestarted` and is not repeated. Labby
  notes this right after it happens, so an event can start again when Labby stops
  in the moment before the note, or when the disk is full. The same goes for a run
  that you cancel just as Labby stops.
- **A run that fails is not tried again,** also when the account has reached a
  limit or has to be signed in to again. The events that wait then each fail the
  same way, so turn the automation off until the account works.
- **Sessions only read.** Others can write what an event says, so a webhook's
  sessions, their forks and their chats get web search and Labby's
  `codemode_read`, which calls only tools that declare that they change nothing.
  Another tool of Labby's asks you first, unless the session's mode approves
  everything. They get no files, shell, plugins, other MCP servers or settings of
  the host's user, and `@file` in an event attaches nothing. That stays when you
  close a session and go on with its Claude chat in a new one on this Labby. It does
  not hold for `claude --resume` in a terminal, another Labby that shares the same
  Claude folder, or a chat closed before Labby kept track of this. Only Claude can be kept to this; an automation for another
  agent is refused until `readOnly` is `false`. Turn it off only where `only`
  leaves events that you alone write.
- **What they read can still reach the sender** where an answer goes back to
  them, so ask for a draft when others write the events.
- **Labby can make two tool calls itself**, with your access, so that the session
  needs no tool that writes: `calls.received` once an event is stored, such as a
  reaction, and `calls.answered` with what the agent said last. Each is
  `{"tool": "upstream::tool", "arguments": {}}`. You write the tool and its
  arguments; `{"$event": "/data/chatId"}` in them stands for a short text or
  number of the event, and `{"$answer": true}` for the answer. Neither can choose
  the tool or add an argument. `$event` also takes a list of pointers and uses
  the first that is there: `{"$event": ["/data/threadTimestamp",
  "/data/timestamp"]}` is a message's thread, or the message itself. Two things
  can stand beside it: `"$time": "microseconds"` (or `milliseconds`, `seconds`)
  writes a number out as an RFC 3339 time, and `"$optional": true` leaves the
  argument out when the event does not have the field. An event that lacks any
  other field, or has something there that cannot be used, is refused. A call is made once and never again, since a
  repeat could post twice, so one that fails, takes over 30 seconds or is cut off
  by a restart is lost. No answer is sent when somebody wrote to the agent or
  answered its question while it worked, since it may be for them, when the
  webhook changed meanwhile, or when the agent said nothing after its last tool
  call. The log says which
  (`webhook.call`), but for a restart. Calls need Code Mode on.

**GitHub.** In the repository's settings add a webhook with the address, the key
as its secret and the content type `application/json`; Labby answers 400 to the
form that GitHub offers first. Choose single events there. Their names come in a
header that Labby does not read, so give each kind of event a trigger of its own
or tell them apart by a field that only one has. GitHub's first `ping` gets 204.
This `config` answers comments that begin with `@labby`, from one person, in one
session for each issue or pull request, and sends the answer to a Roam chat:

```json
{
  "signature": "github",
  "only": {"/action": ["created"], "/comment/user/login": ["octocat"]},
  "matches": {"/comment/body": "(?i)^@labby\\b"},
  "conversation": ["/repository/full_name", ["/issue/number", "/pull_request/number"]],
  "calls": {"answered": {"tool": "roam::chat_post",
    "arguments": {"chatId": "<your own chat>", "text": {"$answer": true}}}}
}
```

An answer posted on GitHub instead is written by your account, so one that itself
begins with `@labby` would start another run, and in a public repository everyone
can read what the session looked up. For failed workflow runs use
`"only": {"/action": ["completed"], "/workflow_run/conclusion": ["failure"]}`.

## Windowed delivery

A client that offers `flowControl` in `subscribe` gets
[windowed delivery](https://microsoft.github.io/agent-host-protocol/specification/windowed-delivery)
on any channel. The host then sends no more than the client's window before the
client answers with `channel/credit`, cuts messages above `maxFrameBytes` into
frames, and lets the windows of one connection take turns, so a long chat does
not hold up the others.

- The host takes a client's limits up to a window of 4 MiB and frames of
  128 KiB, and gives a client a window of 1 MiB and frames of 128 KiB for what
  it sends, all in UTF-16 bytes. It refuses limits the protocol does not allow,
  and falls back to ordinary delivery when a channel's name leaves no room in
  a frame.
- While a window is full, text that streams into one part of a chat is joined
  into one action. Nothing else is joined, and nothing is dropped while the
  channel exists. A client that
  lets too much wait is disconnected, as one with ordinary delivery is, and
  catches up when it reconnects.
- A terminal's output waits while its window is full, for as long as it does for
  [any slow client](#files-and-limits), and a file watch merges its changes until then.
- A client that sends into a full window, a message above `maxFrameBytes`, or
  frames that do not join to one message of that channel is disconnected. A
  client's unfinished framed messages can hold 4 MiB of text together.
- On `reconnect`, each channel in `windows` is replayed from its
  `lastAppliedServerSeq`, or gets a new snapshot when the host no longer
  has every action after it or they are more than 8 MiB. A channel that had a
  window and is not in `windows` gets every channel without one a new snapshot,
  since `lastSeenServerSeq` does not say what arrived there.
- A `subscribe` without `flowControl` ends a window only once everything on it
  was sent. Until then it is refused, and the window stays.

## Comments on files

Every session has an [annotations channel](https://microsoft.github.io/agent-host-protocol/reference/annotations),
which its summary names in `annotations.resource` with the number of comments. A
client leaves, answers, resolves and removes comments there with the
`annotations/*` actions, and every client of the owner sees them.

- They are kept with the session and outlive a restart. A session's take no more
  than 1 MiB together. A fork starts with none.
- The host rejects, with the reason, a comment with no entry or two entries of
  one id, a new one that is resolved already, one whose `origin` is another
  session or a chat the session does not have, a negative or reversed range, and
  the removal of a comment's last entry.
- The agent does not see them by itself. A message with an `annotations`
  attachment gives it the named ones, or all, as text: file, lines and columns
  counted from 1, and every entry, each comment once. A message that names a comment that is gone,
  or another session's, is refused.

## Progress of a start

A `createSession` with a `progressToken` gets one `root/progress` when its agent
starts, with no `total` since nobody can tell how long that takes, and a last one
when the session is ready, failed or was disposed. The last one goes to the
client's newest connection. A token that already stands for a start of the same
client is ignored.

## Telemetry

`initialize` names three
[telemetry channels](https://microsoft.github.io/agent-host-protocol/specification/telemetry-channel)
that carry OpenTelemetry data as OTLP/JSON while a client is subscribed. An
owner gets only what is about their own sessions.

- **Logs**, `ahp-otlp://logs{?level}`: a session that is ready or failed to
  start and each turn's start and end at `info`, tool calls at `debug`, and
  failures at `error`.
- **Traces**, `ahp-otlp://traces`: a span for each turn that ended, with
  `ahp.turn.state`.
- **Metrics**, `ahp-otlp://metrics`: `ahp.turn.duration` and `ahp.turn.tokens`,
  as deltas for each turn that ended.

They carry the session, chat, turn and tool call identifiers, tool names, the
model and error types. The host never puts a title, message, command, path or
result there, since a client can pass them on to a collector others read.
Clients and agents choose turn identifiers, tool names and models themselves;
one longer than 200 bytes or with a space is left out. A tool call that its turn
cuts off has no log record of its own end.

A turn that is resumed after a failure gives a second span and only what it used
since. A turn whose client gave it times OTLP cannot hold has log records only.
What a client missed is not sent again, and what waits too long for a client's
window is dropped. An `ahp-otlp:` channel the host does not have is refused, also
in `initialize` and `reconnect`.

## Port forwarding

A client can reach a program that listens on the machine Labby runs on, such as
an agent's development server, through a
[TCP channel](https://microsoft.github.io/agent-host-protocol/specification/tcp-channel).
`createTcpConnection` opens one connection, and the client then subscribes to it
with `flowControl`.

- Only loopback addresses are reachable. The host resolves the name itself and
  checks the addresses it then connects to, so a name that points to another
  machine is refused with `PermissionDenied`. There is no setting for more. When
  Labby runs in a container, that is the container's own loopback.
- It takes the same `lab:admin` as the rest of the agent host. Someone with that
  can already start an agent, which reaches the same programs, so forwarding
  gives nobody more access than they had. That includes a Labby's own port and
  whatever else trusts a loopback caller.
- Through a [linked Labby](#linked-labbys), the connection opens on the linked
  one, to its loopback, for whoever may use its agent host through the link.
- A channel belongs to the AHP connection that made it. Another client, of the
  same owner too, gets "not found", and the channel is in no list. It
  closes with the AHP connection and is never resumed.
- An error says what failed, in the system's own words, and what to do.
- Labby's log has a line for each forward that opens, is refused or breaks: the
  person (`actor_key`), their AHP connection, the port and the reason, never the
  data. It names no session, because the protocol does not say which session a
  client forwards a port for.

## Contract

- **Nothing is dropped from what the agent sends**, except tool output past the
  [ACP v2](#acp-v2) limits. Any ACP notification,
  `_meta` field or extension method without a typed AHP mapping goes to clients verbatim as
  `session/metaChanged` under `_meta.acp`. Provider events travel on a bounded
  channel that applies backpressure rather than discarding. Adapter stderr and
  other non-protocol lines are redacted and cut to 2,048 characters. Bytes that
  are not UTF-8 become U+FFFD, and the line then counts like any other. Lines no
  single owner's session may see (written before a session exists, or by a
  Claude or custom adapter that several owners share, or that is opening
  another owner's session) are logged, not forwarded: with their text until the
  agent is first asked for a session, then only with their size, because they can
  hold parts of a chat. An agent that gives a new
  session an id one of its open sessions has is refused that session. A
  stdout frame over 16 MiB stops the adapter (see
  [Files and limits](#files-and-limits)).
- **Client actions the agent cannot follow.** `chat/truncated` is refused
  where the agent [cannot go back](#going-back), since it would go on answering
  with history the chat no longer shows. An action that would
  change nothing for the agent is refused with the reason, never accepted:

  | Refused | Instead |
  | --- | --- |
  | tools in `session/activeClientSet` or `createSession`'s `activeClient`, once an agent of that kind has shown that it takes [none](#what-clients-lend-a-session) | offer them as an MCP server in `_meta.acp.mcpServers` |
  | `session/customizationToggled` for an MCP server | [start or stop](#folders-and-mcp-servers) it |
  | a message whose `model` the agent does not offer, or that names an `agent` | [a model it lists](#the-model-of-a-message) |
  | a steering message for another `model` than that of the running turn | queue it |
  | `chat/inputCompleted` with `accept` that leaves a required question without an answer, or an answer that does not fit its question | the answer the reason describes; the question stays open |
  | `editedToolInput` or `userSuggestion` in `chat/toolCallConfirmed`, or a `selectedOptionId` that the question does not offer for that answer | deny the call, and send a message |
  | an approval without `selectedOptionId` where the call has `_meta.labby.needsOption` | pick one of the call's options |

  A steering message that the agent already has cannot be taken back; removing
  it says so under `_meta.acp`.


  The `reasonMessage` of a denied tool call is shown to people, but ACP has no
  place for it: the agent only learns that the call was denied. The host takes
  it all the same, since nothing should keep a person from saying no.
- **The host never auto-approves**, with two exceptions, and never in read-only or plan mode: a call of Claude that the session's owner allowed for good in their own approval rules, and calls to Labby's own tools, in a Codex session whose client asked for it when the session started.
  See [Approval rules](#approval-rules) and
  [Tool calls without a client](#tool-calls-without-a-client). All other
  permission requests, and elicitations, go to clients and wait for an answer,
  but for those that [no chat can show](#requests-no-chat-can-show), which the
  host never answers with a yes. A full-access mode, in which an agent does not
  ask, is something a client picks.
- **Admin only.** An agent session is a shell on a real machine, and so is a
  [terminal](#terminals). The route
  requires Labby authentication with `lab:admin`, and it is never
  reachable through Code Mode or an agent session's own MCP token, so agents
  cannot start agents through Labby. A connection that is open ends with its
  sign-in or its `lab:admin`: see "Open connections" under [Devices](#devices).
- **Owner-scoped protocol access, not a sandbox.** Sessions and accounts
  belong to one principal, and every AHP read, action and
  [file request](#session-files) checks the owner, not only listing. The agents themselves share one trust domain: every
  owner's adapters run as Labby's OS user, Claude sessions with the same
  config folder share one `claude-agent-acp` process, all sessions of a custom
  agent share one process of it, except that each
  [sign-in](#sign-in-through-a-client) has its own, and an agent can read
  any file that user can, including other owners' Codex logins and session
  transcripts and sign-ins to linked Labbys. Give `lab:admin` only to principals
  you would trust with a shell as Labby's OS user.
- **Credentials.** A Claude token is sealed in
  `<root>/agent-host/accounts.sqlite3` with `account-encryption.key` from the
  same directory. It is opened only to
  start a session and is sent to the adapter in that session's `session/new`
  request (`_meta.claudeCode.options.env`). A Claude account's `token` may be
  an `op://vault/item/field` reference instead of the token; Labby reads it
  once with the [1Password CLI](../runtime/ENV.md#keys-from-1password) and
  seals the value. Codex keeps its own `auth.json` in each account's
  `CODEX_HOME`, so Labby holds no Codex token. Tokens never appear in configuration, the action log or errors, and
  Labby redacts known secret shapes in adapter output (stderr, other
  non-protocol lines and error objects, not chat content) before forwarding or
  logging it. It masks, anywhere in a line: values of secret keys and headers
  (`token=…`, `"apiKey": "…"`, `Authorization: Bearer …`), values of options
  such as `--token …`, the `value` beside a `name` like `GITHUB_TOKEN`, a URL's
  sign-in and its secret query fields, PEM private keys, and words with the
  prefix of a known token (Claude and OpenAI, GitHub, GitLab, Slack, AWS,
  Google, npm, Hugging Face, Stripe and Tailscale keys, and JWTs). IPv4
  addresses and home folders are masked too; other text, paths and ids stay.
  This is a second guard, not a promise: a secret in a form that Labby does not
  know passes.
- **Sign-in over AHP** is for agents whose configuration [asks for
  one](#sign-in-through-a-client). Any other `authenticate` is refused with the
  reason, and the token in it is not used, kept, logged or repeated.
- **Protocol pins.** AHP is pinned to 1.1.0. The host serves its root, session,
  chat, annotations, automation, telemetry, TCP, terminal, resource-watch,
  changeset and [canvas](#artifacts) channels and its
  [file requests](#session-files). ACP is on protocol v1, and on the v2
  draft where that is [turned on](#acp-v2); the host stops an adapter that picks
  any other version.
- **Refused versions.** A client that offers no version the host speaks gets
  `UnsupportedProtocolVersion` with `data.supportedVersions`, and the connection
  closes. The host takes any later version within the same major version as
  `1.0.0`, and within the same minor version as `0.9.0`.
- **Number of sessions.** `activeSessions` in the root state counts the
  connected owner's own sessions, archived ones included, as `listSessions`
  lists them. `root/activeSessionsChanged` follows each one added or disposed,
  and a reconnect that replays brings the latest count.
- **Host settings.** The root state's `config` has one setting, `acp_v2`: whether
  agents that start from now on are offered [ACP v2](#acp-v2). Any client may
  change it, since each has `lab:admin`. Labby writes it to `config.toml`, and
  shows clients the old value again when it cannot, or when this Labby
  [takes it from the main one](#share-accounts-with-your-other-machines). It is every owner's. The rest
  stays in Labby's configuration: its [limits](#files-and-limits) protect every
  owner, accounts have [actions of their own](#accounts), and models and modes
  belong to a session, where `session/configChanged` or
  [a message](#the-model-of-a-message) sets them.
- **Settings that differ from those the agent named before.** A session that is
  still starting shows [what its agent offers](#what-an-agent-offers). It can turn
  out to have others: a project's own, ones that changed since the agent was last
  asked, or those of an agent without `session/options` that no session has run
  yet. No AHP action can bring a session's `config.schema` to a
  client that subscribed before: `session/configChanged` has only values, only
  `chat/moved` has a schema, for a chat, and a new snapshot comes only with a new
  subscription. Early subscribers receive the values through `session/configChanged`
  and the agent's settings in `_meta.acpSession` through `session/metaChanged`.
  Subscribe again after `session/ready` to refresh the schema. The conformance
  test checks that the new snapshot contains the full settings and allows only
  the missing schema in the original subscription as a
  [known gap](../dev/TESTING.md#agent-host-conformance).
- **Capabilities first.** The host calls `session/load`, `session/resume`,
  `session/close`, `session/list`, `session/fork`, `session/delete`,
  `session/set_title`, `session/archive`, `session/status`, `session/options`, `auth/status` and
  `quota/status` only when the adapter advertised them,
  gives Labby's HTTP MCP endpoint and a client's HTTP and SSE MCP servers
  only to an adapter that accepts them, and sends images, audio or embedded files in a prompt only
  when `promptCapabilities` allow them. It answers `fs/*` and `terminal/*` requests
  (which it never offers) with Method not found, and an elicitation in a mode
  it did not advertise with Invalid params.

## ACP client conformance

The official ACP Test Compatibility Kit (`agentclientprotocol/acp-tck`) tests
agents, and the host is an ACP client, so the host is checked instead against
the client requirements in the ACP Java SDK's protocol-conformance roster.
`crates/labby-agent-host/src/provider/conformance_tests.rs` drives the real
provider runtime against a scripted agent (`mock_acp_agent.py`) that records
every line the host writes, and each test names the roster IDs it checks.
`session_tests.rs` beside it does so for fork, delete and rename. The
tests of settings, and one of a whole turn, run a custom agent behind the full
host, with its real store, accounts and mapper, from an AHP client.

`tools/verification/conformance/acp/client-requirements.json` gives every
client and both-role requirement in that roster, pinned by commit and digest,
one status: `tested`, `not_applicable` (a feature the host never uses, such as
`authenticate` or `$/cancel_request`), `client_application` (display and
consent that belong to the AHP client), `permission` (a MAY with nothing to
verify) or `untested`. `scripts/ci/test_acp_client_conformance.py` fails when a
test cites a requirement that is not marked `tested`, or a `tested` entry names
a test that does not cite it. CI runs it in the `docs-check` job whenever the
checker, `client-requirements.json` or the host's Rust sources change.

ACP v2 has no such roster yet. `provider/v2_tests.rs`, `rewind_tests.rs` and
`session_tests.rs` run the host against a scripted v2 agent (`mock_acp_v2_agent.py`). The
first reads what the host sends with the v2 types of `agent-client-protocol`.
Its one test with a real agent needs one you supply: see
[tests that need your own setup](../dev/TESTING.md#tests-that-need-your-own-setup).

## AHP shared test cases

The AHP project's own test cases, `types/test-cases` in
`microsoft/agent-host-protocol`, are fetched with git on first use, pinned to
the release commit of the `ahp` crates the host uses (`AHP_RELEASE` in
`host/ahp_fixtures.rs`; bump it with them), and kept in the temp dir. The
tests fail if the download fails. Two tests run them on the host rather than
on the SDK:

- `host::ahp_fixtures` puts each reducer fixture's
  initial state on a channel and checks the final state after applying its
  actions. File watches send changes directly to subscribers. Their fixtures
  check the notification payload and the unchanged watch snapshot. The other
  fixtures use the host's commit path. Unknown actions leave state unchanged.
- `initialize_follows_the_shared_version_negotiation_cases` sends each
  version-negotiation case as `initialize` and checks the chosen version, the
  unsupported-version error or the invalid-params error.

`host::tests::official` connects the `ahp` crate's own client to the host, and
checks refused versions, the number of sessions and refused root settings with
its types and reducers.

The round-trip cases test the SDK's encoders, which the host uses unchanged,
so the `ahp-types` crate's own tests cover them.

The official client also runs against a whole Labby: see
[Agent host conformance](../dev/TESTING.md#agent-host-conformance).


## Topic search

The Phoenix Web thread picker filters titles in the browser. Choose **Find
conversations by topic** to search early messages on the selected Labby host.
Native Linux and macOS server setup downloads the [Potion base 8M model](https://huggingface.co/minishlab/potion-base-8M/tree/bf8b056651a2c21b8d2565580b8569da283cab23)
and tokenizer (MIT, 30.9 MB total) over HTTPS. Setup checks both file sizes
and SHA-256 digests before replacing files. Valid files are reused.
The cache is under `models/potion-base-8M-bf8b0566` in
`/usr/local/share/labby` on Linux or the installation root on macOS.
Set `LABBY_SKIP_TOPIC_MODEL=1` during setup to skip the download. Client-only
setup, config-only setup and searches do not download weights.

The host checks the files again on first local search. It ranks exact phrases
first and uses static word-piece vectors to surface related messages on CPU.
If the model is absent or corrupt, word matching still works. Rerun server
setup to repair the cache. No transcript index or separate model server is
required. No chat excerpts go to the model download site.

If Code Mode already has a TEI URL, Labby also offers remote ranking.
The picker discloses the endpoint and workspace. Each page requires separate
consent before sending text to that service. Use only a trusted
embedding endpoint: it receives the query and up to three **initial human
message excerpts** per chat (each at most 1,500 characters) and may keep its
own request logs. Labby keeps neither raw transcripts nor vectors outside the
request.

Scope is limited to the signed-in owner's known, detached, single-workspace
historical Claude and Codex sessions in the exact configured working folder.
Each page considers at most 16 candidate sessions, in newest-first order;
choose Search older chats to advance. Returned chats
are ranked within that page, not globally. Active chats, other owners,
multi-workspace sessions, borrowed accounts, multi-owner machine logins,
unknown account homes, compressed transcripts, linked/ambiguous transcript
files and unsupported adapters are not searched. Large transcripts are
sampled from their first 2 MiB; a missing topic does not establish that no
matching conversation exists. No adapter starts and no credentials are read
or refreshed for topic search. Title and local message search still work if TEI is
unavailable. Topic search is supported on Unix hosts only.
