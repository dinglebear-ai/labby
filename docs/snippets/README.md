# Write snippets

A snippet is a small saved script that uses your MCP tools. Write it once, and your agents can run it by name, so they don't have to work out the same steps each time. It runs in Code Mode, a sandbox inside Labby, and gives back a short result.

A snippet is a Markdown or JavaScript file with one async function in it:

1. Choose one or more tools.
2. Fill in what each tool needs.
3. Say which calls run at the same time, and which wait for another.
4. Return the useful parts as JSON.

Whoever may use Code Mode (the `lab` scope) can run, test and write snippets. The read-only tool `codemode_read` can't run them. A snippet can do only what you could do yourself.

## Try one

This one needs no servers. Skip the first command if you already have a `hello-snippet`, because `snippet add` doesn't replace one without `--force`:

```bash
labby snippet add hello-snippet --code 'async ({ name = "world" }) => ({ greeting: "Hello, " + name + "!" })'
labby snippet run hello-snippet --param name=Ada
```

Under `result` you see `greeting : Hello, Ada!`.

## Built-in Snippet Upstreams

Labby comes with four snippets. They were written for one home server setup, so treat them as examples: to run them for real, you need servers with these names and the tools that each one lists. To test them with `labby snippet test`, you need none.

| Snippet | Servers it uses |
| --- | --- |
| [docker-host-inventory](docker-host-inventory.md) | `claude-macpoo` |
| [homelab-docker-inventory](homelab-docker-inventory.md) | `claude-macpoo`, also for the two snippets it runs |
| [homelab-ssh-targets](homelab-ssh-targets.md) | `claude-macpoo` |
| [homelab-readonly-pulse](homelab-readonly-pulse.md) | `time`, `dozzle`, `cortex`, `synapse` |

- [`homelab-readonly-pulse.md`](./homelab-readonly-pulse.md) asks Dozzle, Cortex, Synapse and the time server how things are, and changes nothing.
- [`homelab-ssh-targets.md`](./homelab-ssh-targets.md) finds your SSH names and checks which of them answer.
- [`docker-host-inventory.md`](./docker-host-inventory.md) lists what runs in Docker on one computer, and can compare the images with their registry.
- [`homelab-docker-inventory.md`](./homelab-docker-inventory.md) puts the last two together and saves one file.

## Make your own

In the web page, **Snippets** finds your tools and shows a form for each step. You can also write the file yourself. Both give the same plain Markdown file. [How the snippet editor works](../dev/SNIPPET_UI.md) has the details.

### Find the tools

Look at what is really there before you write. In Code Mode, `codemode.search()` finds tools and snippets by server, name or description. Each result has:

- `id`, such as `time::get_current_time` or `Axon::axon`
- `namespace`, which is the server, such as `time` or `Axon`
- `name`, such as `get_current_time` or `axon`
- `description`
- `kind`, `path`, `helper`, tags and a short signature
- facts about its safety, if the server gives any

`codemode.describe()` then shows exactly what one tool takes, and its `schema_status` says whether that is known. Use the IDs you get back. Don't guess.

### Call them

The ID is always `<upstream>::<tool>`, the server and the tool:

```js
await callTool("<upstream>::<tool>", params)
```

or shorter:

```js
await codemode.<upstream>.<tool>(params)
```

For example, for Axon's one tool:

```js
await callTool("Axon::axon", { action: "search", query: "mcp-ui rust" })
```

Labby checks each call against what the tool takes before it sends it. It unpacks the answers where it can: structured content comes as it is, text that is JSON is parsed, and mixed content keeps its MCP form.

In the web page, a form asks for these values: text, switches, numbers, lists to choose from, and JSON for anything larger. What you must fill in is marked. If something is missing or of the wrong kind, it says where:

```text
Axon::axon.params.action is required
time::get_current_time.params.timezone must be a string
github::search_repositories.params.perPage must be an integer
```

If a tool is too complex for a form, or doesn't say what it takes, you get **Advanced JSON**.

### Save it

Start the file with a short header:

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

- `name` has to be the file's name without its ending.
- `description` can't be empty. It can run over several indented lines (`>`, `|` or plain). `tags` can also have one tag per `- ` line.
- `inputs` says what the snippet takes. Labby then fills in defaults, refuses unknown names and wrong kinds, and stops if something you need to give is missing.
- `tools` lists every tool it uses. Labby then doesn't have to wake your other servers. Without it, Labby looks at all of them.

`labby snippet add` checks the code before it saves it, and adds a header if yours has none.

Without `inputs`, give defaults in the code:

```js
async (input) => {
  const host = input.host || "node-a";
  return { ok: true, host };
}
```

## Run it

**On the command line,** give each value with `--param key=value`. Labby reads it as the kind the snippet declares: text stays text (`ticket=4711`), and lists, objects and `json` are written as JSON (`hosts='["nas"]'`).

**From an app or a program,** use the action `snippets.exec`:

```json
{
  "action": "snippets.exec",
  "params": {
    "name": "homelab-readonly-pulse",
    "params": { "timezone": "UTC" }
  }
}
```

**In Code Mode,** you can find the `hello-snippet` from above:

