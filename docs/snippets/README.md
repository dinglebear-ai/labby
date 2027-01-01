# Code Mode Snippets

Code Mode snippets are reusable JavaScript workflows executed through full
Code Mode or the snippets service. Saved snippet execution requires an admin or
trusted-local caller; `codemode_read` does not grant snippet execution. They let
an agent combine upstream calls in one async function and return a compact result.

This document is only about snippets that run inside Code Mode.

## What A Snippet Is

A snippet is a Markdown or JavaScript file that contains an async arrow function run by Code Mode.

The simple version:

1. Pick one or more gateway tools.
2. Fill in the parameters those tools already declare in their typed schemas.
3. Decide whether the calls run in parallel or one after another.
4. Return the useful parts of each tool result as JSON.

That is it. A snippet is not a new plugin system, a new MCP server, or a special agent language. It is a saved recipe for calling existing MCP tools with known arguments.

Executable Markdown snippets should begin with frontmatter:

```yaml
---
name: homelab-readonly-pulse
description: Read-only homelab pulse across core services
tags: [homelab, readonly, ops]
---
```

The filename stem is the stable id. If frontmatter is present, `name` must match that id and `description` must be non-empty. A `description` may fold over several indented lines (`>`, `|` or plain), and `tags` may list one tag per `- ` line.

## Built-in Snippet Upstreams

The four built-ins ship with Labby. Live runs need the following configured
upstreams and access to the tools declared in each snippet. Offline
`labby snippet test` runs need none of them.

| Snippet | Upstream namespaces |
| --- | --- |
| [docker-host-inventory](docker-host-inventory.md) | `claude-macpoo` |
| [homelab-docker-inventory](homelab-docker-inventory.md) | `claude-macpoo`, including for its two child snippets |
| [homelab-ssh-targets](homelab-ssh-targets.md) | `claude-macpoo` |
| [homelab-readonly-pulse](homelab-readonly-pulse.md) | `time`, `dozzle`, `cortex`, `synapse` |

## Calling Upstream Tools

Inside that function, the sandbox can call upstream MCP tools through:

```js
await callTool("<upstream>::<tool>", params)
```

or through the generated helper object:

```js
await codemode.<upstream>.<tool>(params)
```

Tool ids use the live Code Mode catalog shape: `<upstream>::<tool>`. For example, Axon's single MCP tool is:

```js
await callTool("Axon::axon", { action: "search", query: "mcp-ui rust" })
```

Before writing or running a snippet, use `codemode.search()` and `codemode.describe()` to inspect the live catalog. Search returns compact tool and snippet metadata; describe returns focused docs for the exact target. A snippet should be written against returned ids and schemas, not against guessed tool names.

## How Users Should Build Snippets

The Snippets UI searches the authorized tool catalog and loads current tool
schemas for named steps, including repeated calls to the same tool. It supports
typed parameter forms, explicit input/output mappings, named dependencies,
parallel waves, guided editing of recognized builder source, and expert source
editing. Missing or complex schemas retain Advanced JSON. Offline fixtures and
explicit live tests remain separate. See [Snippet UI](../dev/SNIPPET_UI.md).

`snippet validate` checks source, frontmatter and input declarations without
executing tools. It does not statically prove arbitrary JavaScript calls against
live schemas; backend execution still validates actual tool arguments.

### 1. Search the live gateway tools

The full host catalog can carry schemas and TypeScript declarations. The reduced
in-sandbox `codemode.search()` result instead includes:

- `id`, such as `time::get_current_time` or `Axon::axon`
- `namespace`, such as `time` or `Axon`
- `name`, such as `get_current_time` or `axon`
- `description`
- `kind`, `path`, `helper`, tags, and a compact signature
- optional intrinsic tool safety facts

Use `codemode.describe()` for the selected tool's focused type declaration and
its `schema_status`; search does not inject full input/output schemas or DTS.

The user should search this live catalog with in-sandbox `codemode.search()` by service, tool name, or description, then select the tools they want the snippet to call.

