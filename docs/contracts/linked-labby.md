---
title: "Contract: Linked Labbys"
created: "2026-12-29"
updated: "2026-12-29"
---

# Contract: Linked Labbys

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
`ai.dinglebear.labby/linked` with `{ "list": true }` in its server capabilities.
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
| `revision` | digest of the whole list |
| `unchanged` | `true`, with no entries, when `revision` is still current |
| `partial` | some upstream was still connecting; ask again soon |
| `maxProgrammaticResponseBytes` | what a `codemode` call here may ask for |
| `entries` | see below |
| `nextCursor` | present when there is more |

An entry is one of

- `{ "kind": "tool", "namespace", "tool", "path" }`, where `tool` is the MCP tool
  descriptor under its own name
- `{ "kind": "snippet", "name", "description", "tags", "inputs", "path" }`

`path` holds the instance ids of the further Labbys that the entry is behind. A
reader skips an entry it does not understand and keeps the rest.

The list is what `codemode.search` would show the same caller on the same route,
read only for a caller that has only `lab:read`. Left out are Labby's own
services, the entry tools of further Labbys, and the snippets that ship with
Labby. It is empty when Code Mode is off, since `tools/list` then has every tool,
and on a route that does not expose tools.

## Calls

A call is an ordinary `tools/call` named `<namespace>::<tool>`, as listed, with
`_meta["ai.dinglebear.labby/linked"] = { "hops": n }`. `n` counts the links the
call went through. Input requests, progress, cancellation, MCP Apps metadata,
errors and tasks are those of `tools/call` and pass through every hop.

The marker grants nothing. It only says that the name is one from the list. The
linked Labby resolves it with the caller's own identity and route, and refuses
what a `codemode` run by that caller could not call. A name without the marker
stays hidden while Code Mode is on.

A snippet runs on the Labby that has it, through that Labby's `codemode` tool, so
it uses the tools and permissions the caller has there.

## Names

The near Labby shows a namespace under the name the linked one uses. The name is
taken when it is one of

- a configured upstream of the near Labby, also a disabled one
- a namespace that Labby itself uses, such as `labby`, `state` or `git`
- a namespace behind another link

It is then shown as `<link>.<namespace>`, for example `main.tracker`. That longer
name always works. What is configured on the near Labby wins, and Labby never
guesses between two.

Snippets follow the same rule. `codemode.run("parts")` runs the local snippet
when there is one, and `codemode.run("main.parts")` the one on `main`.

## Loops and chains

- An asker adds its instance id to `via`. A Labby that finds its own id there
  answers with an empty list, and leaves out entries whose `path` leads back.
- A call that went through 8 links is refused.
- A Labby that answers another one waits 3 seconds at most for its own
  upstreams, and under a second for its links. It then answers with what it has
  and sets `partial`.

## Waiting

The near Labby keeps each list per link and caller for 30 seconds, then serves
the old one while it asks for a new one. Only the first list is waited for, at
most 5 seconds. When the linked Labby is down, its tools leave the search
results, everything else goes on as usual, and a call to one of them says which
link could not be reached.