```js
async () => {
  const found = await codemode.search({ query: "hello-snippet", kinds: ["snippet"] });
  const docs = await codemode.describe(found.results[0].id);
  return { found, docs };
}
```

and run it inside another script:

```js
async () => {
  const result = await codemode.run("hello-snippet", { name: "Ada" });
  await writeArtifact("greeting.json", JSON.stringify(result, null, 2), {
    contentType: "application/json"
  });
  return result;
}
```

An agent sees only the snippet's name, what goes in and what comes out. The code stays out of its context, which saves tokens, unless you ask it to read or change the code.

The result has to be something JSON can hold. You need admin access (`lab:admin`) to read a snippet's code, to replace or remove one, and to see in `snippets.list` the ones that people wrote.

## Check and test it

| Command | What it does |
| --- | --- |
| `labby snippet validate <name>` | Checks the code, the header and the inputs, and runs nothing. |
| `labby snippet validate draft --file draft-snippet.md` | The same for a file you haven't saved yet. `--code` takes the code itself. |
| `labby snippet test <name>` | Runs it with made-up answers from `<name>.test.json` beside it, or from `--fixture`. Calls no server. |
| `labby snippet test --all` | Tests every snippet, one after another, up to 100. |
| `labby snippet test <name> --live` | **Runs it for real, with your servers.** |

- `validate` can't tell whether your calls fit the tools. That shows when the snippet runs.
- A test without its file of answers, or with a broken one, fails. It never calls a server instead.
- A failed test ends with an exit code other than 0. With `--json` you still get the whole report.
- **`--all --live` can reach all your computers by SSH, and cost money with research services.** Read each snippet first.
- From an app, use `snippets.test` with `name` or `{ "all": true }`, and `live: true` for a real run. For one snippet you can send the made-up answers as `fixture`.

Tests use the real parser and the same sandbox, with made-up answers for `callTool()` and for `codemode.run()`, and `codemode.batch()` as it is. `writeArtifact()` only pretends to save. Searching, `codemode.<upstream>.<tool>()` and reading files don't work in a test, and make it fail. A test looks at the full result and has a limit for its size. To test for an error, expect `"/ok": false`. A real run also fails if a call failed, if nothing came back, or if Labby had to shorten the result. [Testing snippets](../dev/SNIPPET_TESTING.md) has all of it.

The built-in snippets have such tests, and our CI runs them (`builtin_snippet_fixtures`). To run them yourself, use `labby snippet test --all --json` with a Labby folder of its own. They show that the snippets work as written. They don't show that your servers still offer the same tools, or that SSH works.

## Save a script that worked

After a script ran well in Code Mode, you can keep it. You need admin access for that. Each run has an `execution_id`:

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

- Do it soon. Labby keeps the script only in memory, and it is gone after a while or after a restart. There is no command for this.
- **Read the script first, and never save one with a password or key in it.** It is stored word for word, for anyone who can read the file.
- This counts as an action that can destroy something, so an app may ask you first. The web API doesn't ask: it does it at once if you are an admin. `confirm` is not a parameter.

## Write snippets that last

Start with the inputs, then small helpers, and then a limited number of calls:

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

- Put everything that someone may want to change into one `input` near the top.
- Set a limit for how many calls it makes, such as `maxEvidenceUrls`, `maxResults` or `maxToolCalls`.
- Note how long each call took, and its error if it failed.
- Return JSON with fixed names, and not a long text. An agent can turn it into text later.
- Return the addresses, IDs and names that someone needs to check the result or go on.
- Keep the result short. If something is missing, suggest the next call.

A good result looks like this:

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

### Calls at the same time, and calls that wait

Use `codemode.batch` for calls that don't need each other. If one fails, you keep the others, and can say which one failed:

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

Use `await` when a call needs the result of another:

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

Most useful snippets do both: ask widely, choose the best, and then look closer. In the web page you do this by naming the step that another one needs (`$steps.stepId.path`). Steps that need nothing run together, and if one fails, those that need it are skipped.

### Save large results as files

Return a short receipt, and write anything large into a file, such as a report or a table:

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

- The result itself still has to fit `[code_mode].max_response_bytes` and `[code_mode].max_response_tokens`.
- Files go to `$LABBY_HOME/code-mode-artifacts/<run_id>/`. The name can't be empty, start at the top of the disk, contain `..` or lead out through a link.
- A file can have up to 8 MiB, unless you change the limit.
- The receipt has the name, the size, the kind and a SHA-256 checksum.
- `contentType` is a simple `type/subtype` in ASCII, up to 256 bytes. Without it you get `text/plain`.

### Offer it as a prompt

If you offer a snippet as an MCP prompt, let the prompt only name the snippet, its inputs, what comes back and when to use it. Don't repeat the steps there. Then you can change the snippet, and the prompt stays right.

## Is it ready?

- It uses IDs that `codemode.search()` gave you.
- It is one `async () => { ... }` function, with clear inputs and a limit on its calls.
- It notes time and errors for each call, and returns JSON.
- It gives enough to check the result.
- It doesn't only fit one page, repository or result.

Two older examples, `worktree-identity` and `unraid-linear-pr-triage`, no longer come with Labby. We keep them in `crates/labby/tests/fixtures/snippets/` for tests.