### 2. Fill parameters from each selected tool schema

For each selected tool, the builder loads its input schema and offers supported fields:

- strings become text inputs
- booleans become toggles
- numbers and integers become numeric inputs
- enums become selects
- arrays and objects use JSON values
- required fields are clearly marked
- descriptions and defaults are shown inline

The schema supplies parameter names and constraints. Complex contracts stay in Advanced JSON; schema discovery failures remain visible.

### 3. Validate before saving

Known top-level constraints and required mappings are checked before draft generation. Runtime validation remains authoritative for full schemas and actual resolved values.

Validation failures identify missing or invalid values, for example:

```text
Axon::axon.params.action is required
time::get_current_time.params.timezone must be a string
github::search_repositories.params.perPage must be an integer
```

### 4. Choose parallel or chained execution

Most snippets are one of two shapes:

- **Parallel:** call independent tools at the same time, then combine results.
- **Chained:** call one tool, use its result to fill parameters for the next tool.

Named dependencies and `$steps.stepId.path` mappings connect steps. Independent steps share a wave; failed prerequisites skip dependent steps. Reordering keeps step identity, while renaming updates references.

### 5. Save a readable Markdown snippet

The saved file should still be plain Markdown. A user should be able to open it, understand the selected tools and parameters, and edit it by hand if they want.

The builder can generate the JavaScript body, but the source of truth stays simple:

```yaml
---
name: my-docs-brief
description: Search docs and GitHub for one topic
tags: [docs, research]
inputs:
  topic:
    type: string
    default: Model Context Protocol Rust SDK
    required: false
tools:
  - time::get_current_time
  - context7::query-docs
  - github::search_repositories
---
```

Then the code is just the generated call plan: call each selected tool with validated params and return the results.

## Why Snippets Matter

Snippets turn repeated agent behavior into a durable workflow. Instead of asking the model to remember a multi-step process every time, the process lives in a small program with explicit inputs, bounded fan-out, timing, error capture, source selection, and output shape.

They are powerful because they can:

- Fan out independent calls with `codemode.batch`, so one failed upstream does not discard unrelated results.
- Chain results from one tool into follow-up calls.
- Query several upstream MCP servers in one execution.
- Normalize messy tool outputs into a consistent result object.
- Record timing and failure data for each call.
- Keep discovery, ranking, synthesis inputs, and follow-up recommendations in one reusable place.
- Be exposed as MCP prompts later without changing the workflow itself.

The prompt can stay simple: name the snippet, collect arguments, and tell the model what output to expect. The snippet carries the operational logic.

## Execution Contract

`labby snippet run` and the MCP/API `snippets.exec` action expect snippet code to evaluate to an async arrow function:

```js
async (input) => {
  return { ok: true };
}
```

The returned value must be JSON-serializable. The sandbox has `callTool` and, when proxy generation succeeds, `codemode`. The host validates `callTool` params against the upstream tool input schema before dispatching the call.

CLI execution passes repeated `--param key=value` flags as the `input` object.
The next example needs no upstream tools. Skip the first command if you already
have `hello-snippet`, because `snippet add` refuses an existing name without
`--force`:

```bash
labby snippet add hello-snippet --code 'async ({ name = "world" }) => ({ greeting: "Hello, " + name + "!" })'
labby snippet run hello-snippet --param name=Ada
```

The run prints `greeting : Hello, Ada!` under `result`.

MCP and API callers pass the same shape through `params`:

```json
{
  "action": "snippets.exec",
  "params": {
    "name": "homelab-readonly-pulse",
    "params": { "timezone": "UTC" }
  }
}
```

Snippet code should provide defaults for omitted optional fields:

```js
async (input) => {
  const host = input.host || "node-a";
  return { ok: true, host };
}
```

Snippets can also declare typed inputs in frontmatter. When inputs are declared,
`snippets.exec` merges caller params with defaults, rejects unknown params,
validates types, and fails fast when a required param is missing. The CLI reads
each `--param` value as the declared type: text stays as typed (`ticket=4711`),
and arrays, objects and `json` inputs are written as JSON (`hosts='["nas"]'`).

