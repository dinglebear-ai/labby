# Authoring and Maintaining Labby Snippets

Load when creating, editing, promoting, validating, testing, or removing a snippet. Return to `SKILL.md` for discovery and ordinary execution.

## Snippet Shape

Use Markdown for reusable snippets. The filename stem is the id, and frontmatter `name` must match it.

````markdown
---
name: my-workflow
description: Brief human-readable purpose
tags: [research, readonly]
inputs:
  topic:
    type: string
    required: true
    description: Words to look for
  limit:
    type: integer
    default: 5
    required: false
tools:
  - github::search_issues
  - github::search_pull_requests
---

## Tutorial: How This Snippet Is Built

Explain the selected tools, params, validation, execution order, and output.

```js
async (input) => {
  const topic = input.topic;
  const limit = input.limit ?? 5;

  const timed = async (label, fn) => {
    const started = Date.now();
    try {
      const result = await fn();
      return { label, ok: true, ms: Date.now() - started, result };
    } catch (error) {
      return { label, ok: false, ms: Date.now() - started, error: String(error) };
    }
  };

  const results = await Promise.all([
    timed("issues", () => callTool("github::search_issues", { query: topic, perPage: limit })),
    timed("pull-requests", () => callTool("github::search_pull_requests", { query: topic, perPage: limit }))
  ]);

  return { snippet: "my-workflow", input: { topic, limit }, results };
}
```
````

Raw JavaScript is allowed, but Markdown with frontmatter and a tutorial is preferred.

The worked example is conditional on both tools appearing in the current live
catalog. Substitute only IDs and parameters returned by search/describe. The
`tools` declaration narrows native saved-snippet execution by intersecting with
the caller's existing Code Mode scope; it never grants authority. Omitting it
keeps the caller's scope, `[]` denies all upstream tools, and a nonempty list
permits only those exact dependencies. A nested `codemode.run` keeps the
enclosing run scope and does not reapply the saved snippet's declaration.

## Inputs And Defaults

Use frontmatter `inputs` for user-configurable values. Supported types are `string`, `integer`, `number`, `boolean`, `object`, `array`, and `json`.

Rules:

- Give optional inputs defaults when possible so snippets still run with sparse params.
- Mark genuinely required values with `required: true`.
- Keep unknown input rejection useful: declared inputs cause `snippets.exec` to reject unexpected caller params.
- Mirror upstream schemas in the generated call params. Snippet inputs describe user-facing knobs; upstream schemas validate each MCP tool call.

## Authoring Workflow

1. List existing snippets: `labby snippet list --json`.
2. Inspect an existing body before editing: `labby snippet get my-workflow --json`.
3. Search gateway tools with `codemode.search()` and inspect the selected path
   with `codemode.describe()` for generated parameter docs. From a shell, use
   `labby code search`, `labby code describe`, and `labby code run --file`. If `labby` is not on `PATH`,
   locate the active Labby CLI before continuing instead of guessing command syntax.
4. Pick tools and decide parallel vs chained execution.
5. Draft Markdown with frontmatter, tutorial text, declared inputs, and one `js`/`javascript` fenced block.
6. Validate without saving: `labby snippet validate my-workflow --file draft.md`.
7. Save as a user snippet: `labby snippet add my-workflow --file draft.md --description "..."`.
8. Generate an editable synthetic fixture: `labby snippet fixture my-workflow --output ./my-workflow.test.json`, with `--param name=value` for each required input. Review responses, repeated calls, matching and assertions; generation readiness does not prove branch coverage. Use `--schemas ./schemas.json` for offline schema input and explicit synthetic `--results` for missing output contracts: a tool without an output schema gets no fixture until you pass one, a JSON map such as `{ "github::search_issues": { "items": [] } }`. Never save credentials or raw private production payloads.
   Each entry in `calls` names a `tool`, a `match` object, and a `result` (or `error`). `match` compares only the top-level
   parameters it lists, and a rule is used once unless `times` says otherwise. Paths in `expect` start at the value the snippet
   returns: a snippet that returns `{ count: 2 }` is checked with `"/count": 2`, not `/result/count`.
9. Run offline: `labby snippet test my-workflow --fixture ./my-workflow.test.json --param topic="mcp-ui rust"`. Without `--fixture`, the command requires an adjacent `<name>.test.json` beside the resolved snippet. Missing fixtures fail; they never trigger live fallback.
10. Only when real upstream effects are explicitly requested, smoke-test with `labby snippet test my-workflow --live --param topic="mcp-ui rust"`, or run normally with `labby snippet run my-workflow --param topic="mcp-ui rust"`. Review the source and authority first.

Use `--force` only when intentionally replacing a user snippet.

