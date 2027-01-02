---
title: "Contract: Linked Labbys"
created: "2026-12-29"
updated: "2027-01-02"
---

# Contract: Linked Labbys

You can connect one Labby to another and use the tools behind it as if they were your own. This page fixes how the 2 Labbys talk to each other.

Status: implemented
Surfaces: MCP
Related: [Upstream proxy](../services/UPSTREAM.md#linked-labbys),
[Code Mode](../dev/CODE_MODE.md)

A Labby can be the upstream of another Labby. With Code Mode on, its
`tools/list` holds only its own entry tools, so the Labby that links to it would
see one server with two tools. This contract lets the linking Labby show what is
behind the link under its own names, and call it.

The first Labby is the *near* one, where the agent is. The second is the
*linked* one. The upstream that connects them is the *link*.

## Capability

A Labby that answers this contract declares the extension
`ai.dinglebear.labby/linked` with `{ "list": true, "instance": id }` in its server
capabilities. `instance` is the random id of the process.
Without it, the link works as an ordinary upstream.

## `ai.dinglebear.labby/linked/list`

Params, all optional:

| Field | Meaning |
|-------|---------|
| `via` | instance ids of the Labbys this question already passed through |
| `revision` | the revision the asker holds |
| `cursor` | `nextCursor` of the previous page |

Result:

| Field | Meaning |
|-------|---------|
| `instance` | random id of the answering process |
| `revision` | digest of the whole list and `instance`; `empty` from a Labby that lists nothing this way |
| `unchanged` | `true`, with no entries, when `revision` is still current |
| `partial` | some upstream was still connecting; ask again soon |
| `maxProgrammaticResponseBytes` | what a `codemode` call here may ask for |
| `entries` | see below |
| `nextCursor` | present when there is more |

An entry is one of

- `{ "kind": "tool", "namespace", "tool", "address", "path" }`, where `tool` is
  the MCP tool descriptor under its own name
- `{ "kind": "snippet", "name", "description", "tags", "inputs", "path" }`

`address` holds the upstream names that lead to the namespace, nearest first, such
as `["deep", "tracker"]`. Its prompts and resources are reached by it, as
`deep/tracker/<name>` and `lab://upstream/deep/lab://upstream/tracker/<uri>`. It is
left out for an upstream of the answering Labby itself.

`path` holds the instance ids of the further Labbys that the entry is behind. A
reader skips an entry it does not understand and keeps the rest.

The list is what `codemode.search` would show the same caller on the same route,
read only for a caller that has only `lab:read`. Left out are Labby's own
services, the entry tools of further Labbys, and the snippets that ship with
Labby. It is empty when Code Mode is off, since `tools/list` then has every tool,
and on a route that does not offer tools. A Labby that links to one of those lists
its tools to others as those of an ordinary upstream.

A list of more than 5,000 entries, or more bytes than one response may have, is not
taken at all: a part of it would look complete. The asker keeps the list it had and
reports why.

## Calls

A call is an ordinary `tools/call` named `<namespace>::<tool>`, as listed, with
`_meta["ai.dinglebear.labby/linked"] = { "hops": n, "readOnly": true }`. `n` counts
the links the call went through. `readOnly` is there when the call comes from a run
that may only read; the linked Labby then refuses a tool that is not read-only
there, whatever the credential of the link allows, and passes it on. Input
requests, progress, cancellation, MCP Apps metadata, errors and tasks are those of
`tools/call` and pass through every hop.

The marker grants nothing. Apart from `readOnly`, which takes away, it only says
that the name is one from the list. The linked Labby resolves it with the caller's
own identity and route, and refuses what a `codemode` run by that caller could not
call. A name without the marker stays hidden while Code Mode is on.

A snippet runs on the Labby that has it, through that Labby's `codemode` tool, so
it uses the tools and permissions the caller has there. That call carries the
marker too, and what the snippet calls counts on from its `hops`.

## Names

The near Labby shows a namespace under the name the linked one uses. The name is
taken when it is one of

- a configured upstream of the near Labby, also a disabled one
- a namespace that Labby itself uses, such as `labby`, `state` or `git`
- a namespace behind another link
- one that starts with the name of an upstream here and a dot, such as
  `main.tracker` behind a link that is not `main`

It is then shown as `<link>.<namespace>`, for example `main.tracker`. That longer
name always works, and no other link can take it. What is configured on the near
Labby wins, and Labby never guesses between two.

A link keeps its names while it is away, so a short name does not come to mean
another server then. While a link has yet to give its first list, everything behind
the others is shown under the longer name. A link that was not reached since this
Labby started has no names yet.

Snippets follow the same rule. `codemode.run("parts")` runs the local snippet
when there is one, and `codemode.run("main.parts")` the one on `main`.

## Loops and chains

- An asker adds its instance id to `via`. A Labby that finds its own id there
  answers with an empty list, and leaves out entries whose `path` leads back.
- A call that went through more than 8 links is refused, also when snippets on the
  way made some of them.
- A Labby that answers another one waits 3 seconds at most for its own
  upstreams, and under a second for its links. It then answers with what it has
  and sets `partial`.

## Prompts, resources and skills

These use the ordinary list methods. A Labby marks `prompts/list`,
`resources/list`, `resources/templates/list` and `skills/list` to a linked Labby
with `_meta["ai.dinglebear.labby/linked"] = { "hops": n, "via": [ids] }`, where `via`
holds the Labbys that wait for the answer. The one that answers

- asks no Labby in `via`, and leaves out what is behind one
- takes the prompts and resources of its other links from its cache. One that it
  never listed is waited for a quarter of a second
- asks its other links for templates, and for prompts and resources that it has
  no cache for because the link signs in with OAuth, with its own id added to `via`
- waits at most 3 seconds for its upstreams to connect before it lists prompts

A row from behind a link carries `_meta["ai.dinglebear.labby/linked"] = { "path": [ids] }`,
the Labbys it is behind, nearest first, in an answer to a Labby. Agents do not see
it. Nothing asks an upstream with `proxy_prompts = false` for prompts.

## Waiting

The near Labby keeps each list per link and caller for 30 seconds, then serves
the old one while it asks for a new one. A read-only run does not call a tool by an
old list. Only the first list is waited for, or one that has been failing for a
minute: at most 5 seconds in all to search, and 10 for a call. A call to
`<link>.<namespace>` waits for that link alone.

When the linked Labby is down, its tools leave the search results, everything else
goes on as usual, and a call to one of them says which link could not be reached.
Search shows at most 8 MiB of descriptors from behind links. The smallest links go
first.