```yaml
inputs:
  host:
    type: string
    default: node-a
    required: false
    description: Host alias to inspect
  limit:
    type: integer
    default: 5
    required: false
```

`labby snippet add` validates the body before saving. User-created Markdown gets frontmatter automatically when the input body does not already include it.

Use `labby snippet validate <name>` to validate an existing snippet without
executing it, or pass `--file` / `--code` to validate an unsaved body:

```bash
labby snippet validate draft --file draft-snippet.md
```

Use `labby snippet test <name>` for offline execution with the selected
snippet's adjacent `<name>.test.json`, or pass `--fixture` for another fixture.
`labby snippet test --all` tests all listed names sequentially (at most 100).
Missing, malformed, or incomplete fixtures fail without contacting upstreams.
MCP/API callers use `snippets.test` with `name` or `{ "all": true }`; a named
test can supply an inline `fixture` object. A failed report produces a nonzero
CLI exit status, with structured stdout preserved under `--json`.

The fixture harness uses the production parser and isolated QuickJS runner,
with synthetic `callTool()` responses and native `codemode.batch()`. Fixtures
also support synthetic child results for `codemode.run()` and checked in-memory
`writeArtifact()` receipts; they do not execute child source or persist artifact
files. Discovery, generated tool helpers, resources, and live schema-contract
verification remain unsupported. Unsupported calls fail; `--all` does not skip
them or silently execute them live. See [Snippet development and testing](../dev/SNIPPET_TESTING.md)
for assertions, snapshots, and budgets.

Real upstream smoke tests require `labby snippet test <name> --live` or
`live: true` in the shared action. `--all --live` can contact SSH hosts,
registries, and research providers; review each snippet and supply required
inputs before requesting that work. `snippet validate` remains a non-executing
source check.

When final-result shaping is enabled, `snippets.exec` returns the shaped Code
Mode response. A live `snippets.test` checks the raw result, requires a result
and no failed tool calls, and also fails if shaping/truncation changes that
result. Offline tests assert against raw output and fail their own output-byte
budget; an explicit `"/ok": false` assertion can test an expected failure.

`snippets.list`, `help`, and `schema` are read-only discovery actions. Actions
that expose snippet bodies or execute/manage snippets require `lab:admin`.

Inside Code Mode, trusted-local and `lab:admin` callers can discover snippets.
For the examples below, create `hello-snippet` as shown above in the Labby home
used by your Code Mode gateway.

```js
async () => {
  const found = await codemode.search({ query: "hello-snippet", kinds: ["snippet"] });
  const docs = await codemode.describe(found.results[0].id);
  return { found, docs };
}
```

They can run a snippet in the same sandbox with:

```js
async () => {
  const result = await codemode.run("hello-snippet", { name: "Ada" });
  await writeArtifact("greeting.json", JSON.stringify(result, null, 2), {
    contentType: "application/json"
  });
  return result;
}
```

`codemode.run()` resolves snippet source lazily through the live gateway and
evaluates it inside the same QuickJS runtime as the caller. Snippet source
is not injected into search/describe metadata and is not echoed in the normal
execution response. A saved snippet invocation should cost the model context for
the snippet name, inputs, and compact result, not the stored JavaScript body.
The source only needs to enter an LLM context when the user explicitly asks an
agent to author, inspect, debug, or edit that source.

When frontmatter declares exact `tools`, native saved-snippet execution uses that
declaration to scope catalog construction and dispatch. This avoids waking or
probing unrelated gateway upstreams for a workflow whose dependencies are
already known. Snippets without declarations retain the legacy unscoped catalog
behavior for compatibility.

Successful admin/trusted-local Code Mode executions return an `execution_id`.
Promote a prior execution through the live gateway snippets action, not a
standalone local CLI command:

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