## MCP And Dispatch Actions

Snippets are also available through the shared dispatch layer and MCP/API service:

```json
{ "action": "snippets.list", "params": {} }
{ "action": "snippets.get", "params": { "name": "my-workflow" } }
{ "action": "snippets.validate", "params": { "name": "my-workflow", "body": "..." } }
{ "action": "snippets.create", "params": { "name": "my-workflow", "body": "...", "description": "...", "force": false } }
{ "action": "snippets.promote", "params": { "execution_id": "01JEXAMPLE", "name": "my-workflow", "description": "...", "force": false, "shadow_builtin": false } }
{ "action": "snippets.exec", "params": { "name": "my-workflow", "params": { "topic": "mcp-ui rust" } } }
{ "action": "snippets.test", "params": { "name": "my-workflow", "params": { "topic": "mcp-ui rust" } } }
{ "action": "snippets.test", "params": { "all": true } }
{ "action": "snippets.remove", "params": { "name": "my-workflow" } }
```

On MCP/API, any Code Mode caller may list, run, validate, test, and create new
snippets. Each `callTool()` runs with the caller's own authority, so a snippet
cannot reach a tool the caller cannot call. Reading bodies, replacing a snippet
(`force`) or shadowing a built-in, promoting, and removing require `lab:admin`;
the local CLI is trusted-local.

The owner can turn a snippet off for agents. It then answers `not_found` on every
MCP action and in `codemode.run()`. When a snippet the user names is not found,
say that it may be turned off, and do not recreate it under another name.

`remove` is destructive and only removes user snippets. Built-ins are read-only.

`snippets.promote` is a destructive MCP/API-only action; there is no standalone
promotion CLI. It copies the retained raw source of a successful live Code Mode
execution into a user snippet. The `execution_id` is ephemeral, actor/route
scoped, admin-only, and retained only for successful admin executions. It is
lost on expiry, eviction, restart, or another gateway process.
Promotion persists source verbatim as plaintext, so never promote code containing
literal credentials. MCP may elicit confirmation. The HTTP API dispatches after
admin authorization, so its caller or operator must obtain explicit confirmation
before submitting the request. There is no promotion CLI and no payload-level
`confirm`. Use `force` to replace a user snippet and `shadow_builtin` only when
intentionally shadowing a built-in name.

## Execution Patterns

- Prefer `codemode.batch` for independent fail-soft calls. Use a custom wrapper
  or `Promise.allSettled` when you need bespoke labels, timings, or shaping.
- Chain calls when later params depend on earlier results.
- Wrap each call with timing and error capture.
- Return stable JSON fields: `snippet`, `input`, `summary`, `results`, `evidence`, `gaps`, `followup_calls`, `timings`.
- Keep responses compact; large Markdown, tables, screenshots, or manifests should be written with `writeArtifact("relative/path.md", content, { contentType })`. Return its `receipt.stash?.open_url`, which opens it for the person. A snippet that declares `tools` gets that copy only with `labby::stash` among them. Never return or save a file as base64 text.
- Include enough ids, URLs, labels, and raw evidence handles for follow-up verification.
- Code Mode final-result shaping may be enabled by the operator. It can shape the displayed final `result`, but it does not change values the snippet sees from `callTool()`/`codemode.*` during execution.
- Default `snippets.test` executes offline fixtures and evaluates their assertions, rule consumption and budgets against raw output. A snippet that itself returns `{ ok: false }` for an expected failure can assert `"/ok": false`. Only `live: true` invokes real tools: live tests inspect the pre-shape result, reject failed calls and shaping/truncation changes, and include a display `response`. `snippets.exec` returns the shaped display response when shaping is enabled.
- Truncation is not redaction. Do not return secrets and rely on output shaping to hide them.

## Validation Checklist

Before calling the work done:

- `name` starts with a lowercase ASCII letter or digit, continues with only
  lowercase ASCII letters, digits, hyphens, or underscores, and matches the
  filename/frontmatter.
- Description is non-empty.
- Body contains exactly the intended async arrow function.
- All upstream tool ids came from live gateway `codemode.search()`.
- The `tools` declaration is the intended narrow dependency set and does not
  exceed the caller/route authority.
- Tool params match upstream schemas.
- Optional inputs have defaults or code fallbacks.
- Required inputs fail fast with clear validation.
- Fan-out is bounded by explicit snippet limits and the Code Mode wall-clock/output budgets.
- `labby snippet validate` passes.
- An edited synthetic fixture passes `labby snippet test` for the snippet, or `labby snippet test --all` passes when changing shared built-ins with adjacent fixtures. Record live verification separately; an offline pass is not provider acceptance.
