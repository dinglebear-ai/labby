---
title: "Use One Labby's Accounts on Your Other Machines"
created: "2026-12-25"
updated: "2027-01-02"
---

# Use One Labby's Accounts on Your Other Machines

This page explains how several of your Labbys can share the Claude and Codex accounts of one.

One Labby, the main one, holds a person's Claude and Codex accounts and pools.
Their other Labbys join it, run chats under those accounts, and open each
other's agent hosts through it. A joined machine calls out and keeps that
connection, so it needs no open port, VPN or address of its own.

What an operator does is in [AGENT_HOST.md](../services/AGENT_HOST.md#share-accounts-with-your-other-machines).

## What it adds to the other ways

| | Reaches | Needs |
| --- | --- | --- |
| Linked Labby (an upstream) | that Labby's tools and agent host | an address for it |
| Device over SSH | the device's agent host | SSH from this Labby to it |
| Relay | the main Labby's accounts, and every joined agent host, in both directions | the main Labby's address only |

A device over SSH can use the relay for accounts, without a code to copy: see
[Accounts for a device](AGENT_HOST_DEVICES.md#accounts-for-a-device).

They can stand beside each other. An upstream or device with the same name as a
joined machine wins in `/v1/agent-host/peers/{name}`.

The optional `join --main-upstream NAME` also registers the main Labby as
one MCP upstream. Tools and skills use a separate OAuth grant. The relay
key cannot authorize an MCP call. The shared catalog carries the main
provider default when that account is shared. A machine with a local
default keeps it.

## Decisions

- **One person, their own machines.** A machine joins for the person who made
  its code and gets nothing of anybody else's. There is no way to share with
  another person. The [Claude Code terms](https://code.claude.com/docs/en/legal-and-compliance)
  and the OpenAI terms tie an account to its holder.
- **Nothing is shared until its owner shares it**, account by account or pool
  by pool. What a machine borrowed it cannot lend on.
- **No model traffic passes through the main Labby.** The agent runs on the
  joined machine and talks to the provider itself.
- **A Claude login goes to the machine that borrows it**, when an agent starts,
  over TLS. It is held in memory and never written there.
- **A Codex login never moves.** Codex rewrites its `auth.json` as it refreshes
  it, and OpenAI says not to share the file between machines. A shared Codex
  account shows up on the machine, where its owner signs in once with the same
  ChatGPT account; Labby compares a hash of the two and refuses another one.
- **A ChatGPT login stays on the main Labby, and its token of the hour moves.**
  An account added with "Continue with ChatGPT" is a Codex account whose login
  Labby holds. `borrow` answers with the access token and when it ends, as the
  JSON in `token`. The machine writes it to a file that only its user can read,
  because Codex has a command read it there. The renewal token never leaves.
  Such an account has a `version` that starts with `chatgpt-`. A Labby that does
  not know this kind shows it as a Codex account to sign in to by itself.
- **Only one place renews a login.** The token of `claude setup-token` lasts a
  year, Codex renews its own, and the main Labby renews ChatGPT's, one call at a
  time. So two machines never race over a refresh.
  "Refresh" below means that a loan gets more time.
- **Settings are shared by a closed list, and only where the machine's owner asks
  for it.** They are the whole installation's, so joining alone changes none.
  Neither side can name another one: the main Labby sends what is on its list, and
  the machine takes what is on its own. Nothing on it says where a machine keeps
  files, how it is reached, what runs on it or who may use it.
- **An account keeps its id** on every machine, so chats, pools, usage and the
  account choice work as they do for an account of the machine's own.

## Joining

`agent_host.relay.invite` on the main Labby makes a code of 244 random bits for
one machine name. `agent_host.relay.join` on the machine trades it for a relay
key of the same size. The main Labby stores hashes of both. The machine seals
its key with the account store's key.

The code works for 10 minutes and for one installation. That installation may
use it twice, because it can stop before it kept the key; it then gets a new key
and the first one is void. A new code for the same name replaces the older code,
and joining with it replaces the machine.

The address must be `https`, or a loopback one, since logins cross it. Redirects
are not followed.

The key opens `/agent-relay` and nothing else:

| Route | For |
| --- | --- |
| `POST /agent-relay/join` | trades a code for a key |
| `POST /agent-relay/call` | `sync`, `borrow`, `limit`, `usage.copy` and `leave` |
| `GET /agent-relay/connect` | the WebSocket a machine keeps open, on which it hears `changed`, `open` and `codex` |
| `GET /agent-relay/tunnel` | the WebSocket a machine dials back with after an `open` or `codex` |
| `GET /agent-relay/hosts/{name}` | a machine opens the main Labby's agent host or another machine's |

A joined machine borrows, and that is all. An agent host is a shell on its
machine: whoever opens the main Labby's can probably reach every account there,
shared or not. So opening one is a choice of its own on each side. An invite with
`accounts_only: false` lets the machine open the main Labby's agent host and those
of the other machines; a join with it lets them open the machine's. With either, a
stolen relay key is a shell too.

This machine's own login (`machine_login`) is never lent: it cannot be shared,
and a shared pool goes to the other machines without it. While it is the pool's
active account here, the other machines have one of their own among the rest, and
a limit there moves only them.

For a shared Codex account the main UI can check readiness, start a device
approval, wait for approval or cancel it. The machine must allow incoming
chats and advertises `codex_sign_in` when it connects. The invitation's
`accounts_only` setting controls access in the opposite direction.
Each operation uses a one-use tunnel for that machine and account.
The machine checks that it still borrows the account from this main Labby.
The browser gets the approval instructions and status. Codex keeps the
resulting login in the machine's own account directory.

A key is good for as long as whoever made its code is an administrator here: with
an address in `LABBY_AUTH_ADMIN_EMAIL`, or with `platform.manage`. Every call
checks that, and once a minute everything that stays open does. A person who is
no administrator any more has their machines removed. Signing out takes no machine
away: Labby forgets a person's address some time after it, so the one the code was
made under is kept with the machine. It does close the agent hosts of other
machines that were opened with that sign-in
([Open connections](../services/AGENT_HOST.md#devices)). After a change of sign-in
provider the machines have to join again. A code made with the installation's own
token has no person behind it, and its machines stay until they are removed. A
product credential cannot make a code.

## Loans

A loan says that a machine may start agents under an account until a time, 12
hours ahead. There is one for each machine and account. A machine names all
loans it holds in each `sync`, which runs when it connects, when either side
changes something, and every 5 minutes. The main Labby then ends the ones not
named and extends the others, and answers with everything that is shared.

`sync` carries the whole state each time and `borrow`, `limit` and `leave` can be
repeated, so nothing has to be replayed:

| What stops halfway | What follows |
| --- | --- |
| a join | the same code again, or a new one |
| a borrow | the next chat asks again. The main Labby may show a loan the machine does not have until the next `sync` ends it |
| a renewal | the loan keeps its old end, and the next `sync` extends it |
| a return | the loan ends with the next `sync`, or by itself |
| the machine crashes | it holds nothing in memory, says so when it is back, and its loans end. If it never comes back they end within 12 hours |
| the main Labby crashes | loans, keys and shares are in its account store. Machines reconnect and send their state |

A loan's end stops new agents. An agent that runs keeps the login it started
with. To cut one off, stop its chat, or sign the account out at the provider.

## Settings

The answer to each `sync` has the main Labby's settings as its `config.toml` says
them, `null` for one it leaves out. A machine that follows them
(`agent_host.relay.follow_settings`) writes those that differ to its own
`config.toml` in one go. The watcher of that file then applies them like any other
change; ACP v2, which the watcher does not apply, is told to the agent host. When
the main Labby's file changes, it tells its machines `changed`, and they sync.

Who follows is in `accounts.sqlite3`, one row for the installation, and goes with
the join. A machine that follows gives none in its own answers, so settings never
go in a circle. An older main Labby gives none either, and the machine shows that
and keeps what it has. A main Labby whose file cannot be read goes on lending
accounts.

## Token use

After each good `sync` a machine sends the rows of its own record of
[token use](../services/AGENT_HOST.md#token-use) that the main Labby does not have,
200 at a time, with `usage.copy`. It notes how far it got in `usage.sqlite3` once
an answer came, so a crash on either side sends some rows again and loses none. A
row has the machine's installation id, its own id and a version, so one sent twice
counts once. A join for accounts only notes that apart, so a later full join also
sends the turns it left out. The main Labby files it under the person who let the machine in,
whatever the row says.

When the main Labby cannot save the rows it says so in a good answer. That keeps
the breaker for its calls closed, so accounts can still be borrowed. The machine
tries again after its next `sync`. An older main Labby refuses the call, which
does no harm either. A row that it refuses is left out and logged, so it does not
hold up the rest. When it refuses all of them, the machine keeps them for later.

## When something does not answer

| What happens | What the machine does |
| --- | --- |
| The main Labby is away or slow | A chat that named the account starts with the login the machine still has on loan. Without one it fails at once, with the reason and when the next try is. A chat that named no account starts under the machine's own account of that provider |
| It answers with an error or asks for time | Nothing is sent until the wait is over. Its `Retry-After` wins over a shorter wait |
| It cannot lend one account | That account is paused and the others go on |
| An account reaches its limit in a shared pool that switches | The main Labby picks the next one and tells every machine. While it is away the machine picks by itself, and says so later, for up to an hour, with the login it had and how long ago it was. A limit of a login that was renewed since, or that is over, moves nothing |
| A machine was removed, or its key is refused | It stops trying and shows why. Only the relay's own `relay_key_refused` counts for this, since a proxy can answer 401 too |
| Its key does not arrive, because a proxy takes the `Authorization` header out or puts its own in | The main Labby answers `relay_key_missing`. The machine shows that and goes on trying |
| A proxy lets no WebSocket through | Accounts still work, over plain requests. Changes arrive within 5 minutes, and agent hosts cannot be opened |

Waits start at a second and double to a minute, each up to a fifth longer or
shorter at random (`labby_runtime::backoff`, as for upstreams). There is a breaker for
the calls to the main Labby and one for each account. After its wait one call
tries, and the rest follow if it goes well. `agent_host.relay.status` shows each
with its reason and next try, and `agent_host.relay.retry` tries all at once.

A connection counts as lost after a minute of silence; the main Labby pings every
20 seconds, and on an open agent host both sides do. There, a side that has
messages still to take gets another second for each 8 KiB of them. After a connection that held for 30 seconds the waits start over.

## Logs

Every step is one record of the `agent_host` service with an `event`, the
machine, the account's name and the reason: `relay.invite`, `relay.join`,
`relay.leave`, `relay.remove`, `relay.connect`, `relay.connected`, `relay.lost`,
`relay.ended`, `relay.share`, `relay.shared`, `relay.withdrawn`, `relay.borrow`,
`relay.refresh`, `relay.return`, `relay.switch`, `relay.open`, `relay.call`,
`relay.refused`, `relay.usage`, `relay.settings` and `relay.start`. No record holds a code, a key, a login or
anything that passes through a tunnel.

## Where it is

`labby-agent-host` keeps the state, in `accounts.sqlite3`: `accounts/lending.rs`
for the main Labby and `accounts/borrowed.rs` for a joined machine, which asks for
logins through the `Lender` trait. `labby` has the network part in
`dispatch/agent_host/relay/` and the routes in `api/services/agent_host/relay.rs`.