Promotion is ephemeral and live-gateway scoped: the raw Code Mode source is kept
only in memory and may expire, be evicted, disappear after restart/deploy, or
live in another gateway process. Promoted snippets are written as plaintext
executable content and may contain anything the original Code Mode source
contained.

Promotion is a destructive action. MCP may elicit confirmation. The HTTP API
dispatches after `lab:admin` authorization, so its caller or operator must
obtain explicit confirmation before submitting the request. There is no
promotion CLI, and `confirm` is not part of the action payload. Inspect the
retained source first and never promote literal credentials because the source
is persisted verbatim as plaintext.

Successful upstream MCP results are unwrapped before reaching snippet code when possible. Structured content is returned as the value; all-text content is parsed as JSON when possible; mixed content keeps its MCP content shape.

## Artifact-First Output

Code Mode snippets should return compact execution receipts and write large composed outputs as artifacts.

Use this pattern whenever a snippet creates markdown, source tables, screenshots, crawl manifests, or follow-up snippets:

```js
async () => {
  const markdown = renderMarkdownReport(data);
  const artifact = await writeArtifact("reports/example.md", markdown, {
    contentType: "text/markdown"
  });

  return {
    summary: "Generated report",
    artifact,
    timings
  };
}
```

The final return value is still subject to `[code_mode].max_response_bytes` and `[code_mode].max_response_tokens`. Each `writeArtifact` path is validated (non-empty, relative, no `..`, no symlinked-ancestor escape) and the content — capped at 8 MiB by default — is written into a per-run directory under `$LABBY_HOME/code-mode-artifacts/<run_id>/`. The receipt includes the path, byte count, content type, and SHA-256 digest. `contentType` defaults to `text/plain` when omitted or blank; when provided, it must be a simple ASCII `type/subtype` media type, up to 256 bytes after trimming surrounding ASCII spaces.

## Basic Pattern

Start every reusable snippet with an explicit input block, small helpers, and a bounded call plan.

```js
async () => {
  const input = {
    topic: "implementing mcp-ui in rust",
    maxEvidenceUrls: 4
  };

  const axon = (args) => callTool("Axon::axon", args);

  const timed = async (label, fn) => {
    const started = Date.now();
    try {
      const result = await fn();
      return {
        label,
        ok: true,
        ms: Date.now() - started,
        result
      };
    } catch (error) {
      return {
        label,
        ok: false,
        ms: Date.now() - started,
        error: String(error)
      };
    }
  };

  const batch = await codemode.batch([
    () => timed("search", () => axon({ action: "search", query: input.topic })),
    () => timed("research", () => axon({ action: "research", query: input.topic })),
    () => timed("query", () => axon({ action: "query", query: input.topic }))
  ]);
  const firstPass = batch.ok
    .sort((a, b) => a.i - b.i)
    .map((entry) => entry.value);
  firstPass.push(...batch.failed.map((entry) => ({
    label: "batch_job_" + entry.i,
    ok: false,
    error: String(entry.error)
  })));

  return {
    input,
    first_pass: firstPass,
    next_action: "Select evidence URLs from first_pass and run targeted follow-up calls."
  };
}
```

## Authoring Rules

Use these rules when creating snippets:

- Discover first with `codemode.search()` / `codemode.describe()`; use returned ids such as `Axon::axon`.
- Keep the top-level snippet as an async arrow function.
- Put all user-editable parameters in a single `input` object near the top.
- Bound fan-out with limits like `maxEvidenceUrls`, `maxResults`, or `maxToolCalls`.
- Use `codemode.batch` for independent calls; preserve and report per-call failures. Use ordinary sequential `await` when later parameters depend on earlier results.
- Chain calls when later params depend on earlier results.
- Wrap each tool call with timing and error capture.
- Return structured JSON, not prose-only text.
- Include enough raw evidence handles, URLs, ids, or labels for follow-up.
- Prefer compact summaries of large results; Code Mode responses are still budgeted.
- Generate a follow-up snippet when the current result exposes gaps that need another targeted pass.

## Result Shape

