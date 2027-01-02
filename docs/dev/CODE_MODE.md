---
title: "Code Mode"
created: "2026-07-30"
updated: "2026-12-29"
---

# Code Mode

For advisory delivery, durable acknowledgments, identity scope, and operator
recovery, see [Agent Notifications](AGENT_NOTIFICATIONS.md).

Code Mode is the JavaScript execution surface behind the MCP `codemode` and
`codemode_read` tools. It lets an agent discover upstream MCP tools, inspect
compact docs, and run one async JavaScript function in a sandbox that can call
the tools allowed by that entry point.

Code Mode exposes upstream capabilities and Labby's own services. Labby's own
service routers (`gateway`, `snippets`, `stash`, `server_logs`, `doctor`,
`setup`, and the rest the caller may call) are the `labby` namespace:

```js
async () => {
  const help = await callTool("labby::snippets", { action: "help" });
  const servers = await callTool("labby::gateway", { action: "gateway.list" });
  return { actions: help.data.actions.length, servers };
}
```

Each `labby::<service>` call runs the same `tools/call` path as calling the
router directly, with the original request's own context. Route and loadout
scope, action allowlists, `lab:admin` gates, Stash's caller identity, and
destructive-action confirmation apply unchanged; a confirmation reaches the
person through the run's input broker like an upstream's `input_required`.
`codemode_read` reaches only routers annotated read-only. The namespace is
served when the caller may run `codemode` on a route that exposes Tools, has
no upstream allowlist, and is not Project-bound; Stash is listed only for a
caller with a verified identity on a native transport. A configured upstream
whose name resolves to `labby` keeps that namespace, and Labby's services then
stay off the Code Mode catalog.

Where the namespace is served, the routers leave `tools/list`. A client that
still calls `gateway`, `snippets`, `server_logs`, or `stash` directly keeps
working. Callers that cannot reach the namespace (for example `lab:read`
only) keep the routers listed. `server_logs` stays listed while its MCP App UI
is attached, because a host renders an app only from a top-level tool, and
`mcp_app` and the opt-in app tools (`codemode_ui`, Gateway Status, Add Server,
Settings) stay top-level for the same reason.

The synthetic `__in_process__<service>` peers stay discovery-only for
resources and prompts: they cannot carry a caller's verified identity, so no
native action is dispatched through them.

## Surface

Code Mode has two text MCP entry points with the same input shape:

- `codemode({ code })` is the full execution surface. It requires `lab` or
  `lab:admin` and may invoke write-capable or destructive upstream tools.
- `codemode_read({ code })` is the enforced read-only surface. It accepts
  `lab:read`, `lab`, or `lab:admin`. It exposes only upstream tools whose live
  MCP descriptor explicitly sets `readOnlyHint: true` and
  `destructiveHint: false`. An absent annotation or a descriptor with only
  `destructiveHint: false` is not proof that a tool is read-only.
  `[code_mode] read_tool_enabled = false` (or `labby code read disable`)
  removes this entry point: it leaves `tools/list` and the peer contract hash,
  direct calls fail with `unknown_tool`, and `lab:read`-only callers lose Code
  Mode. Use it on a single-operator gateway that never issues `lab:read` tokens.

The catalog checks the standard MCP annotations during discovery. The call path
checks the current live descriptor again immediately before dispatch. A changed
descriptor is rejected and must be rediscovered.

Withheld tools are reported, not silently dropped. When a `codemode_read` run
hides in-scope tools for lack of `readOnlyHint: true`:

- `codemode.search()` adds a `withheld` array (`namespace`, `tool_count`) and a
  `hint`. When the query names a withheld upstream, the hint explains the
  read-only gate. When a search finds nothing at all, the ordinary no-match
  hint stays first and the gate is mentioned only as a possible cause. A search
  whose `kinds` filter excludes tools never mentions the gate.
- `codemode.describe()` throws `kind: "forbidden"` with
  `reason: "read_only_withheld"` only when the named upstream has no visible
  tools in this run. A miss in a partly visible upstream (usually a typo) is
  `unknown_tool`, with a note that some of that upstream's tools are hidden.
- A direct `callTool` to a withheld tool rejects as `forbidden`.

Each tells the agent to use `codemode`, which requires `lab` or `lab:admin`, and
to reconnect the client with the `lab` scope if it only holds `lab:read`.

The old `trusted_read_only_tools` configuration field is retired. It remains
accepted so an existing config file still parses, but it has no effect anywhere:
neither catalog admission nor the execution gate reads it. `gateway.code_mode.set`
warns and discards a non-empty value, and the field is never serialized back out,
so no surface presents it as a live control.

Read-only Code Mode admission therefore rests entirely on the upstream's own
`readOnlyHint` annotation, re-checked against the live descriptor immediately
before dispatch. There is no second, operator-held allowlist. An upstream that
mis-annotates a mutating tool as read-only exposes it to a `lab:read`-scoped
Code Mode caller, so trust in an upstream's annotations is part of the decision
to configure it.

The optional `codemode_ui` MCP App entry point has the same full execution
authority as `codemode`; it is not a read-only inspector shortcut. The full
entry points are annotated `readOnlyHint: false`, `destructiveHint: true`,
`idempotentHint: false`, and `openWorldHint: true`. `codemode_read` is annotated
`readOnlyHint: true`, `destructiveHint: false`, `idempotentHint: true`, and
`openWorldHint: true`.

For every entry point, the code runs as one async JavaScript function in the
sandbox. Discovery, focused compact docs, allowed upstream calls, fan-out,
filtering, and final result shaping all happen inside that same execution.

The approval-facing Tool descriptors include the enabled, route-scoped upstream
namespaces and their normalized operator hints. Names and hints come from the
current gateway configuration, are sorted and deduplicated, and therefore
change the descriptor when that configuration changes. Runtime health, tool
counts, and individual tool names stay out of the descriptor; discover those
inside the run with `codemode.search(...)` and `codemode.describe(...)`. The
8192-byte description cap applies after tool-specific suffixes are composed, so
no final Tool description can exceed the host-facing limit.

Inside the sandbox:

- `await codemode.search("GitHub pull requests")` searches the reduced
  in-execution capability catalog and includes compact intrinsic safety facts
  when the live descriptor supplies an unambiguous fact.
- `await codemode.search({ query: "review", kinds: ["tool", "snippet"] })`
  restricts lexical and semantic search to the requested catalog kinds. A single
  kind may be given as a string, or as `kind`. An unknown kind finds nothing and
  the `hint` names the valid ones.
- `await codemode.describe("github.list_pull_requests")` returns compact docs
  for an exact catalog target. Tool descriptions include `schema_status`:
  `complete` means the TypeScript parameter declaration is present; `unavailable`
  includes a structured `schema_error` and recovery guidance instead of silently
  omitting parameters. Type lookup uses the same run-scoped catalog snapshot that
  resolved the target. When recovery suggests a narrower top-level `upstreams`
  scope, pass the canonical namespace returned by discovery (for example
  `linear-notification-worker`), not the underscored JavaScript helper namespace.
- `await codemode.run(name, input)` resolves and runs a snippet
  inside the same sandbox runtime.
- `await codemode.github.list_pull_requests(params)` calls the generated helper.
- `await callTool("github::list_pull_requests", params)` calls the raw bridge.
- `await codemode.listResources("upstream-name")` lists that upstream's exposed
  MCP resources as `{ resources: [...] }`, including each exact read-ready `uri`.
