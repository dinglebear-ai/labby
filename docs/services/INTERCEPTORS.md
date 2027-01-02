---
title: "Check calls on the way (interceptors)"
created: "2027-01-01"
updated: "2027-01-02"
---

# Check calls on the way (interceptors)

An interceptor looks at a call before it goes out, or at the answer before it comes back. It can
check it, change it or record it. For example, one can take email addresses out of what your agents
send, or stop a call that you don't allow.

**This is experimental and off by default.** It follows the draft
[SEP-2624](https://github.com/modelcontextprotocol/experimental-ext-interceptors)
at commit `5ce90487d0b4`, which can still change.

The interceptor itself lives on one of your MCP servers. Labby calls it there, has none of its own, and
tells apps nothing about them. There is no Rust SDK for the draft yet; servers can be
written with its TypeScript, Python, C# or Go SDK.

## Turn it on

```toml
[mcp.extensions.interceptors]
enabled = true
# total_timeout_ms = 15000     # all checks and changes of one request or answer

[[mcp.extensions.interceptors.use]]
server = "guard"               # name of the [[upstream]] that hosts it
name = "pii-redactor"          # its name on that server
# only_servers = ["github", "labby"]   # default: everything
# mode = "audit"               # run it, but let it block and change nothing
# fail_open = true             # go on when it is broken or too slow
# timeout_ms = 5000            # recorders default to 30000
# priority = { request = -10, response = 10 }   # or one number; lower is first
# hooks = [{ events = ["tools/call"], phase = "request" }]   # fewer than it declares
# config = { patterns = ["email"] }    # sent with every call; no secrets
```

**Only the interceptors you list here run.** A server that offers others sees nothing. What you set here counts
before what the interceptor says about itself, except that `hooks` can only make it smaller. Saving the file applies the change.

`labby` in `only_servers` stands for Labby's own tools, prompts and resources.

## Which calls it sees

| | Direct calls | Code Mode |
| --- | --- | --- |
| Connected servers' tools (`tools/call`) | yes | yes, each call in a script |
| Labby's own tools (`tools/call`) | yes | yes, and the `codemode` run itself |
| Prompts (`prompts/get`) | yes | yes |
| Resources (`resources/read`) | yes | yes |
| Changes of resources (`resources/write`, `resources/delete`) | yes | yes |

MCP's interceptors have no event for a change of a resource, so they see it as a
`tools/call` with the method as its name and its parameters as `arguments`. In Code
Mode, deleting a Stash file is a call of `stash`. A search for words in resources
counts as a read of each file it shows an excerpt of: for the Stash the interceptor
sees the excerpt, for a connected server the whole file. A file that it refuses is
not in the result. A skill in a prompt counts as a read of its file, too.

It doesn't see:

- lists (`tools/list` and the like), subscriptions, and `sampling`,
  `elicitation`, `roots` and `llm/completion` events. An interceptor that asks
  for these still runs for the events above;
- skills methods, such as `skills/get` and `codemode.getSkill()`. Reading a file
  of a skill is covered, also with `codemode.readSkill()`;
- events, `completion/complete` and other methods that Labby passes through;
- the contents of files that Labby sends along with a call, such as
  `{artifact: id}` or `{stash: id}` in Code Mode. Interceptors see the call, but
  not the bytes;
- calls of `openapi::`, `state::` and `git::` in Code Mode, which reach no MCP
  server. An interceptor that must stop a secret from leaving does not see
  `openapi::` requests;
- JSON-RPC errors from a server. A tool result with `isError` is covered;
- questions a server asks the user during a call, and the answers to them;
- protected routes that forward to a backend without Labby's MCP server;
- Labby's command line and web API, except tools started from the command
  palette. They are also the way to fix a setup whose interceptor blocks the
  `gateway` tool.

Labby finds out who serves a `ui://` widget or a `skill://` file only while
reading it. Every listed interceptor covers those reads, whatever `only_servers`
says. So it is for tools, prompts and resources behind a linked Labby.

Servers that each person signs in to (OAuth) can be covered, but cannot host
interceptors.

## Order

For a call to a connected server Labby changes the request, checks it, tells the
recorders and sends it. It checks the answer, changes it and tells the recorders.
For Labby's own tools the order of changing and checking is the other way
round, as the draft asks for what comes in and what goes out.

Changes run one at a time, by priority and then name. Checks run together. If
one part refuses or fails, nothing of that phase applies.

An interceptor gets the request as `{name, arguments}` or `{uri}` with the
server's own names, or the result object. The draft's prose wraps requests in
`{method, params}`, but its SDKs send the bare form. `context` carries a
timestamp, the trace id and a redacted tag of the caller. The server of the
intercepted call is in `_meta["ai.dinglebear.labby/interceptedServer"]`. Request
`_meta` is not shown.

A change must leave the tool name, prompt name or URI alone, and the result
valid. Data labels that a server put on its result stay.

## When one refuses a call, or breaks

A refusal reaches the app as JSON-RPC error `-32602` with the reasons in
`validationErrors` and kind `interceptor_refused`. Only severity `error`
refuses; a refusal without a severity counts as one.

An interceptor that fails, is too slow, answers wrongly, or is not found stops
what it covers with kind `interceptor_failed`, unless `fail_open` or audit mode is
set. If
Labby has never reached its server it does not know its events, so it stops all
of them unless `hooks` names some. Recorders never stop a call once Labby
knows that they are recorders; set `fail_open` on them to cover that first time
too. A server that takes longer than `timeout_ms` to start stops the calls until
it is up, so give a slow one more.

Labby reads a server's list of interceptors again about every minute, and at once
when the server's settings change. A change on the server itself can take
that long to apply, or up to five minutes if nothing used it meanwhile.

When an answer is held back, the tool has already run. The error says so
(`side_effects: possible`), because calling again can repeat its effects.

While something covers a tool's answers, Labby asks the server not to answer with
a background task, whose result would get past the interceptor. If it does so
anyway, the answer is held back. A `codemode` run that Labby itself turns into a
task is still covered. After a restart nothing can check the kept answers of
single calls, so while interceptors are on, the report of a run that was cut off says
how its calls ended and leaves their answers out.

## Recorders and your secrets

Recorders receive full arguments and results, which can hold secrets. Choose
what they cover with `only_servers` and `hooks`, and see to it that their server
deletes what it stores. A server gets at most three recordings at once and 64
wait, each no longer than the recorder's `timeout_ms`. Past that, and when a
recorder fails or Labby stops, a recording is lost and the call goes on, so do not
take recorders for a complete audit log.

With `LABBY_GW_UPSTREAM_MAX_IN_FLIGHT=1` a server gets one request at a time, so a
slow recorder then also holds up checks and tools on the same server. Host
recorders on a server of their own in that case.

Recorders hear of a call to Labby's own tools before Labby checks whether the
caller may make it, so they also see refused attempts.

Labby itself stores none of it: it logs which
interceptor ran and what it decided, and keeps counters until it restarts.

`gateway.interceptors.status` shows each listed interceptor, whether it
works, the settings that count for it, and its counters. It also names events it asked for that
Labby does not cover, and names in `only_servers` that fit no server.
