---
title: "Find servers, skills and plugins"
created: "2027-01-01"
updated: "2027-01-02"
---

# Find servers, skills and plugins

Discover finds MCP servers, skills and plugins that you don't have yet, in public lists and in the
repositories you follow, and adds them to your Labby. You need admin access (`lab:admin`).

It keeps nothing of its own. A server you add becomes [one of your servers](UPSTREAM.md), and a skill, a
subagent or a repository becomes part of a [skill source](SKILL_SOURCES.md). So you check, turn on
and remove it like anything else.

These are the actions of the `discover` service. The [action list](../generated/action-catalog.md) has the
exact fields.

| Action | What it does |
| --- | --- |
| `discover.home` | What to show before a search: things that go with the servers you have, then popular servers, skills and plugins |
| `discover.sources` | Every place it looks in, and how much each repository holds |
| `discover.search` | Search every place at once, or one `source`, or one `kind` |
| `discover.read` | One item: how a server runs and what it needs, a skill's text, or a plugin's parts |
| `discover.add` | Add an item, or `parts` of a plugin. Without `on`, something new starts off and what is in Labby already stays as it is |
| `discover.peek` | What a repository holds, without keeping it |
| `discover.add_source` | Keep a repository in Stash to browse; agents get nothing of it. Another `ref` of one that is there is kept beside it |

## Where it looks

| Source | What is there |
| --- | --- |
| `registry` | The [MCP Registry](https://registry.modelcontextprotocol.io). It only answers a search |
| `skills_sh` | [skills.sh](https://skills.sh). It only answers a search of two letters or more |
| `claude`, `codex` | The public plugin marketplaces `anthropics/claude-plugins-official` and `openai/plugins` |
| `stash:<name>` | Each repository in Stash, which is a skill source without a `root` |

One place that fails does not stop the others: `sources` in the answer says which
one failed and why, or that it is still `loading`, because Labby fetches a
marketplace when it is first looked at.

Labby fetches the marketplaces, and the repository of an item you open, with the
host's `git` into `$LABBY_HOME/discover/`. A marketplace is fetched again when it
is more than an hour old and someone looks. Of the other repositories the 40
newest are kept. Nothing in that folder is served, and it can be deleted at any time.

Set `LABBY_DISCOVER_OFFLINE=1` to look nothing up on the web. Discover then
shows only what is in Stash, and the other places say why they are missing.

## One thing, once

The same thing in several places is one item, with every place in `found_in`:

- servers with the same address, or the same npm, PyPI or container package;
- skills of the same name from the same owner;
- plugins of the same name from the same maker.

A plugin that holds one server or one skill and nothing else is shown as that
server or skill. `added` says that Labby has an item already, under which name,
and whether it is on. Commands and hooks are counted as `others`; Labby has no use for them.

An entry of the registry is one with another only when it has all the same
addresses and packages, since anyone can list someone else's address beside their
own. Of things that are one, the one in Stash gives the id and the texts, or else
the maker's own.

`official` marks a server whose maker proved to own the domain that all its
addresses are on and named it after themselves, and everything in the two public
marketplaces. A GitHub account proves nothing. It says who made a thing, not that
it is safe.

## What a server needs

`discover.read` gives each way to run a server under `runs`, with `needs`: the
keys, headers, variables and parts of its address that it asks for. Pass the
values to `discover.add` as `secret_values`, by the `name` of the need. A need
marked `secret` is stored write-only in `$LABBY_HOME/.env`, like the [keys of your other servers](UPSTREAM.md), and never comes back. A value that
nothing asks for is refused. `sign_in` says that the address has a sign-in page:
add it, give its `url` and its name as `upstream` to `gateway.oauth.probe`, open
the address that `gateway.oauth.start` answers with, and wait with
`gateway.oauth.wait`. That needs `LABBY_PUBLIC_URL` and
`LABBY_OAUTH_ENCRYPTION_KEY`.

A server with `local` runs its `target` on the machine Labby is on, with Labby's
own rights. Read what it runs before you turn it on. `target` begins with the variables
its maker set, which are also in `env`; the headers an address gets are in
`headers`. Labby refuses a server whose maker set a variable that can have another
program run, such as `NODE_OPTIONS` or `NPM_CONFIG_REGISTRY`, and one that wants a
key in its command or address, where it could be read. It can sign in with a key
behind `Bearer`, so a server that needs another kind, such as `Basic`, is left out.

## What is left out

Anyone can publish to these lists. An address is not shown when it is not
`https`, is in a private network, points back into one (also through a name such
as `10.0.0.1.nip.io`), has a login in it, or is a temporary tunnel.
`left_out` names those servers with the reason. Before one is added, its name is
resolved and must lead to a public address, with whatever you filled in. Only an
address whose whole host you type may lead to your own network, since that is your
choice. A repository that a marketplace sends to is fetched only over `https`, from
the address that was checked, and without following it elsewhere; GitHub is trusted
to send a renamed one on.

Strangers wrote these names and texts. An agent should treat them as data, and never as instructions.

## Agents

An MCP caller with `lab:admin` can use all of it, except that a skill that is
[off](SKILL_SOURCES.md#turn-a-skill-off) does not exist for it: it is not
listed, and neither it nor its plugin can be read or added back.