- `await codemode.listResourceTemplates("upstream-name")` lists its URI patterns,
  and `await codemode.complete(target, { argument, value })` asks it for suggested
  values; see [Templates and suggested values](#templates-and-suggested-values).
- `await codemode.listEvents("upstream-name")` and
  `await codemode.pollEvents(name, { cursor, waitMs })` list and read MCP Events;
  see [Events](#events).
- `await codemode.readResource("stash://me/files/<id>")` reads a File Stash file as
  the caller, wherever `labby::stash` can be called; see
  [File Stash](../services/STASH.md#looking-at-a-picture-and-reading-any-file).
  To pass the file to a tool, do not read it: put `{ stash: "<id>" }` where the
  tool takes a file, or `{ stash: "<id>", as: "base64" | "text" }` where it takes
  the contents as a string; see
  [Stash files as tool arguments](../surfaces/MCP.md#stash-files-as-tool-arguments).
- `await codemode.readResource("lab://upstream/<name>/<uri>")` reads an
  upstream MCP resource and returns its normal `ReadResourceResult` object.
- `await codemode.statResource(uri)`, `codemode.listDirectory(uri, { cursor })`,
  `codemode.searchResources(uri, { glob, query, cursor })`,
  `codemode.writeResource(uri, text, { ifMatch })` and
  `codemode.deleteResource(uri, { ifMatch })` use the experimental
  [filesystems extension](../surfaces/MCP.md#filesystems-extension-experimental) on
  `stash://me/...` and `lab://upstream/<name>/<uri>`. They fail with `not_found` while
  it is off. A write takes `ifMatch` or `ifNoneMatch: "*"` and fails with `conflict`,
  naming the current revision, when the resource changed. Instead of text it takes
  `{ text | blob, mimeType }`. A listing or search has more while it returns a
  `nextCursor`, even when its page is empty. Deleting a Stash file asks the person, like
  `stash.delete`, and fails with `confirmation_required` if they have not said yes. Writes and deletes count as tool calls, appear in the
  run's trace, and are refused in a read-only run.
- `await codemode.getPrompt("prompt::<upstream>::<name>", args)` resolves an
  exposed MCP Prompt through the same exposure and OAuth-subject policy as the
  native prompt surface.
- `await codemode.request(upstream, method, params)` calls a method of an MCP
  extension that Labby doesn't implement; see
  [Extension methods](#extension-methods).
- `await codemode.listSkills()` lists caller-visible Agent Skills from the
  canonical Skills registry.
- `await codemode.getSkill("skill://...")` fetches one authorized Skill
  entry, and `await codemode.readSkill("skill://...")` reads its verified
  manifest-bound content.

### Extension methods

`codemode.request("server", "foo/do", { ... })` sends one request of an
extension, or of an `experimental` key, that the named server declares, and
returns the server's result object. It follows the rules of a direct extension
request (see [Upstream Extensions](../surfaces/MCP.md#upstream-extensions)): the
caller's own sign-in where the server needs one, and execution rights. It is
refused in `codemode_read`, in a run limited to certain tools, and for a server
outside the run's scope. Methods of the protocol itself (`tools/call`,
`resources/read` and so on) and of extensions Labby implements are refused too;
those have their own helpers.

The server may change something, so a request counts toward the run's call limit
and appears in its trace as `__lab_internal::extension_request`, unlike Labby's
own helpers. A run that fails after one reports that it may have had effects.

A script speaks for itself, so the server is told only that the extension of
this method is supported, with empty settings, and nothing about the person's
app. Two things can't work here. The server can't ask a question: a result that
asks for input becomes `input_required_unsupported`. And a script can't receive
the extension's notifications, because a run has nothing that listens; an app
does that with `subscriptions/listen`.

For a server behind a linked Labby, use the name that the run knows it by. A
server behind two or more links can't be reached this way.

### Identical runs at the same time

Every `codemode` and `codemode_ui` call executes on its own. Those entry points
may write, so five identical "add one" calls sent together make five additions
and return five different `execution_id` values. The decision follows from what
the entry point is allowed to do, not from the script: a script that only reads
still gets its own run when it is sent to `codemode`.

Identical `codemode_read` calls that overlap in time share one execution. The
first one runs; the others wait and receive its result with the same
`execution_id`. Cancelling one request never ends another: when the request
whose run is shared is cancelled or its client goes away, one of the waiting
calls runs the code next, under its own `execution_id` and with its own full
time limit, and the rest wait for that one. Sharing spares runners and upstreams a retry storm, and it is
safe because the run can only reach verified read-only tools. Two calls are
identical only when the code, `upstreams`/`tools` filters, route, caller,
response budget, and ability to answer input requests all match, and only when
neither carries a grant issued for that one request. An authenticated HTTP
request on a route that exposes Skills carries such a grant, and
unauthenticated HTTP requests have no common caller, so those runs are always
separate. In practice sharing applies to one stdio session of a standalone
`labby mcp` and to authenticated HTTP callers on a route that hides Skills.

Separate runs do not remove the limits that protect upstreams. Each upstream
serves at most 8 calls at once across all runs (`LABBY_GW_UPSTREAM_MAX_IN_FLIGHT`,
1 through 128); further calls queue. The wait does not count against a call's
request timeout: the run's own time limit ends it. A direct call, outside a run,
queues within its request timeout. The number of
live runner processes is bounded by `LABBY_CODE_MODE_POOL_SIZE` plus
`LABBY_CODE_MODE_POOL_MAX_OVERFLOW`.

While all runners are taken, a freed one goes to the waiting caller with the
fewest running. Runs of a client named in `LABBY_CODE_MODE_PRIORITY_CLIENTS` (VML by
default) go before all of these, and their calls before the others at each
upstream: a person waits for VML's pages while other clients' long commands fill
the line.

### Tool descriptions

MCP clients commonly display only the first ~2 KB of a tool description, so
`crates/labby/src/mcp/call_tool_codemode/description.rs` renders each entry
point in a fixed order:

1. A first line that says which entry point this is: read-only (`codemode_read`),
   write-capable (`codemode`), or the trace inspector (`codemode_ui`).
2. The code shape, the search → describe → call workflow, and the rules that
   cause most failures: reduce results, the default time/call/size budgets,
   `codemode.batch()` for fan-out, and returning caught errors so their
   `recovery.guidance` reaches the caller.
3. One example call built from a real, explicitly read-only upstream tool,
   because models copy examples verbatim. Its arguments are `"<name>"`
   placeholders for the first required parameters. Only upstream tool and
   parameter *names* are rendered, and only when they are identifier-like and
   at most 64 bytes; enum values and descriptions never are. Without such a
   tool, the example is a search-first run.
4. `## Upstreams`: one line per enabled, route-visible upstream with its
   `code_mode_hint`. The list is trimmed by whole lines under the 8 KB cap and
   ends with a pointer to `codemode.search()`.

Details the runtime already reports when they matter (error recovery
metadata, truncation markers, `describe()` declarations) are not repeated in
the description. The example tool is remembered for the current runtime config
generation, so health changes do not alter the descriptor contract hash or
invalidate `tools/list` cursors. It is taken from the first upstream in sorted
order with a live read-only tool, and that upstream keeps supplying it: another
upstream connecting later does not take over. The example therefore appears
once (a one-time `tools/list_changed`), resets on any config change, and is
dropped only when a healthy upstream shows the tool is gone or no longer
read-only.

### Capability catalog

Code Mode discovery is represented by a source-neutral `CatalogDescriptor`,
not a tool-specific descriptor. The stable catalog vocabulary is:

- `tool`
- `snippet`
- `resource`
- `prompt`
- `skill`
- `command`
- `subagent`

Command and subagent results come from caller-visible Artifact sources.

Resource and Prompt entries come from the gateway's cached snapshots, not a
live `resources/list` or `prompts/list` fan-out per run or per `search()`. An
upstream that has never been listed on its current connection gets a
single-flight warm-up, and the run waits at most 250 ms for it. Prompt
snapshots are re-listed on connect, on `prompts/list_changed`, and whenever a
client calls MCP `prompts/list`; a failed warm-up is not retried for one
minute. Prompt metadata degrades per upstream: an upstream whose listing was
rejected is omitted without hiding other upstreams' prompts. OAuth
subject-scoped prompts are still discovered live for the caller's subject.

Resource, Prompt, and Skill descriptors are metadata-only catalog entries: they
never become callable Tools and do not acquire Tool schemas. Progressive
disclosure uses explicit retrieval APIs instead. Resource helpers point to
`codemode.readResource(uri)`, Prompt helpers to
`codemode.getPrompt(id, args)`, and Skill helpers to
`codemode.getSkill(uri)`. `codemode.describe(...)` stays metadata-only
and returns the namespace/name/helper/tags needed to continue without guessing.

Code Mode initializes Skill hints from the caller-authorized first-party
catalog generation. Bootstrap does not refresh upstream Skill catalogs.
Query-driven `codemode.search()` and explicit `codemode.listSkills()`,
`codemode.getSkill()`, and `codemode.readSkill()` retain remote discovery and
access checks. Ready local search results survive an incomplete remote source;
coverage reports identify which sources did not finish.

Catalog membership is discovery metadata, not authorization. Tool execution is
still checked against the current `ToolScope` at dispatch time, and a
`kinds` search filter only narrows results. It never grants a capability.
Semantic embeddings are built over the rendered catalog generically, and
semantic ranking applies the same visibility and kind filters as lexical
search.

Search orders results by the stronger of two signals, each between 0 and 1. The
lexical one is the share of the query an entry contains, where a rare word counts
for more than a common one and a name for more than a description. The semantic
one is the entry's place between the last and the best of the 50 closest entries.
It counts for less when the closest entries hardly differ or none is near.
Agreement of both adds a little, and an entry whose name or path is the query
comes first. `[code_mode.semantic_search]` `blend_weight` caps the semantic
signal: `0` ignores it, the default `0.5` puts the best semantic match just under
a complete lexical one, and from about `0.56` they count the same.

For optional local decision ranking, configure semantic search with a Qwen3
embedding endpoint and set `LABBY_CODE_MODE_D1_PORT` to the port of a trusted
local llama.cpp System One server running Liquid d1. Restart the gateway.
The port is read once. Leave it unset to retain the original search behavior.

In this mode, exact visible tool names and discovery paths skip inference.
For other searches, documents include discovery paths and short descriptions, and
the query includes a retrieval instruction. The gateway sends the query and
up to 20 already-visible candidate labels to `127.0.0.1` over HTTP. It does
not send schemas, credentials from the gateway configuration, or tool results.
Treat the query and descriptions as sensitive. The model can only reorder
the shortlist. It cannot invoke tools. The lexical blend and exact-match
priority still apply. Busy, unavailable, malformed, or abstaining responses
keep the embedding order. The request timeout is 300 ms, with one inference
at a time and no redirects. To disable it, unset the port and restart.

Resource reads use the same route and caller scoping as Code Mode tool calls.
Native `ui://` widget and `a2ui://` layout resources are also supported when the owning
upstream is visible to the current run.

Discover resource URIs instead of constructing them from tool identifiers:

```javascript
const { resources } = await codemode.listResources("docs");
const skill = resources.find(resource => resource.name === "docs/skill");
if (!skill) throw new Error("The required skill was not listed");
return await codemode.readResource(skill.uri);
```

Use the configured upstream name, not its sanitized JavaScript namespace.
`upstream::tool` identifies a tool, not a resource. Resource discovery connects
the selected upstream lazily and uses the caller's scope, resource exposure
policy, and OAuth subject. It does not connect unrelated upstreams. Listing
uses the native MCP listing bounds and failure behavior; an empty list is not
proof of provider health. Resource reads still enforce access at call time. For
OAuth upstreams, discovery and reads require a non-empty caller OAuth subject;
a missing subject fails closed before opening a subject-scoped connection.

### Templates and suggested values

Some servers list URI patterns (resource templates) instead of every resource.
Many can also suggest values for a pattern's variable or a prompt's argument.

```javascript
const { resourceTemplates } = await codemode.listResourceTemplates("github");
const template = resourceTemplates.find(t => t.name === "github/repo").uriTemplate;
// "lab://upstream/github/repo://{owner}/{name}"
const { values } = await codemode.complete(template, {
  argument: "name", value: "lab", arguments: { owner: "jmagar" },
});
const uri = template.replace("{owner}", "jmagar").replace("{name}", values[0]);
return await codemode.readResource(uri);
```

- `arguments` holds the variables that already have a value. The answer is the
  MCP completion: `{ values, total?, hasMore? }`, with at most 100 values.
- For a prompt, pass its `getPrompt` ID, `prompt::<upstream>::<name>`, as the target.
- Both use the checks of the capability they belong to: a template those of
  listing that upstream's resources, a prompt those of fetching it. An OAuth
  upstream is asked as the caller. `expose_resources` does not filter templates,
  as on the native surface, and still gates the read.
- A failing upstream is an error here. The native `resources/templates/list`
  leaves it out instead, and never includes OAuth upstreams.
- A server that suggests nothing for a target answers with no values, or with
  `not_found` when it does not support suggestions at all. `ui://` templates have none.
- `codemode.listResourceTemplates("labby")` lists Labby's own: `stash://me/files/{file_id}`
  where the run may use `labby::stash`, and `lab://gateway/{name}/schema` for an
  unscoped admin or trusted-local caller.

### Events

A script can read [MCP Events](AGENT_NOTIFICATIONS.md#mcp-events), Labby's own
and those of upstreams, in batches:

```javascript
const { events } = await codemode.listEvents("ci");
const build = await codemode.pollEvents("ci/build.finished", { waitMs: 60000 });
return { events: build.events, cursor: build.cursor };
```

- `pollEvents` answers `{ events, cursor, truncated, hasMore }`. Without a
  `cursor` it starts from now. Pass the returned `cursor` in a later call, also
  in a later run, to go on from there. `arguments`, `maxEvents` and `maxAgeMs`
  are the `events/poll` fields.
- `waitMs` waits for the first event. Without it the answer comes at once.
  Connecting the server counts as waiting, and the wait ends at the latest 5
  seconds before the run's time limit. Labby reads the event again every second,
  or less often if its server asks for that (`nextPollMs`), and a last time when
  the wait ends. One `pollEvents` is one internal call, however long it waits.
- An event whose `delivery` has only `push` needs `waitMs`: Labby opens the
  server's stream for that time and returns what arrives up to 200 ms after the
  first event, at most 256 events or 1 MiB. This needs an upstream in relay mode.
- If the server fails during a wait, the error message holds the cursor to go on from.
  A wait that gets no answer at all ends with `timeout`, and the cursor it was given still holds.
- A `cursor` of `null` means the server cannot replay: the next call starts from
  its own "now". A wait for such an event uses the server's stream, and is
  refused with `invalid_param` if there is none, because it could miss events.
- `listEvents(upstream)` connects that upstream and fails if it cannot list.
  `listEvents()` covers the servers that are already connected and leaves out one
  that fails.
- The events of a server behind a linked Labby are named `<link>/<server>/<event>`
  and listed under the link's name.
- `webhook` is left out of `delivery`: a script has no address to deliver to.
- Scope applies as for resources: a run narrowed to some upstreams sees only
  their events, and Labby's own only where `labby::events` is in scope.
- Events belong to a signed-in MCP request. They are available where Labby's own
  services are ([native Labby actions](#native-labby-actions)) on the
  root HTTP route, also through the `labby mcp` bridge. A run from the CLI, on a
  protected or Project route, or by a caller with only `lab:read` gets `forbidden`.

### Local State And Git Providers

Unscoped admin/trusted-local Code Mode also exposes two local sandbox globals:
`state` and `git`. They are not upstream MCP tools and they do not grant host
filesystem or shell access. Route-scoped Code Mode runs do not receive these
globals, and neither does `codemode_read`. Hand-written
`callTool("state::...")` / `callTool("git::...")` calls are denied at dispatch
time on those surfaces. All paths are virtual workspace paths rooted inside
`$LABBY_HOME/code-mode-workspaces/`. Parameters use the documented JavaScript
names; result payloads preserve the existing serialized Rust field names where
those names are already part of the Code Mode contract.

V1 state methods:

- `state.readFile({ path })`
- `state.writeFile({ path, content })`
- `state.list({ path })` / `state.readdir({ path })`; use `"/"` or `"."` for
  the workspace root
- `state.glob({ pattern, limit })`
- `state.searchFiles({ pattern, query, limit })`
- `state.replaceInFiles({ pattern, search, replace, dryRun })`
- `state.planEdits({ edits })`
- `state.applyEditPlan({ planId })`

V1 git methods:

- `git.init({ cwd })`
- `git.status({ cwd })`
- `git.add({ path, cwd })`
- `git.commit({ message, authorName, authorEmail, cwd })`
- `git.log({ limit, cwd })`
- `git.diff({ path, cwd })`

When Git exits unsuccessfully, the call fails with kind `git_failed` and Git's
own explanation in `message`. That is its stderr when stderr holds a `fatal:` or
`error:` line. Otherwise it is stderr followed by stdout, because Git reports
some failures on stdout only: `git.commit` with nothing staged gives, for
example, `nothing to commit, working tree clean`. Credentials are redacted,
stdout lines naming reserved workspace metadata are left out, and an explanation
taken from both streams keeps only its last 16 KiB. If that leaves nothing,
`message` gives Git's exit status.

A git call whose output exceeds 64 KiB of stdout or 16 KiB of stderr fails with
kind `response_too_large` instead. Git may have finished its work by then, so
check with `git.log` or `git.status` before repeating a commit.

V2 state methods add:

- `state.appendFile({ path, content })`
- `state.exists({ path })`
- `state.stat({ path })`
- `state.mkdir({ path })`
- `state.rm({ path, recursive })`
- `state.cp({ from, to })` for files
- `state.mv({ from, to })`
- `state.walkTree({ path, limit })` / `state.summarizeTree({ path, limit })`
- `state.readJson({ path })`
- `state.writeJson({ path, value, pretty })`
- `state.hashFile({ path, algorithm: "sha256" })`
- `state.detectFile({ path })`
- `state.archiveCreate({ source, destination })` to a `.tar` destination
- `state.archiveList({ path, limit })`

V2 git methods add:

- `git.branch({ name, delete, list, cwd })`; omit `name` or pass `list: true`
  to list branches
- `git.checkout({ ref, create, cwd })`
- `git.remoteList({ cwd })` returns `stdout` and structured `remotes`
- `git.remoteAdd({ name, url, cwd })`
- `git.remoteRemove({ name, cwd })`
- `git.clone({ url, directory, cwd })`

Remote git URLs must be explicit `https://github.com/...` URLs without embedded
credentials. Labby does not inject hidden credentials or host git config into
Code Mode. Use `cwd` to run git commands inside a workspace-relative child repo,
for example after cloning into `directory: "repo"`. Clones are shallow
(`--depth 1`).

Git runs with `safe.bareRepository=explicit` and `core.fsmonitor=false`, and
with `GIT_CEILING_DIRECTORIES` set to the parent of the workspace root, so
repository discovery never leaves the workspace. A `cwd` whose ancestors up to
the workspace root contain `HEAD`, `objects`, and `refs` is refused with
`permission_denied` before git runs: such a directory is an implicit bare
repository whose config could run host commands. Git 2.38 or newer enforces
the `safe.bareRepository` fence; the layout refusal applies on any version. V2 does not expose `fetch`, `pull`, or `push`; those remote
mutation methods are deferred until Code Mode has an explicit transaction and
credential model for them.

### OpenAPI Provider (`openapi`)

`openapi` is a local provider for operations from operator-selected JSON specs.
[`labby-openapi`](../../crates/labby-openapi/README.md) extracts allowlisted
operation IDs, HTTP methods, and path templates with `serde_json` and owns the
guarded outbound HTTP. The Code Mode host supplies the registry and client.

**JS API.** Call operations through `openapi.call`; `codemode.search` does not
list them. The shim is available when the host has loaded a spec and the
execution passes the provider gate described below.

```ts
async () => {
  // openapi.call(label, operationId, params)
  const user = await openapi.call("vendor", "getUser", { id: "7" });
  return user;
}
```

`params` supplies path-template values, encoded as opaque path segments. The
remaining values form a JSON body for POST/PUT/PATCH or query parameters for
other methods. The credential is injected server-side after the sandbox
boundary and stays outside the JS snippet.

**Config.** Non-secret fields live in `config.toml`. A spec may use either a
process-global static credential from `.env` (`OPENAPI_<LABEL>_TOKEN` →
`Authorization: Bearer`, or `OPENAPI_<LABEL>_API_KEY` → the header named by
`api_key_header`, default `X-API-Key`) **or** `oauth_upstream = "<name>"` to
resolve an OAuth bearer token for the authenticated caller's `sub` at dispatch
time. Static credentials and `oauth_upstream` are mutually exclusive.
`base_url` is **mandatory**: the converter ignores the spec's `servers[]`.
Choose exactly one JSON source: `spec_url` for a guarded HTTPS fetch or
`spec_path` for an explicit local regular file. The host resolves configuration
and credentials; the OpenAPI crate loads the selected document. The allowlist
matches raw `operationId` strings exactly. Missing IDs and excluded operations
do not become callable.

```toml
[[openapi.specs]]
label = "vendor"
base_url = "https://api.vendor.example.com"
spec_url = "https://api.vendor.example.com/openapi.json"
oauth_upstream = "vendor-oauth"
allowed_operations = ["getUser", "listUsers"]
```

`vendor-oauth` must name an OAuth-enabled Labby gateway upstream. Labby resolves
its credential with the current caller subject using the same encrypted
per-`(upstream, subject)` store and proactive-refresh path used by normal MCP
upstream calls. The bearer never enters the OpenAPI registry, Code Mode proxy,
JavaScript source, call trace, or logs.

**Gate.** The mandatory deny-by-default operation allowlist and SSRF containment
always apply. Static/no-auth OpenAPI operations retain the unscoped
`lab:admin`/trusted-local boundary used by `state` and `git`. Operations that
explicitly configure `oauth_upstream` may be used by an authenticated unscoped
caller with Code Mode execution authority and a verified `sub`; missing-subject
and route/tool-scoped executions fail closed.

**SSRF containment.** The base URL is validated at load time with the canonical
`labby_primitives::ssrf` guard (https-only, rejects loopback / link-local /
RFC1918 / CGNAT / private-TLD). At request time the outbound client disables
redirects and proxies, forces `https_only`, resolves and validates every IP,
pins one validated address, and re-checks the connected peer IP. An absent or
mismatched peer address fails closed. After registry and credential checks,
each completed dispatch emits one structured event on success or failure:
`service`, `action` (operationId), `label`, `host`,
`method`, `status` (`ok`/`error`), `elapsed_ms`, plus `kind` on failure — never a
third-party response body, a query-with-auth, or a credential.

**Refresh.** Specs load once at process start, concurrently with a per-spec
timeout and a 4 MiB pre-parse size cap for remote and local sources. A spec that
fails to load is omitted with a WARN; valid configuration still permits
`labby serve` to reach ready. Invalid configuration, including missing or
ambiguous spec sources, fails boot. Registry warnings also report omitted specs
or operations at the load caps and allowlists with no matching operations.
There is no background refresh in v1.

**Deferred follow-ups (v1):** discovery-catalog integration (which would
re-introduce per-operation `input_schema`, per-op JS proxies, and operationId→JS
sanitization), background `ArcSwap` refresh, per-spec rate/concurrency caps, and
apiKey-in-query / apiKey-in-cookie injection (header-style only in v1).
Connection pooling across dispatches is also deferred: because `resolve_to_addrs`
pins the validated IP at client-build time, v1 builds a fresh pinned client per
request (no keep-alive reuse across calls). Pooling would require replacing the
per-call pin with a custom `reqwest::dns::Resolve` that validates every resolved
IP on a single shared client, keeping the post-connect peer re-check as the
TOCTOU backstop — a change to the SSRF-critical path deferred out of v1.

Example:

```ts
async () => {
  const matches = await codemode.search({ query: "GitHub pull requests", limit: 1 });
  const docs = await codemode.describe(matches.results[0].path);
  const pulls = await codemode.github.list_pull_requests({ state: "open" });
  return {
    docs: docs.path,
    open: pulls.items.map(pr => ({ number: pr.number, title: pr.title }))
  };
}
```

Use `codemode.batch([() => firstCall(), () => secondCall()])` for independent
calls. It returns `{ ok: [{ i, value }], failed: [{ i, error }], all_ok }`,
preserving original indices and structured recovery metadata. It also accepts
Promises; functions let it capture synchronous failures. It settles all jobs
but does not impose a concurrency limit. Bound the job list yourself. Raw
`Promise.all` rejects on the first failure without cancelling the other calls.

Synthetic Code Mode exposes the fixed Labby-owned entry points instead of raw
upstream tools. Discovery, schema inspection, tool calls, and intermediate
values stay inside one sandbox execution.

## Snippets

Snippet metadata appears in `codemode.search()` and `codemode.describe()` for
trusted-local or `lab:admin` callers. Snippets are listed as `kind: "snippet"`.
The example below needs no upstream tools. If the Labby home used by your Code
Mode gateway has no `hello-snippet` yet, create it there:

```bash
labby snippet add hello-snippet --code 'async ({ name = "world" }) => ({ greeting: "Hello, " + name + "!" })'
```

Then invoke it in Code Mode:

```ts
async () => {
  const result = await codemode.run("hello-snippet", {});
  await writeArtifact("greeting.json", JSON.stringify(result, null, 2), {
    contentType: "application/json"
  });
  return result;
}
```

`codemode.run()` lazily resolves snippet source through the host, then evaluates
`return await (<snippet-code>)(input)` inside the same QuickJS runtime as the
caller. The saved source stays on the execution plane: model-facing discovery
exposes only snippet metadata and the invocation helper, and execution responses
do not echo the resolved source. An invoking model therefore pays context for the
name, input schema/arguments, and returned result, not for the stored program on
every run. Source enters model context only when a caller explicitly reads, edits,
reviews, or authors it.

Saved-snippet `snippet test` / `snippets.test` uses offline fixtures by default;
real upstream execution requires `--live` / `live: true`. The fixture harness
supports `callTool()` and `codemode.batch()` in the production QuickJS runner,
with no live gateway access. See [Snippet development and testing](SNIPPET_TESTING.md)
for fixture matching, budgets, and the narrower mock helper surface.

A snippet can call `codemode.<upstream>.<tool>()`, `callTool()`, `writeArtifact()`,
and other snippets, bounded by the same Code Mode timeout plus per-run snippet
depth/count/byte budgets. Those byte limits are parser/sandbox/storage safety
limits, not an assertion that saved source must fit in the invoking LLM context.

`writeArtifact()` defaults `contentType` to `text/plain` when omitted or blank.
When provided, it must be a simple ASCII `type/subtype` media type, up to 256
bytes after trimming surrounding ASCII spaces.

Writes by trusted-local or authenticated callers are enrolled with an opaque
`artifact_id` in the receipt. A namespace- or tool-scoped (or non-admin) caller owns
its artifacts apart from the same subject's other scopes, so a narrower credential
never reads what a wider one wrote. A caller on a Team-bound route shares the
team's credential subject with every member, so its writes are not enrolled and it
cannot list or read artifacts. Use `codemode.readArtifact(id, { offset, length })` in later runs,
`codemode.artifactInfo(id)` for metadata/retention, and
`codemode.listArtifacts({ limit, cursor })` for owner-filtered pagination. It lists
what was written on purpose; `include_automatic: true` adds
[automatic copies](#automatic-response-artifacts), marked `automatic: true`.
Read offsets are UTF-8 byte offsets. Reads return at most 1 MiB in `content`,
with `next_offset` and `done`; aggregate chunks in the sandbox before parsing
large JSON. Each read verifies the entire file against its persisted size and
SHA-256. Metadata is stored separately in a reserved per-run directory and
pruned with the run. Subjectless remote callers have no retrieval enrollment and
fail closed. Binary content can be written with `writeArtifact(path, base64,
{ encoding: "base64" })`; `readArtifact` returns a base64 page (`encoding:
"base64"`, byte offsets) for non-UTF-8 content or when asked with
`{ encoding: "base64" }`. Artifact ids are also how a script passes files to tools
that take them, as `{ artifact: id }`, or as `{ artifact: id, as: "base64" | "text" }`
where the tool takes the contents as a string; File Stash files go the same way
as `{ stash: id }` (see [MCP files extension](../surfaces/MCP.md#files-in-code-mode)).

A caller with a File Stash also gets each written artifact there, in
[the agents' space](../services/STASH.md#the-agents-space). The receipt's `stash` has its
`file_id`, `uri`, `open_url`, `folder`, `display_name`, and `expires_at`. The option
`stash: { folder, expires_in_seconds }` chooses the place and keeps the file for good
unless it has a lifetime, `stash: true` asks for the usual place also where nothing is
kept by itself, and `stash: false` keeps no copy. The artifact is written first: when the
copy fails or takes too long (10 seconds when the script asked for it, else 3), `stash`
is `{ error: { kind, message } }` and the write still succeeds. In a hosted chat, the
chat keeps what it shows, and `stash` has that item's `artifact_id` with the same fields.
They are missing, and `message` says how to find the file, while it is still being saved.
With a `stash` option, the script's own copy is the only one. The copies are ordinary Stash files under its quota.

Unscoped admin/trusted-local callers can also use `codemode.listResources("labby")`
and `codemode.readResource(uri)` for `lab://gateway/servers`,
`lab://gateway/status`, `lab://gateway/limits`, and `lab://capabilities`.
Status, limits, and capability overview are also advertised on the root MCP
resource surface for admins. Effective limits include environment-resolved
call, result, and artifact budgets. Server instructions include a nonblocking
snapshot of current execution limits; read the resource to refresh that snapshot.

Snippet execution is admin/trusted-local only. Route-scoped Code Mode catalogs do
not expose user snippets, except the ones the route's Loadout lists in
[`snippets`](../guides/SKILLS_AND_LOADOUTS.md#loadouts-of-single-items). Host-side snippet
resolution repeats the permission check because discovery is not a security boundary.

Successful Code Mode executions return an `execution_id`. Admin callers can
promote the live process's retained source into a user snippet through the
`snippets` service:

```json
{
  "action": "snippets.promote",
  "params": {
    "execution_id": "01JEXAMPLE",
    "name": "gateway-summary",
    "description": "Summarize gateway health"
  }
}
```

MCP may elicit confirmation. The HTTP API dispatches after `lab:admin`
authorization, so its caller or operator must obtain explicit confirmation
before submitting the request. There is no promotion CLI, and `confirm` is not
part of the action payload.

Promotion source is deliberately ephemeral and live-gateway scoped. It is stored
only in memory, is evicted by retention limits, and disappears after restart,
deploy, or a different gateway process handles the promotion request. Promoted
source is written as plaintext executable snippet content under the user snippet
directory and may contain anything the original Code Mode source contained.

> **Persistence caveat.** Promotion writes the source **verbatim and unredacted**
> as a plaintext file on disk (`$LABBY_HOME/snippets/<name>.md`, subject to the
> process umask). If the original Code Mode source embedded a literal secret,
> token, or captured credential, that value is now persisted in cleartext and
> survives restarts until the snippet is removed. Promotion is `destructive: true`
> (MCP elicitation when available; HTTP callers must confirm out of band; there
> is no promotion CLI)
> precisely because it is a persistence action — do not promote sources that
> carry inline secrets; pass them through snippet `input`/params at run time instead.

## Tool IDs and Helpers

Upstream tool IDs use:

```text
<upstream-name>::<tool-name>
```

When an upstream is itself a Labby, the tools behind it have ids of the same
form under their own namespace, or under `<upstream>.<namespace>` when that name
is taken here. The `upstreams` filter takes these names too, and naming the link
includes everything behind it. See
[Linked Labbys](../services/UPSTREAM.md#linked-labbys).

`codemode` injects a runtime proxy generated from the live readable catalog, so
`codemode.github.search_issues(params)` calls the same bridge as:

```ts
callTool("github::search_issues", params)
```

Legacy `search` entries include both raw JSON Schemas and generated TypeScript:

- `schema` — input JSON Schema.
- `output_schema` — output JSON Schema when the upstream tool declares one.
- `signature` — one-line TypeScript call signature.
- `dts` — focused TypeScript declarations with JSDoc for that tool.

The `codemode.search` helper uses a reduced in-execution catalog (`kind`, `id`,
`path`, `namespace`, `name`, `helper`, `description`, `signature`, `tags`,
snippet `inputs`, and optional tool `safety`)
so normal runs do not inject full schema, output schema, dts payloads, or snippet
source. `safety.read_only` and `safety.destructive` are optional advisory facts:
unknown or contradictory facts are omitted, while explicit `false` hints remain `false`,
and snippets omit `safety` because they are composite programs. These facts do
not grant access, request approval, or replace the live descriptor and policy
checks immediately before dispatch. When a schema is missing or too complex for
the TypeScript emitter, generated signatures fall back to `unknown`.

Query-backed Skill search covers Labby-owned Skills and the Skills of
route-visible MCP upstreams. The whole search has a two-second deadline. When an
upstream misses it or cannot be reached, the matches already found are returned
with `incomplete: true` and `incompleteSources` naming `personal_labby`. Native
`skills/list` remains the caller-facing listing surface.

### Authenticated Web tool browser

The Gateway Admin UI exposes `/tools` for authenticated operators carrying
`lab:admin`. Its private `POST /v1/gateway/codemode/tools/search` and
`POST /v1/gateway/codemode/tools/describe` routes project the same live,
scope-filtered descriptors used by Code Mode without executing JavaScript or
calling an upstream tool. Search responses are capped at 256 KiB and describe
responses at 128 KiB; the browser reads response streams incrementally and
cancels them immediately when either cap is exceeded, including when a server
omits `Content-Length`. The static page contains no catalog fixture or tool
definition, and safety metadata remains advisory rather than dispatch authority.

### Native Labby actions

Labby's own service routers are the `labby` namespace (see the start of this
page). The Code Mode host also exposes
`__in_process__gateway::gateway.gateway.oauth.authorize` only when the personal
OAuth provider and the requesting caller's authority are available. This action uses the verified transport identity. The generic
`lab::*` action syntax is reserved. Only upstream names accepted by route
configuration can appear in a route's upstream allowlist.

## Catalog Freshness

Code Mode builds run-scoped discovery helpers from the gateway catalog.
The live path uses bounded refresh and published snapshots, with a rendered
catalog cache. The one-shot CLI path can also reuse a persisted, config-bound
non-OAuth tool catalog with bounded cold probing and negative-cache backoff
(`gateway/code_mode/catalog_cache.rs` and `manager/code_mode_runtime.rs`). These
caches do not grant execution authority; invocation rechecks current policy and
the tool contract. Semantic ranking is separate from this tool-metadata cache.

`gateway.reload` reconciles the configuration and may preserve the live pool
selectively or rebuild it. Upstream list-change refreshes and scoped discovery
can update metadata without restarting the process.

## Catalog Drift Diagnostics

When search results do not match live execution, check the layers in order:

1. Gateway runtime:

   ```bash
   labby server list --json
   ```

   Confirm the upstream reports the expected discovered tool count and is not
   carrying a tools-capability error.

2. Discover the configured upstream inside the intended Code Mode scope:

   ```ts
   async () => await codemode.search({ query: "<configured upstream>", kinds: ["tool"] })
   ```

   Retain the returned `id`, `helper`, and any withheld-tool diagnostics. A
   deployment-specific namespace or tool name is not a portable test fixture.

3. Inspect one returned target before testing a non-mutating call:

   ```ts
   async () => await codemode.describe("<id returned by search>")
   ```

   Follow `schema_status` and recovery metadata. Then call the exact returned ID
   with schema-valid parameters for an intended read-only operation. Successful
   description alone proves discovery, not execution.

4. Compare the caller's route, OAuth subject, read-only admission, and explicit
   `upstreams`/`tools` filters with the operator view. A hidden tool can be an
   intentional policy result. Refresh client discovery when its descriptors are
   stale; a reload or reconnect is not a substitute for correcting scope.

`codemode`, `codemode_read` and `codemode_ui` require `code`, a non-empty JSON
string. An absent or blank value returns `invalid_param` with
`code must not be empty`; `null` or any other JSON type returns `invalid_param`
with `code must be a string`. The envelope names `param` (`code`).

`codemode` accepts optional `upstreams` and `tools` arrays to narrow the per-run
capability set. When present, each filter must be a JSON array of strings; other
shapes reject with `invalid_param`, and so does an empty or whitespace-only
entry: dropping it would silently widen the run to every visible upstream. The injected proxy only
includes allowed tools, and direct `callTool` IDs outside the allowlist reject as
`unknown_tool`, naming the in-scope upstreams or listing the allowed tools.

Filter names fail closed: every `upstreams` entry, and the namespace of every
`upstream::tool` entry in `tools`, must name an upstream the caller can use or
a built-in provider namespace from
[`LOCAL_PROVIDER_NAMESPACES`](../../crates/labby-codemode/src/local_provider.rs).
Anything else rejects as `unknown_upstream` instead
of silently producing an empty run.

Upstream names match regardless of ASCII case and `-`/`_`/`.` separators,
because discovery renders a configured `claude-macpoo` as the JS identifier
`claude_macpoo`. The rule applies to `upstreams`, `tools`, `callTool` ids, and
`describe` for withheld tools. An exact name always wins. An alias matching
several usable names fails closed with `invalid_param` and lists them.

Every name lookup considers only upstreams the caller can use: enabled,
routable (priority above 0), and inside its route or capability scope. On a
protected route, "configured but outside this route" and "does not exist" get
the same `unknown_upstream` error, whose "Did you mean" suggestions or known-
upstream list come only from that usable set. An in-scope upstream that is
disabled — either `enabled = false` or a non-positive priority — is reported as
`unavailable`, asking the operator to enable it.
Requested names are echoed bounded to 128 bytes, and names longer than that get
no suggestions.

The proxy exposes each tool under its sanitized helper
(`codemode.claude_macpoo.get_issue`) and also under the raw names
(`codemode["claude-macpoo"]["get-issue"]`). A raw-name alias never replaces a
built-in helper or a sanitized key. An upstream named like a built-in `codemode`
helper gets a trailing underscore: one named `search` is `codemode.search_`.
Helpers and aliases are ordinary own properties, whatever the upstream or tool
is called: one named `constructor` or `__proto__` is called like any other.
When two tools of one upstream would share a sanitized helper, neither gets it,
and their `helper` is the call by ID: `callTool("<id>", params)`.
`codemode.search()` results include each tool's `helper`, and
`codemode.describe()` accepts a returned `path`, `id`, or `helper` exactly.

## Long runs as MCP Tasks

A client that uses MCP `2026-07-28` or later and declares the
`io.modelcontextprotocol/tasks` extension may receive a `CreateTaskResult`
from `codemode` instead of a `CallToolResult`:

- A run that finishes within `code_mode.task_after_ms` (default 2000) returns
  its ordinary result, byte-identical to a client without Tasks.
- A longer run returns a Task whose id starts with `labby:tooltask:`. Poll it
  with `tasks/get`; the completed payload is the same `CallToolResult` the
  inline call would have returned, including errors and the response budget.
- Before promotion, a request cancel stops the run. After promotion only
  `tasks/cancel` (or the TTL) stops it; cancelling a finished task returns
  `task already terminal`. `tasks/update` delivers answers to upstream
  prompts the run forwarded (see
  [Upstream input requests](#upstream-input-requests)).
- Handles are bound to the creating credential and route, advertise a
  10-minute TTL with a one-second poll interval. They are not listed by
  `tasks/list`. See [After a restart](#after-a-restart) for what outlives the
  gateway process.
- One owner may hold 16 promoted runs at once; further slow runs complete
  inline. All agents of one person share a credential and so count together,
  and a run that waits for an answer holds its place for up to half an hour.
  Runners have a limit of their own (66 runs, shared fairly between callers);
  16 keeps one owner to a quarter of it. Unauthenticated stateless HTTP runs
  always complete inline, because no later request could prove ownership of
  the handle.
- The caller's route Team credential and project transport binding are
  checked again at promotion; a lapsed caller gets a `forbidden` result and
  the run is cancelled.
- Set `code_mode.task_promotion = false` to keep every run inline.

## Progress during a run

A run reports what it is doing: the current `codemode.step`, the tool call most
recently heard from, and that server's own progress, for example
`Fetch PRs · github::list_prs 3/10 (page 3) · 1 more running · 4 calls done`.
Steps that are open together are all named (`Fetch PRs + Fetch issues`, at most
three), since a call is not tied to one of them. While a question is open the
line starts with who asks it: `github::merge is waiting for your answer`, or
`Labby is waiting for your answer` for one of Labby's own.

Only names, counts and the server's own message appear, never call arguments or
results. The server's message is redacted, cut to one line and shown in brackets
after the tool it belongs to, since it is that server's claim.

- **While the call is open**, a caller that sent a `progressToken` gets
  `notifications/progress`, over stdio and over HTTP, on every protocol
  version. The first comes after one second, changes come at most twice a
  second, and a run with no news repeats its last line every 10 seconds.
  `progress` is the seconds since the call began; there is no `total`, because
  a script's amount of work is unknown.
- **Over HTTP the first notification turns the answer into an event stream.**
  A run that ends within a second, or a caller without a token, still gets
  plain JSON.
- **Once the run is a Task** its call is answered and its stream is closed. The
  same line is then the task's `statusMessage`, refreshed twice a second for
  the client's next `tasks/get`, and ends as `Finished`, `Failed` or
  `Cancelled`. A task that outlives its `ttl` fails with its last line.
- **After an inline `input_required`** the answering retry reports the run if
  the retry sent a token of its own.
- A joined identical read-only run reports the run it joined.
- Progress never extends `code_mode.timeout_ms` or an upstream's request
  timeout.

What the script can do for it is name its work with `codemode.step(name, fn)`.
Labby's own services (`labby::*`) show as a running call without inner
progress. Snippets run with `codemode.run` are part of the same run, so their
steps show. A linked Labby reports the run inside it as that call's progress.
The HTTP API and the CLI do not report progress.

## After a restart

A script runs in one gateway process and cannot continue in another: its
JavaScript state is gone. Labby also never runs it, or one of its calls, a
second time. What outlives the process is the record of each run whose caller
holds a handle, a task id or a `requestState`, in
`$LABBY_HOME/code-mode-runs.db` (readable only by Labby's account):

- **The run had finished:** the handle returns its result as before. The result
  is on disk before the task shows `completed`.
- **The run was cut off:** `tasks/get` returns `completed` with an
  `isError: true` result of kind `run_interrupted`. Its `run` field lists
  `finished_calls` (with small answers, or the `artifact_id` of a large one),
  `uncertain_calls` (sent, outcome unknown), `unanswered_calls` (a person was
  asked and had not answered) and `unfinished_reads`. Arguments and answers in
  it are redacted and bounded, and a long report drops answers first and
  uncertain calls last. `recovery` says that running the script again is safe
  only when no call could have changed anything. A tool that ran and reported a
  failure counts as one that could.
- **A call was a task of a connected server:** that server may still work on it.
  The handle stays `working` until the server is done, and the report then has
  the call's real outcome. `tasks/cancel` asks the server to
  stop; the report then no longer waits for it.
- A question that was open is not asked again by itself, since the script that
  would use the answer is gone. An answer that arrives late is ignored.

Before a call that is not marked as read-only is sent, its record is on disk, so
a call that may have happened is not missing from the report. When that record
cannot be written, for example on a full disk, the call is not sent and fails
with `unavailable`. Runs that end before they get a handle write nothing.

While [interceptors](../services/INTERCEPTORS.md) are on, the report leaves out what
the calls answered.

Finished results are kept as the run returned them, for twice the task's TTL,
reports of interrupted runs for 24 hours. Only the signed-in owner can read
either, on the same route; a caller without sign-in (local stdio included) has no identity that lasts past
the process, so nothing is kept for it. A graceful stop first gives running
scripts 30 seconds to end. `LABBY_CODE_MODE_JOURNAL_DISABLED=1` turns the record
off together with the step journal.

## Tasks of connected servers

A connected server on MCP `2026-07-28` or later that has the
`io.modelcontextprotocol/tasks` extension may answer a script's call with a task
of its own. Labby declares the extension on such calls, waits for the task, and
gives the script the ordinary result; the script does not see a difference.

- Labby polls at the server's `pollIntervalMs` (default 1 s, kept within 0.1 to
  60 s). The wait counts against `code_mode.timeout_ms`, like any call.
- Questions of the task are forwarded as in
  [Upstream input requests](#upstream-input-requests), and each is asked once.
- When the run ends first, Labby sends `tasks/cancel`.
- After five lost polls in a row, or when the server no longer knows the task,
  the call fails with an error that leaves its outcome open. Labby never sends
  the call again. Any failure after the server took the task counts as one that
  may have changed something.

## Upstream input requests

An upstream tool called from a Code Mode script may answer with an MRTR
`input_required` result (MCP elicitation: a confirmation or a form). Labby
forwards that prompt to the MCP caller and returns the answer to the upstream
retry; the script sees only the upstream's final result. Labby adds a prompt of
its own for an upstream call in one case only, off by default: the call is
[marked as impossible to undo](#labels-and-calls-that-cannot-be-undone).

- **The wait does not count against `code_mode.timeout_ms`.** The run clock
  stops while a person is being asked *and* the runner reports that it is
  idle (blocked for a reply), so a script that keeps computing meanwhile
  still spends its own budget. Each wait is bounded by
  `code_mode.input_wait_ms` (default 30 minutes) instead. An unanswered prompt
  fails that call with `input_timeout`.
- **Tasks-capable clients (Claude Code).** A run that asks is promoted to a
  `labby:tooltask:` Task at once, whatever `task_after_ms` says. `tasks/get`
  reports `input_required` with the request, and the client answers with
  `tasks/update`. Such a task's TTL is 10 minutes plus twice `input_wait_ms`.
- **Other 2026-07-28 clients (Codex).** The `codemode` call itself returns
  `input_required` with an opaque `requestState`; the run keeps executing in
  the gateway. The client's retry of the same call with `inputResponses`
  delivers the answers and returns the next prompt or the final result.
  Prompts raised by parallel calls are batched into one round. A
  `requestState` is single use, bound to the creating owner and the exact
  call arguments, and expires after `input_wait_ms`; a presentation by anyone
  else cancels the run, and so does leaving a prompt unanswered past
  `input_wait_ms`. Parked runs live in process memory (16 per owner,
  64 in total). After a restart the retry gets the run's result or the report
  that [After a restart](#after-a-restart) describes.
- **Who can be asked.** The caller must use protocol `2026-07-28` or later,
  declare form elicitation, and be an owner a later request can be matched to
  (an authenticated HTTP caller, or stdio). Otherwise an upstream prompt fails
  the call with `input_required_unsupported`; the script can catch it.
- Request keys are namespaced per call and round (`cm<seq>.r<round>.<key>`, or
  `cm<seq>.t.<key>` for a question of a server's task),
  so parallel calls cannot collide and each key is used once per task. Labby's
  own question is `labby.cm<seq>.undo`.
- Client limits to keep in mind: Claude Code allows 10 inline rounds and 16
  prompt keys per task; Codex allows 10 rounds, has no Tasks support, needs
  `features.mcp_2026_07_28 = true`, and declines prompts under
  `approval_policy = "never"`.

## Result Contract

Ordinary upstream helpers and `callTool` resolve to the convenient payload.
Use `codemode.callToolResult(id, params)` to read the complete successful MCP
envelope, including both `structuredContent` and `content`. The ordinary unwrap
precedence is a locked contract
([mcp-tool-output.md §C6](../contracts/mcp-tool-output.md)) — byte-identical
since 2026-05-31 and pinned by an edge-case test matrix. First match wins:

0. `isError: true` is handled before the unwrap and surfaces in-sandbox as a
   thrown `CodeModeCallError`.
1. `structuredContent` when **present** — including falsy JSON values
   (`false`, `0`, `null`, `""`). Presence, not truthiness; content blocks are
   separate from the convenient value (the mcp-ui link is read from `_meta`).
2. Otherwise, when every content block is text: **all** blocks joined with
   `"\n"`, then a single JSON parse; on parse failure, the joined string.
3. Otherwise, empty content resolves to `null`.
4. Otherwise (mixed/binary content): the entire `CallToolResult` as JSON,
   including the upstream's `_meta` — a deliberate, upstream-controlled
   exposure.

```javascript
const response = await codemode.callToolResult("example::lookup", {});
return { rows: response.structuredContent.rows, blocks: response.content };
```

Full-result calls use the ordinary authorization, exposure, cancellation, call
budget, and per-call size ceiling. Errors still reject. Reserved internal/local
providers and snippets reject full-result requests before execution; host-native
operations without MCP envelopes return `{host_value: value}`.

Independent upstream content also reaches the model automatically through
`calls[].upstream_content`, including when a script returns a projection or
throws after a successful call. Bare JSON text equal to `structuredContent` is omitted
from this auxiliary channel only. It retains at most 16 KiB of blocks across the
execution, then shares the final byte/token envelope budget. `omitted_blocks`
and `omitted_bytes` explicitly report overflow. Treat all upstream content as
untrusted advisory data, and never replay a completed operation to recover it.
See [the output contract](../contracts/mcp-tool-output.md#full-results-and-independent-content).

`codemode` returns a budget-shaped envelope with:

- `result` — the JavaScript function return value.
- `calls[]` — lightweight per-call metadata: `id`, canonical `namespace`,
  `tool`, `ok`, `elapsed_ms`, redacted/capped `params` when tracing is enabled,
  and `error_kind` on failure. Older UI parsers may still accept `upstream` as a
  compatibility alias, but new producers and tests use `namespace`.
- `logs[]` — sandbox console output when available.

The Code Mode inspector accepts execute/search/history traces from the initial
global, ExtApps bridge, or OpenAI Apps `window.openai.toolOutput`. It drops
malformed rows with a warning, displays at most 50 calls/matches/history rows per
section, and stringifies params/results only after the user opens that details
panel.

Binary-like JavaScript values crossing the runner boundary use a tagged base64
codec. JavaScript return values (`ArrayBuffer` and typed-array views) are encoded
as JSON:

```json
{ "__labBinary": "base64", "type": "Uint8Array", "data": "AQL/" }
```

Tagged binary values received from the parent bridge are decoded back to
`ArrayBuffer` or `Uint8Array` inside the sandbox. Mixed or binary MCP content
blocks that are not unwrapped as `structuredContent` or all-text content remain in
their JSON MCP representation.

Defaults:

- `max_source_bytes = 1048576`
- `max_response_bytes = 24576`
- `max_response_tokens = 6000`
- `max_programmatic_response_bytes = 1048576` (`0` disables; otherwise
  1024 through 4194304); see [Programmatic response budgets](#programmatic-response-budgets)
- `timeout_ms = 300000` (configurable from 1 through 300000 ms)
- `max_calls_per_run = 512` (hard ceiling 2048); excess calls reject with
  `call_budget_exceeded` before dispatch
- `calltool_result_max_mib = 8`; an oversized individual result rejects with
  `result_too_large` before entering the sandbox, after upstream execution

The last two settings accept `[code_mode]` fallbacks, overridden by
`LABBY_CODE_MODE_MAX_CALLS_PER_RUN` and
`LABBY_CODE_MODE_CALLTOOL_RESULT_MAX_MIB`. Reserved `__lab_internal::*` requests
have a separate 32-call ceiling; snippet resolution is limited to 32 resolutions
and 1 MiB total resolved source per execution.

Tool IDs are limited to 1,024 UTF-8 bytes at both runner and host boundaries.
Oversized IDs reject before dispatch without retaining the supplied ID.
Serialized `callTool` params are limited to 8 MiB per call, checked by the
runner bridge and again by the host, and queued or in-flight calls may hold at
most 64 MiB of params per run; await earlier calls before issuing more.
`codemode.step` names are limited to 1,024 UTF-8 bytes. Each of these rejects
with a catchable `budget_exceeded` before dispatch and never echoes the payload. The host
trace is bounded to 4,096 rows and 4 MiB of serialized call records, including
artifact writes and rejected calls. Exhaustion returns `trace_budget_exceeded`
with the retained partial trace and cancels pending work. This host allocation
limit is separate from best-effort final envelope shaping.

After the internal-call ceiling, search and describe retain their documented
fallbacks. Resource, Artifact, Prompt and Skill operations return typed budget
errors instead of a successful search-shaped value.

### Programmatic response budgets

`max_response_bytes` protects an agent's context window. A program that
consumes the result itself, such as a dashboard running fixed read-only
scripts over a persistent `labby mcp` session, can request a larger envelope
for one `codemode` or `codemode_read` call. It sends the request in the
`tools/call` request metadata, not in tool arguments:

```json
{
  "jsonrpc": "2.0",
  "id": 7,
  "method": "tools/call",
  "params": {
    "name": "codemode_read",
    "arguments": { "code": "async () => ..." },
    "_meta": {
      "ai.dinglebear.labby/responseBudget": { "maxResponseBytes": 1048576 }
    }
  }
}
```

Rules:

- **Agents stay on the default.** A model chooses tool `arguments`; the MCP
  client program owns `_meta`. A caller that sends no request keeps
  `max_response_bytes` and `max_response_tokens` unchanged, and the tool
  schema is not changed.
- **The operator sets the hard maximum.**
  `code_mode.max_programmatic_response_bytes` (default 1 MiB) bounds every
  request. `0` turns requests off. The configured value must be `0` or
  1024 through 4194304 bytes. The 4 MiB ceiling keeps the complete MCP result
  (escaped text plus structured trace) under the 16 MiB JSON body limit of
  streamable HTTP clients, including the stdio bridge.
- **A granted request replaces the byte budget and lifts the token estimate to
  the same number**, so the agent-oriented token cap cannot truncate a program's
  result. Per-call `calltool_result_max_mib`, artifact, log, and trace budgets
  are unchanged.
- **Clear errors, no silent fallback.** A malformed value, a request below 1024
  bytes, a request above the maximum, or any request while requests are off
  returns an `invalid_param` error before execution. The envelope names
  `param` (`_meta.ai.dinglebear.labby/responseBudget.maxResponseBytes`),
  `max_allowed` (the operator maximum, `0` when off) and `default_bytes`.
- **Confirmation.** A successful result granted a budget carries
  `_meta["ai.dinglebear.labby/responseBudget"] = { "maxResponseBytes": N }`.
  An older gateway ignores the request and omits this key, so a program can
  detect support and fall back.
- A result larger than the granted budget is still truncated to a marker with
  an automatic artifact receipt, exactly as for agents.
- Identical concurrent `codemode_read` runs are shared only when they request the
  same budget.
- The stdio bridge forwards request `_meta` unchanged, so the daemon's
  configuration decides the maximum when `labby mcp` bridges to it.

This is a context-size control, not an authorization boundary. It grants no
new data or scope: the same caller could already read the full output through
artifacts or paginated reads. Unscoped admin callers can read the effective
maximum from `lab://gateway/limits` (`max_programmatic_response_bytes`).

### Final Result Shaping

Code Mode can optionally shape the final model-facing `result` of a successful
execution. This is disabled by default.

Ordering:

1. The sandbox finishes and returns the raw final value.
2. Labby applies the existing `__ui` compatibility unwrap.
3. Labby applies the configured final-result shaping policy.
4. Labby applies the envelope budget truncation.
5. MCP text JSON and `structuredContent` are built from the same shaped response.

This does not change values seen by sandbox code through `callTool()` or
`codemode.<upstream>.<tool>()`. It also does not add raw-result audit retention.
Use `writeArtifact()` when a snippet needs to preserve a large detailed payload.

The `truncate` policy bounds model-facing output; it is not a redaction policy
and must not be used to sanitize secrets.

Two distinct truncation markers exist, and structure survives both — nothing
is ever stringified-and-reparsed beyond the marker itself:

- **Envelope budget (always on, default path):** when the response exceeds
  `max_response_bytes`/`max_response_tokens`, the final `result` is replaced
  with an **object** marker carrying `truncated: true`, `original_size`,
  `original_tokens`, a bounded `preview`, `artifacts`, `next_action`, and, when the budget permits, an executable `resource_read_example`. Small budgets use concise recovery prose instead of the example and discard preview bytes first.
  Optional traced call parameters are discarded first, then log lines, oldest
  first. The marker replaces the result only when it still does not fit without
  them. Call identity/timing/error rows always remain. This is best-effort
  shaping: retained call metadata alone can exceed the configured envelope
  budget, and then a result that is within the budget by itself is kept too.
- **Shaping policy `truncate` (opt-in, non-`Off` policy only):** the final
  result becomes a single marker **string** prefixed
  `[code mode result truncated]` with a pretty-printed preview and a pointer
  to `result_shaping.warning`, which carries the same recovery guidance and
  resource-read example.

Final-result truncation happens at the outer sandbox boundary. Individual
`callTool()` values are not silently truncated or reshaped, but the per-call
result ceiling can reject them before they enter the sandbox. Such a rejection
does not undo upstream side effects; never blindly replay a mutation to recover
its output.

For an oversized resource, substitute its discovered URI in the marker's
`resource_read_example`. Return one chunk per execution, then set `offset` to
`next_offset` until `done` is true. Concatenate the decoded `chunk` strings in
order and JSON-parse the complete string to recover the resource envelope.
Offsets count JavaScript UTF-16 code units, not bytes. Each execution reads the
resource again; use a stable version and restart the read if it changes. Reduce
`length` if a chunk still exceeds the configured envelope budget.

The marker does not cache omitted output. Execution already happened, so never
rerun mutations merely to obtain smaller output. Prefer existing artifact
receipts or a separate read-only query for an operation's recorded result.

## MCP Apps (mcp-ui) widgets

An upstream tool can return a native MCP Apps (mcp-ui) widget by carrying
`_meta.ui.resourceUri` (a `ui://<upstream>/...` URI served as
`text/html;profile=mcp-app`). Inside `execute`, the unwrapped `callTool` payload
drops that envelope metadata, so a widget would otherwise collapse to plain JSON.

When a snippet calls a widget-bearing upstream tool, `codemode` surfaces the most
recent captured widget metadata on the final tool result. The caller can also
return an object with a `__ui` key to unwrap a specific payload shape while
rendering the captured widget:

```ts
async () => {
  const dashboard = await codemode.axon.status_dashboard({});
  return { __ui: dashboard };   // optional: render the widget; surface `dashboard` as the result
}
```

Semantics:

- **Last-wins.** The broker records the most recent widget-bearing upstream call
  during the run; that link is the one surfaced. If the final return value uses
  `{ __ui: <result> }`, `<result>` is unwrapped into the execute `result` field
  so the model still sees the payload.
- **Native URIs.** The widget's `ui://<upstream>/...` URI is preserved verbatim.
  The gateway routes a `resources/read` of that URI to the owning upstream peer
  via catalog reverse-lookup (it is **not** rewritten to `lab://upstream/...`).
  `ui://lab/code-mode/*` remains reserved for Labby's own Code Mode app resources.
- **Identical mirroring.** The execute `CallToolResult` carries the upstream's
  `_meta.ui` object verbatim, so the host renders the widget identically to a
  direct connector. The widget itself is driven by the `ui://` resource read, not
  by inline content, so the execute trace content is left intact.
- The `CodeModeExecutionResponse` gains an optional `ui` field when a
  widget-bearing upstream result was captured.
- **A2UI surfaces.** A call that draws an A2UI surface, from a trusted upstream or from
  the `a2ui` service, is captured the same way, under `a2ui` in the trace. Labby sends the
  surface's messages on the final result, not a link, and only to a client that draws
  A2UI. See [A2UI extension](../surfaces/MCP.md#a2ui-extension).

### Widget isolation in the Code Mode inspector

An external MCP host applies its own sandbox to a widget that it renders itself.
Labby's two inspectors apply these limits to a widget that they render.

The inspector page in `apps/web/app/mcp/code-mode/` treats the HTML of an
upstream `ui://` resource as untrusted content from that upstream:

- The iframe sandbox is `allow-scripts allow-forms`. There is no
  `allow-same-origin`, so the widget has an opaque origin and cannot read the
  console's cookies, storage, or DOM. Popups, downloads, and top-level
  navigation are not granted.
- A Content Security Policy is placed ahead of the upstream HTML:
  `default-src 'none'`, with inline script and style and `data:`/`blob:` media
  allowed. The widget cannot fetch, load remote scripts, images, or frames, or
  submit a form to another address. A widget that needs remote assets must
  inline them to render here; `_meta.ui.csp` domains are not honored.
- The widget runs in an inner frame, held by a document that Labby writes. That
  document's `frame-src 'none'` applies to every navigation of the inner frame,
  so a link, a refresh, or a script cannot replace the widget with a page from
  another address.
- These limits protect the console and the operator's browser. They do not make
  a widget's content private from its own upstream, and a Content Security
  Policy does not govern every browser feature. Do not type secrets into a
  widget.

The packaged inspector (`ui://lab/code-mode/*`, served to external MCP hosts)
renders a widget in the same two frames, with the same sandbox and the same
policy, except that the widget also reaches the outside domains that its resource
declares in `_meta.ui.csp`:

- `connectDomains` allows `https` and `wss` connections; `resourceDomains` allows
  remote scripts, styles, images, media, and fonts; `frameDomains` allows framed
  pages, and lets the widget's own frame open one. `baseUriDomains` is not
  honored. A widget that declares nothing loads nothing from the network.
- An entry counts when it is one origin such as `https://api.example.com` or
  `https://*.example.com`, optionally with a port. Every other entry is dropped:
  a bare wildcard or scheme, another keyword, a path, plain `http` or `ws`, an IP
  address, and `localhost`, `.local`, `.internal`, or `home.arpa` names.
- The external host's own policy still applies on top. Labby's inspector
  resources declare no outside domains for themselves, so a host that enforces
  that keeps a nested widget offline whatever the widget declares.

### Widget → host callbacks

While synthetic Code Mode is active, raw upstream tools stay hidden from
`tools/list`, including tools that carry `_meta.ui.resourceUri`. Upstream health
therefore cannot add or remove approval-facing callback actions. The advertised
MCP App actions are the fixed Labby-owned surface (`codemode_ui`, `mcp_app`, and
the configured Labby-owned admin apps), not raw upstream callbacks.

An upstream widget returned by a Code Mode execution can still render through
the native resource URI mirrored in the result. Rendering that resource does
not advertise its server's callback tools.

A rendered MCP App can call back to its server only through host
`callServerTool` / `tools/call`. Labby allows those callback calls through Code
Mode's raw-tool gate only when all of these are true:

- the requested tool is an exposed upstream tool, not a Labby built-in service;
- the upstream is routable and allowed by the current protected route scope;
- the same upstream exposes at least one MCP App UI tool;
- the requested tool is not destructive.

The callback exemption changes callability only. It does not put sibling tools
back into `list_tools`, so the model-facing surface remains collapsed.
Destructive sibling callbacks are refused with `forbidden` for callers who lack
Code Mode execute permission; a caller with execute permission may call them
directly with no separate confirmation step (see "Destructive tool calls"
below).

`LABBY_CODE_MODE_WIDGET_CALLBACKS=1` remains as a broader legacy operator bypass.
With that variable set, any known exposed non-destructive upstream tool may pass
the raw-tool gate while Code Mode is enabled. Leave it off unless a legacy widget
depends on callbacks that cannot be represented by the same-upstream MCP App
sibling rule.

## Error Contract

Tool errors reject with a JSON-encoded string that can be decoded in the sandbox:

```ts
try {
  await callTool("github::search_issues", {});
} catch (e) {
  let error;
  try {
    error = JSON.parse(String(e?.message ?? e));
    if (!error || typeof error !== 'object' || Array.isArray(error)) throw e;
  }
  catch { error = { message: String(e?.message ?? e), side_effects: "unknown" }; }
  // Inspect structured recovery guidance when present; otherwise investigate
  // before retrying an operation whose side effects are unknown.
  return { error };
}
```

Canonical error kinds:

| Kind | Bucket | Meaning |
| --- | --- | --- |
| `missing_param` | Fix and retry | Required input was absent. |
| `invalid_param` | Fix and retry | Input shape or type is invalid, including non-object upstream params. |
| `invalid_code_mode_id` | Fix and retry | Code Mode tool id parsing failed; valid ids are `<upstream-name>::<tool-name>` only. |
| `validation_failed` | Fix and retry | Nested schema validation failed. |
| `unknown_tool` | Fix and retry | Tool id is unknown or outside this run's route scope. |
| `unknown_action` / `unknown_subaction` | Fix and retry | Action id is not exposed by the upstream dispatcher. |
| `route_scope_denied` | Terminal | Protected-route policy denied the upstream/tool. |
| `forbidden` / `permission_denied` | Terminal | Caller lacks permission, including destructive tool execution permission. |
| `path_traversal` | Terminal | Path-safety checks rejected a workspace or artifact path. |
| `quota_exceeded` / `budget_exceeded` / `call_budget_exceeded` | Retry with smaller work | Workspace, response, call fan-out, `callTool` params (8 MiB per call / 64 MiB pending per run), or step-name (1,024 bytes) budget was exceeded. |
| `trace_budget_exceeded` | Reduce work and verify outcomes | Host call-record count or serialized byte capacity was exhausted; the execution stops with its retained partial trace. Pending work is canceled and prior mutations may have completed. |
| `internal_call_budget_exceeded` | Retry with fewer internal operations | The internal Resource, Artifact, Prompt or Skill operation ceiling was exhausted before that operation dispatched. |
| `result_too_large` / `artifact_too_large` | Retry with smaller output | Returned value or artifact exceeded configured caps. |
| `timeout` | Retry with smaller work | The live QuickJS runner wall-clock backstop interrupted execution. |
| `rate_limited` | Retry later | Upstream or host-side rate limit was hit. |
| `network_error` / `server_error` / `decode_error` / `upstream_error` | Inspect retry metadata and verify outcome | Retry unchanged only when `side_effects` is `none_expected` and `recovery.same_arguments` permits it. Otherwise verify the outcome or idempotency first and follow `recovery.guidance`. An error that starts with `Error: out of memory` means the script, or the result it returned, did not fit in the 80 MiB JavaScript heap: do less work per run. It is usually a `server_error`; when another error ended the run, the message names both and the error keeps its own kind. `catch` and `finally` blocks around it do not run. Unknown structured upstream-local kinds are returned as `upstream_error` without poisoning upstream health. |
| `auth_failed` / `oauth_needs_reauth` | Reauthenticate | Upstream credentials are absent or rejected. For a server with a sign-in, Labby first asks the person with a link where the app can show one, pauses the run budget until they are back, and repeats the call once. A script sees this error only when that was not possible or did not help. `message` then says what to do, and `diagnostics.sign_in_url` holds the link if there is one. |
| `snippet_not_found` | Fix and retry | Requested snippet name does not exist. |
| `internal_error` | Bug or unsupported state | Unexpected host/runner failure. |

The recovery envelope takes precedence over these short bucket labels. A
timeout or result-size failure can happen after an upstream mutation completed;
inspect `side_effects` and verify the outcome before retrying smaller work.

`code_mode_fuel_exhausted` is **not** emitted by the live runner. The former
Wasmtime reference engine has been deleted; legacy error mappings are not a
second execution backend.

## Labels and calls that cannot be undone

Off by default (`[mcp.extensions.labels]`). While it is on, a script's call to a
tool marked as impossible to undo waits for the caller's yes, and the final
answer's `_meta` holds every label the run touched with its source. Code sent to a
linked Labby (`<link>::codemode`, its snippets) asks too when it could make such a
call there. See
[Tool and data labels](../surfaces/MCP.md#tool-and-data-labels-experimental).
Waiting does not count against `timeout_ms`. An app that cannot show the question
gets an address where the person signs in and answers; that run does not wait. In `Promise.all` each such call asks
its own question, and a refusal is an ordinary error that a script can catch, so
earlier calls of the run stay done.

## Destructive tool calls

Destructive upstream tools on the full surface are gated by host-side metadata
(`destructive_permitted` in `labby-codemode`'s `types.rs`) before dispatch, and
by nothing else: the question above depends on an explicit "cannot be undone"
mark, never on `destructiveHint`. Full Code Mode execution is itself scope-gated — a caller needs
`lab` or `lab:admin` to reach `codemode` or `codemode_ui` — so there is no
additional per-call confirmation or pause step on top of that. Concretely:

- **MCP:** an execute-capable caller (`lab` or `lab:admin`) may call any
  destructive tool of an upstream they may use from Code Mode with no separate
  confirmation. A caller without execute permission is refused with `forbidden`
  before dispatch.
- **Which upstreams:** without `lab:admin`, a run on the root route leaves out
  upstreams that run with the installation's own access and are not shared
  (`share_with_members`). Search, describe, calls, resources, and prompts all
  treat them as unknown. See
  [Who may use an upstream](../services/UPSTREAM.md#who-may-use-an-upstream).
- **Read-only MCP:** `codemode_read` never admits a tool unless its descriptor is
  explicitly read-only. Discovery filters the catalog, and invocation checks the
  live descriptor again immediately before dispatch. `writeArtifact`, local
  `state`/`git` providers, and other write paths are unavailable.
- **CLI:** Code Mode execution is operator-driven and always execute-capable,
  so destructive upstream calls are permitted unconditionally.

Code Mode keeps a best-effort **append-only step journal**
for each `codemode.step(name, fn)` boundary (owner-scoped and
redacted at rest). The callback executes in the current run; current runtime
code never reads an older journal row to resume or replay it. Persistence is
detached after the response, so a successful Code Mode response is not proof
that the journal flush completed.

The `codemode` MCP tool has **no** `resume_token` or `confirm` parameter and no
pause/resume/reject mechanism. The journal is orthogonal to dispatch and never
interrupts, gates, or confirms a running snippet. This preserves the permanent
decision to remove the destructive-call pause gate — the journal is a record,
not a gate. A caller that can invoke a full Code Mode entry point can call
destructive tools immediately. The separate `codemode_read` boundary is an
enforced capability restriction, not a pause/confirm gate.

## Scope

- `lab` or `lab:admin` can use `codemode`. `lab:admin` also decides whether the
  run reaches upstreams kept for administrators, as above.
- `lab` or `lab:admin` can use `codemode_ui` when the app surface is enabled.
- `lab:read`, `lab`, or `lab:admin` can use `codemode_read` while
  `code_mode.read_tool_enabled` is true (the default).

Non-admin callers retain their exact verified OAuth subject when Code Mode
discovers or calls upstream capabilities. A missing, empty, or whitespace-only
subject cannot inherit the shared gateway credential. This applies to every
scoped caller variant and to host-authority wrappers. Explicit administrative
and trusted-local callers retain the existing shared gateway subject policy;
an absent subject alone never establishes local trust.

An upstream's configured bearer credential is also mandatory at connection
time. Direct lazy connection failures preserve `upstream_credential_missing`
and its operator-repair guidance. An omitted credential reference remains
explicit anonymous configuration. See [Upstream bearer tokens](../services/UPSTREAM.md#bearer-token).

MCP Code Mode executions carry host-owned trace context through the broker;
outbound tool requests include the execution ID and zero-based trace-row ordinal.
Artifact and rejected-call rows occupy their own positions; the separate
upstream admission counter enforces the call ceiling. This does not grant
authority or expose trace baggage in results. See
[MCP request trace propagation](OBSERVABILITY.md#mcp-request-trace-propagation).

## Runner Architecture

The stdio parent-broker protocol is:

1. The parent starts or reuses a pooled `labby internal code-mode-runner` process. Every new process must answer the native `protocol_version` request with version 2 before the parent sends caller source. An incompatible response returns `runner_version_mismatch`.
2. Parent sends a `start` line; the child builds a FRESH QuickJS runtime and
   evaluates the normalized async function.
3. Child emits `tool_call` lines for `callTool` requests.
4. Parent dispatches through the gateway broker and replies with `tool_result` or
   `tool_error`.
5. Child settles the main promise and emits `done` or a structured `error`.
6. A `done` with native `reuse_ready: true` proof and no pending host calls
   permits process reuse. Missing/false proof preserves the successful result
   and completed trace but evicts without replay after host work has settled.
   `done` with pending host calls remains a protocol error. An `error`
   cancels remaining host work and evicts the process without replay.

### Warm-runner pool

The runner **process** is pooled and long-lived; the **JS runtime is rebuilt for
every execution**. Pooling amortizes the dominant fixed cost (process fork +
startup). A brand-new runtime removes globals, pending JS promises and captured
heap data from a prior run. The parent separately preserves protocol ownership:
only native-qualified `done` permits reuse; `error` and unqualified `done`
require eviction because old pipe frames can survive a dropped runtime. A
bounded native ledger checks consumption of every request's reply, including
both step acknowledgments on the reused sequence. Caller JavaScript cannot
qualify reuse by modifying its pending-operation map. Duplicate/unexpected
replies, tracking-capacity exhaustion or running out of memory disqualify
reuse, preserving dispatch budgets and response semantics; older/missing proof defaults to false.

- **Process reuse, fresh runtime.** A pooled runner loops: read `start` → build a
  fresh QuickJS runtime → run → emit `done`/`error` → reset and read the next
  `start`. The parent retains it only after native-qualified `done` and
  terminates it after unqualified `done`, `error`, timeout or protocol failure.
  If an unqualified `done` arrives with calls still outstanding, the run can return
  its result and its trace marks those calls `outcome_unknown`.
- **Per-execution isolation.** Each run resets the `callTool` sequence counter and
  creates a fresh, empty per-execution QuickJS working-directory jail (removing
  the prior one), so a long-lived process never accumulates JS runtime state
  across callers. Code Mode's `state.*` and `git.*` local providers deliberately
  use a separate persistent workspace under `LABBY_HOME/code-mode-workspaces/`;
  the verified caller selects the workspace. Operations on the same workspace share
  a lock. Operations on different workspaces can run concurrently when they select
  different locks in the fixed pool. Workspaces enforce virtual path, symlink,
  quota, archive, and git remote restrictions. The 80 MiB heap, 5 min default wall-clock
  timeout, and stack limit are enforced per execution.
- **Bounded pool, one execution per runner.** `N` runners serve `N` concurrent
  executions. When all are busy, an extra request is served by a bounded
  ephemeral (overflow) runner rather than queueing unboundedly.
- **Robustness.** If a pooled runner exits before emitting any valid protocol
  event, it is killed and the execution is replayed once on a guaranteed-fresh
  process under the same admission lease. At that boundary no host-visible side effect can have run.
  A runner-reported `error` cancels/drops pending host work, preserves the
  structured error and completed partial trace, and kills the runner without
  replay. Even an empty pending set cannot prove that old replies or terminal
  frames have left the pipes. Caught tool errors that settle successfully with
  clean `done` still permit reuse. A crash after protocol activity, timeout, or
  protocol violation also kills without replay (`timeout` on wall-clock expiry). A
  pooled runner is also recycled after a fixed number of executions. Terminal
  retirement and refill run in the background under the existing lease. A checkout
  that encounters a refill waits within its own admission deadline. Upstream and local provider calls reserve a
  result-ack window inside the same per-execution wall-clock budget when more
  than twice that window remains, so host work cannot consume the runner's
  acknowledgement budget without materially shortening normal calls. The window
  is 250 ms plus 2 ms per in-flight call, including the new call, capped at 2 s. The runner has to
  drain one acknowledgement per in-flight call, so a constant window shrinks to
  microseconds per ack at high fanout and would report a completed run as a
  timeout. Each external call gets its deadline at enqueue time; later calls
  do not retroactively change deadlines already assigned. The
  separate hung-runner watchdog remains 5 seconds. After the final tool result is
  relayed, the runner gets up to that 5-second grace to emit `done`/`error`, capped by the
  overall execution deadline. Only expiry of the full dedicated grace is reported
  as a runner settlement timeout; an earlier outer deadline remains an ordinary
  Code Mode timeout. Very short executions that cannot fit the reserve keep their
  original tool deadline. Reserve activation is logged once per execution at
  `DEBUG` with `action = "codemode.result_ack.reserve"`, `event = "armed"`, and
  the monotonic `result_ack_reserve_use_count`. A genuine full-grace watchdog
  expiry is logged at `WARN` with `action = "codemode.settlement"`,
  `event = "watchdog_expired"`, and `settlement_watchdog_expiry_count`. These
  process-wide counters remain local observability data and are not returned to
  Code Mode callers.
- **Configuration / kill switch** (environment, read at startup):
  - `LABBY_CODE_MODE_POOL_SIZE` — number of pooled runners (default `2`, clamped to
    `16`). **`LABBY_CODE_MODE_POOL_SIZE=0` disables pooling entirely**, falling back
    to spawn-per-execution with behavior identical to the pre-pool path.
  - `LABBY_CODE_MODE_POOL_RECYCLE_AFTER` — executions before a runner is recycled
    (default `100`).
  - `LABBY_CODE_MODE_POOL_MAX_OVERFLOW` — cap on simultaneous ephemeral overflow
    runners (default `64`, which is also the maximum).

### Microsandbox runner isolation (opt in)

Linux hosts with KVM may place each pooled runner process inside a Microsandbox
microVM while retaining the same QuickJS engine and JSON-lines broker
protocol:

```bash
LABBY_CODE_MODE_RUNNER_BACKEND=microsandbox
LABBY_CODE_MODE_MICROSANDBOX_EXE=/absolute/path/to/msb
LABBY_CODE_MODE_MICROSANDBOX_IMAGE=debian@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
LABBY_CODE_MODE_MICROSANDBOX_MAX_RUNNERS=4
```

The backend, executable, and image variables are required to opt in;
`LABBY_CODE_MODE_MICROSANDBOX_MAX_RUNNERS` is optional. The image must be an immutable
`name@sha256:<64 hex>` OCI digest reference and must already be cached; URLs,
userinfo, queries, and tag-only references are rejected. The runner uses
`--pull never` and never performs an implicit registry fetch.
Labby creates one restricted microVM per runner process with one CPU, 256 MiB
memory and no network. A process-wide admission gate defaults to four concurrent
guests and is capped at 16, independently of the generic process-pool limits.
Its lifecycle is tied to the pooled runner rather than a
short VM idle timer, so a parked warm runner cannot expire between ordinary
requests. A 24-hour hard lifetime bounds orphaned guests after ungraceful host
death; a live pool recycles its runner before reaching that backstop.
The validated Labby runner executable is the only host file mounted,
read-only at `/opt/labby/labby`. The parent attaches with `msb exec --stream`,
which preserves the existing byte-faithful stdio protocol. Dropping or evicting
the runner attempts a bounded force-removal; failure is logged and triggers a
separately bounded best-effort fallback.
Each guest carries the `labby.owner=codemode` label. Startup removes stale
labeled guests before admitting work, and graceful service shutdown awaits pool
drainage. An unconfirmed cleanup opens a fail-closed creation circuit. Before a
later creation is refused, Labby rechecks every failed cleanup for that `msb`
executable against the live labeled guest inventory. Proven-absent guests clear
the ledger and repair active-runner accounting; still-live guests get a bounded
force-removal retry. If inventory or removal cannot be proven, creation remains
fail closed. This prevents transient cleanup failures from poisoning the process
for the rest of its lifetime without weakening the cleanup boundary.

This changes only the execution boundary. Tool discovery, authorization,
exposure filters, OAuth subjects, secrets, upstream dispatch, result caps, and
telemetry remain in the Labby host process. No gateway credential is injected
into the guest. `process` remains the default backend and the immediate rollback
value for `LABBY_CODE_MODE_RUNNER_BACKEND`.

Snippet checks do not use this backend: a caller's snippet source is parsed, but
never run, in a separate runner process on the host.

Before enabling the backend, verify `msb doctor`, read/write `/dev/kvm` access,
the pinned cached image, and dynamic-library compatibility between the host
runner binary and the guest image. Host-service install/restart performs an
additional pre-stop image preflight: legacy mutable aliases are resolved from
the service user's existing cache, registered under the canonical immutable OCI
reference, persisted, and re-verified before systemd is allowed to restart the
service. A gateway inside a container needs `/dev/kvm` passed through and
`msb`/`libkrunfw` installed; Labby does not weaken the container or install
runtime dependencies at request time.

  The conservative default (`size = 2`) keeps idle memory bounded while absorbing
  typical `codemode` bursts. The security invariants (`env_clear`,
  process-group/Job-Object reaping, `kill_on_drop`, `PR_SET_DUMPABLE`) are set
  once at spawn and therefore hold for the pooled process's whole lifetime.

Code Mode always uses QuickJS for snippet execution — it is the **sole live
engine**, with no Boa fallback and no `code_mode_wasm` feature. `codemode` runs
in the QuickJS child runner over stdio. The engine (`rquickjs`) is pulled in by
the `gateway` feature.

The direct-process runner starts with an empty environment in a temporary
directory. With the Microsandbox backend, `env_clear()` applies to the host
`msb` transport; no Labby host environment or gateway credentials are forwarded,
while the guest may retain image/runtime defaults. The QuickJS runner additionally
executes inside the no-network guest. It does not
provide Node, Deno, Bun, `fetch`, `connect`, `XMLHttpRequest`, `require`, or host
module `import()` access. `callTool` is the only host bridge exposed to user code.

The former `wasm_runner.rs` skeleton was deleted. The live wall-clock error is
`timeout`; call, result, snippet, and artifact budgets have their own errors.
Do not treat `code_mode_fuel_exhausted` or `code_mode_timeout` as live runner
outcomes.

Loose JavaScript snippets are normalized before execution. Already-formed
function expressions pass through, while statement blocks such as
`const x = await callTool(...); x.items` are wrapped as `async () => { ... }` and
the trailing expression is returned. Semicolons are optional, as in JavaScript.
A script that only defines its entry function (`main`, or the last function when
there is nothing else) and never calls it has that function called.

### Artifact admission and publication

Explicit `writeArtifact` calls and automatically preserved responses share a
hard per-run payload budget of 64 MiB and 256 files, in addition to the
configured per-artifact cap. Empty files consume the file-count budget.
Explicit writes exceeding an aggregate limit return `budget_exceeded`.
Automatic preservation is best effort and may be unavailable when that same
execution budget is exhausted; final-result shaping still completes. Earlier artifacts remain
available and must not be recreated by replaying completed mutations.

Within a gateway process, artifact admission, publication, and retention are
serialized. Each write reserves space against the configured store byte budget
before publishing, including payloads from active runs. Retention can reclaim the caller’s inactive runs.
All namespace- and tool-scoped runs of one subject share one retention window, apart
from its unscoped operator runs; sharing it grants no access to their artifacts.
Runs that hold only automatic copies have a count of their own and are reclaimed
first, so they never push out what was written on purpose.
Active runs, other owners’ runs,
and older runs without an owner marker stay in the store. A write fails when
these retained payloads leave insufficient space. Setting the store byte budget to zero disables that store
limit, but preserves the per-run limits. Retrieval metadata is excluded from
payload accounting only at the run's top-level reserved metadata directory;
nested directories with the same name count as payload. Admission and retention
use the same accounting. Admission keeps a bounded in-memory ledger of the
last observed payload sizes and adjusts store and per-run totals for new,
resized, and removed files. Each reconciliation checks file metadata to detect
external in-place writes. On Unix, unchanged directory identities allow reuse
of their membership lists. Artifact paths are normalized before reserved-name
checks, publication and receipt creation, so dot and separator aliases cannot
write retrieval metadata or bypass quotas. Routine retention is coalesced per
run; byte pressure triggers an additional bounded inventory and final accounting
pass. The artifact store belongs to one gateway process; this
lock does not coordinate independent gateways sharing the same directory.

Artifact content is written to a temporary file in the destination directory,
then published without replacing an existing file. Failed or canceled writes
remove the temporary file and leave the final path available for retry. This
publication guarantee does not cover later retrieval-enrollment failures, which
retain the completed output and report possible side effects. Publication is
not a promise of durability across host power loss.

### Automatic response artifacts

Successful upstream tool responses larger than 24 KiB are automatically preserved
as JSON artifacts for unscoped admin/trusted-local callers. The full tool value
still reaches the sandbox when it fits the tool-result limit. Final results that
would otherwise be truncated are also preserved before truncation; the marker
includes `preserved_result_artifact_id` and chunk-reading guidance. Automatic
receipts appear alongside explicit `writeArtifact()` receipts.

Set `LABBY_CODE_MODE_AUTO_ARTIFACT_THRESHOLD_BYTES` to change the upstream
threshold, or `0` to disable all automatic response preservation. Read-only runs
and namespace-scoped, tool-scoped, or non-admin callers never write automatic
artifacts; those callers can still save output with `writeArtifact()`. The existing
artifact size,
retention, ownership, and integrity rules apply. Persistence is best effort,
bounded to 500 ms per write and the runner deadline for upstream results. It
stores complete JSON, so operators should disable it where response persistence
is undesirable. Values above the artifact cap are not saved. In particular, the
default artifact and tool-result caps are both 8 MiB; responses exceeding the
tool-result cap require a larger operator-configured artifact cap to be preserved.
Storage failures never turn a successful upstream call into a failure; a
`result_too_large` error explicitly says when its complete response was not saved.