A good snippet result should be easy for an agent or prompt wrapper to consume:

```js
return {
  snippet: "axon_research_brief",
  input,
  answer,
  evidence,
  gaps,
  followup_calls,
  followup_snippet,
  timings
};
```

Use stable field names. Avoid hiding important data inside long prose. The agent can always turn structured output into prose after the snippet finishes.

## Fan-Out And Chaining

Fan-out is for independent calls:

```js
const batch = await codemode.batch([
  () => callTool("Axon::axon", { action: "search", query }),
  () => callTool("Axon::axon", { action: "query", query }),
  () => callTool("Axon::axon", { action: "research", query })
]);
const results = batch.ok
  .sort((a, b) => a.i - b.i)
  .map((entry) => entry.value);
const failures = batch.failed.map((entry) => ({
  index: entry.i,
  error: String(entry.error)
}));
```

Chaining is for dependent calls:

```js
const search = await callTool("Axon::axon", { action: "search", query });
const urls = selectUrls(search);
const pageBatch = await codemode.batch(
  urls.map((url) => () => callTool("Axon::axon", { action: "scrape", url }))
);
const pages = pageBatch.ok
  .sort((a, b) => a.i - b.i)
  .map((entry) => entry.value);
const pageFailures = pageBatch.failed.map((entry) => ({
  url: urls[entry.i],
  error: String(entry.error)
}));
```

Most useful snippets combine both: a broad first pass, a scoring or selection step, then targeted second-pass calls.

## Prompt Exposure

MCP prompts should expose snippets, not reimplement them.

A prompt wrapper should define:

- snippet name
- required arguments
- optional arguments
- expected output fields
- short guidance for when to use it

The prompt should not duplicate the internals. If the workflow changes, update the snippet and keep the prompt as a thin interface.

## Snippet Quality Checklist

A snippet is ready to reuse when:

- It uses real Code Mode ids from `codemode.search()`.
- It runs as an `async () => { ... }` function.
- It has explicit inputs and bounded fan-out.
- It captures per-call timing and errors.
- It returns structured JSON.
- It preserves enough references for verification and follow-up.
- It avoids one-off assumptions that only apply to a single page, repo, or result.
- It can be wrapped by an MCP prompt without changing its internal workflow.

## Current Snippets

- [`homelab-readonly-pulse.md`](./homelab-readonly-pulse.md) combines Dozzle, Cortex, Synapse, and time for a read-only homelab status pulse.
- [`homelab-ssh-targets.md`](./homelab-ssh-targets.md) discovers and probes SSH aliases through the configured controller.
- [`docker-host-inventory.md`](./docker-host-inventory.md) inventories one SSH-reachable Docker host, including optional registry digest checks.
- [`homelab-docker-inventory.md`](./homelab-docker-inventory.md) composes those primitives and writes a combined artifact.

The `worktree-identity` and `unraid-linear-pr-triage` examples are no longer
shipped. They live in `crates/labby/tests/fixtures/snippets/` as harness test
fixtures.

Upstream names and schemas in these examples are deployment-specific snapshots,
not built-in Labby capabilities. Rediscover them on the intended gateway before
execution. Dated smoke-test notes record prior evidence, not current health.

## Built-in offline coverage

Every executable example declares its exact upstream tool dependencies and has
an adjacent `.test.json` fixture. Run `labby snippet test --all --json` in an
isolated Labby home to execute the examples without contacting upstreams.
The product integration test `builtin_snippet_fixtures` keeps this coverage in CI.

The SSH fixture exercises identity, config parsing, effective configuration, and
a reachable host. The Docker primitive exercises a discovered container whose
inspect stage fails, verifying that the failure survives into the result. The
fleet orchestration fixture supplies synthetic child outputs and checks its
artifact content; it does not execute those child workflows itself. The child
primitives have their own fixtures. The pulse fixture answers its six
independent upstream calls.

These synthetic scenarios validate workflow behavior and output contracts. They
do not establish current upstream schemas, SSH reachability, registry access,
or production performance.
