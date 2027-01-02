---
title: "How snippets work"
created: "2026-08-18"
updated: "2027-01-02"
---

# How snippets work

Snippets are small saved scripts that use your MCP tools. To write your first one, read [Write snippets](../snippets/README.md). This page has the rules: who may do what, how two people edit without getting in each other's way, what Labby remembers about a run, and how tests work.

They are kept by the `snippets` service, and run in Code Mode. The [action list](../generated/action-catalog.md) has the exact fields.

## Who may do what

| You want to | You need |
| --- | --- |
| Check a snippet's code (`snippets.validate`) | Nothing special |
| Run, test or make one (`snippets.exec`, `.test`, `.create`) | To be allowed to use Code Mode: the `lab` scope, or the computer Labby runs on. Read-only access isn't enough |
| Replace a snippet (`force: true`), or use the name of a built-in one (`shadow_builtin: true`) | `lab:admin`, because all people of a Labby share the same snippets |
| Remove one, keep a script that ran, or turn one off (`.remove`, `.promote`, `.set_agent_access`) | `lab:admin` |
| Read code and records (`.get`, `.preview`, `.replay`, `.receipt`, `.history`, `.artifact`, `.fixture`), or run with `expected_preview_fingerprint` | `lab:admin` |
| See in `snippets.list` what people wrote | `lab:admin`. Others see only the built-in ones |

These rules are the same on the web API (`/v1/snippets`, `/v1/palette/execute`), over MCP and in Code Mode. Commands that work on this computer's own snippets, and MCP over stdio, count as its owner. Commands for another Labby count as the sign-in they send.

**A snippet can't do more than you.** Every call in it runs as you, with your rights and the limits of the address you use. Its `tools` can only make that smaller.

Making, keeping and removing a snippet count as actions that can destroy something, because others may run the code later by its name.

Over MCP, the tool is `snippets`, or `labby::snippets` in Code Mode where that offers [Labby's own tools](../dev/CODE_MODE.md). Ask it for `help` and `schema`. So an agent can do what the commands do, without a terminal.

## Built-in snippets and yours

Labby carries a few snippets and their tests inside. You can't change those. Yours are in `$LABBY_HOME/snippets`. To use the name of a built-in one, you have to say so with `shadow_builtin: true`, or `labby snippet add --shadow-builtin`. Otherwise you get `confirmation_required`.

If your file with a built-in's name is broken, the name doesn't work. Labby never runs the built-in one in its place. `snippets.list` shows such problems in `diagnostics`, and the web page shows which of the two counts.

If Labby isn't allowed to read a file, the snippet is left out until that changes. If reading or checking fails for another reason, the log names the file and why, and Labby tries again at the next search. Until you fix or remove the file, `codemode.search` is slower.

## Say which tools a snippet uses

`tools` in the header is a list of exact names, `<upstream>::<tool>`:

- **Without it**, the snippet can use all that you can. Labby then has to look at all your servers.
- **With `[]`**, it can use no tools of your servers.
- **With names**, it can use exactly those, if you may use them too. Your other servers aren't woken.

It can have up to 128 different names of up to 1,024 bytes each. Names of Labby's own parts, broken names and a second `tools` are refused.

A snippet that runs another one with `codemode.run()` passes on its own limits. At an address with limits, that can't get around them.

## Turn one off

`labby snippet disable NAME` turns a snippet off for agents, and `labby snippet enable NAME` turns it on again. Over the web API it is `snippets.set_agent_access` with `name` and `allowed`. All start on, and `snippets.list` shows it as `agent_access`.

- For agents, a snippet that is off doesn't exist. They don't find it, every action with its name gives `not_found`, and no script can run it.
- You still see it and run it with the commands and the web page. An agent can turn one off, but not on again.
- This depends on how you get in, and not on who you are.
- It goes by the name. It holds for a built-in one and for yours with the same name, and stays when you edit it. Removing your snippet forgets it, unless there is another with that name.

The names are in `$LABBY_HOME/snippets/.switched-off.json`. **If that file is damaged, all snippets are off for agents** until you repair or delete it. An older Labby doesn't know the file and offers them all.

## Inputs, and two people editing

If a snippet declares its inputs, unknown names and wrong kinds are refused. `null` works only with `nullable: true`. Something you have to give has to be there, or have a default. What you leave out and has no default is `null` in the script.

When you open a snippet you get its `content_digest`, a SHA-256 of the exact file. Send it back as `expected_digest` with `force: true`. If someone changed the file meanwhile, you get `conflict`, and have to load it again. The web page does this for you.

Only one change is written at a time. If another takes longer than 1.5 seconds, you get `conflict` with `existing_id: snippet-write-lock` and `side_effects: none_expected`, and can try again. A file is always written completely or not at all.

## On which Labby do the commands work?

If you chose a Labby, with `--server`, `--context`, a saved context or `LABBY_SERVER_URL`, all `labby snippet` commands work there: `list`, `get`, `add`, `validate`, `remove`, `run`, `test` and `fixture`. They don't read or change the snippets on your computer. Questions, previews and results name the server (`server` in JSON).

If you chose none, they use this computer's snippets. If a Labby runs here, `labby snippet run` and `test --live` take the code from your files and run it there. It isn't saved there, and its `tools` count as usual. An older Labby that can't do that refuses, so that it doesn't run another snippet with the same name.

A few details for programs: the code goes along as `body`, with `source_format` `markdown` or `javascript`. An `expected_preview_fingerprint` can't be used with it, because that belongs to a saved snippet. The record of the run belongs to the address and sign-in it was sent to, and holds a digest of the code, and not the code. `--team-id` alone doesn't switch to a Team's address.

## What Labby remembers about a run

Each run has an `execution_id` and a `receipt_status`: `persisted` (there is a record), `disabled` or `unavailable`. If the record fails, the run still counts. **Never repeat a run that changes things just because its record is missing.**

`snippets.history` lists your runs, and `snippets.receipt` shows one. Only the person who ran it can see it, as an admin and at the same address with the same rights. Another admin can't.

- **A record has** the digests of the code and inputs, the tools it could use, Labby's version, where it came from, times, how it ended, size and digest of the result, and its first 32 calls and 16 files, with a count of those left out.
- **It doesn't have** the code, the inputs, the log or the results. Digests of the calls' inputs are kept only if tracing of parameters is on. Those that start with `trace-sha256:` are made after secrets are removed, and older ones with `sha256:` were made differently.
- **Labby keeps** up to 1,000 records, and 100 for one person and address, for seven days and up to 64 KiB each. What is gone, or not yours, gives `unknown_execution`.
- **`started`** means that the end wasn't noted, for example because Labby was stopped. It doesn't mean that it still runs.
- If the journal is off or broken, you get `journal_unavailable`.
- Some old records of runs at a Team's address belong to the Team's shared sign-in, and can't be shown to one person anymore. They aren't deleted.

`snippets.history` can filter by `name`, and gives 1 to 50 at a time (20 by default), newest first. Its `cursor` works only for the same question.

`snippets.artifact` gets a file of a run, by `execution_id` and `path`. It gives up to 8 MiB, within five seconds, and only if size and SHA-256 are still right. If the file is gone or changed, you get `artifact_unavailable`. Very old records can't give files. The web page downloads them, and never shows a path or opens HTML.

## Look before you run, and run again

`snippets.preview` shows what a snippet would use without running it: which tools are there, what they say about safety, where each input comes from, and what it can't know. It doesn't try out the code, so it can't tell which way the script will go or what it passes on.

It gives you a fingerprint. Send that as `expected_preview_fingerprint` with `snippets.exec`, and the run is refused if the code, the inputs, the settings, the tools or your rights have changed since. One of your servers can still change a tool right after that.

`snippets.replay` runs today's version of a snippet once more. You send the old `execution_id`, the inputs, the fingerprint of a new preview and, in `acknowledged_drift`, everything that has changed or can't be compared. It doesn't go on where an old run stopped, and never runs by itself.

## Steps in the web page

The editor makes snippets from named steps. Each value can be fixed, an input (`$input.query`), or something from another step (`$steps.lookup.items.0.id`, or all of it with `$steps.lookup`). From that Labby knows which step has to wait. You can also say it yourself.

Steps that don't wait for each other run together. Each ends as `succeeded`, `failed` or `skipped`. If one fails, those that need it are skipped and the others go on. The result has all of them, with `ok` and `all_ok`.

The fields come from what the tool says it takes. If that is too large or unknown, there is a JSON field. Labby suggests connections only where they are clear, and refuses steps that are missing, doubled or wait for each other in a circle. If a value isn't there when it runs, that step fails. See [how the snippet editor works](../dev/SNIPPET_UI.md).

## Tests

A test runs the snippet with made-up answers from `<name>.test.json` beside it, or from a file you name. If the file is missing or wrong, the test fails. **It never uses your real servers unless you add `--live`** (`live: true`).

```bash
labby snippet validate example --file ./example.md
labby snippet test homelab-readonly-pulse
labby snippet test example --fixture ./example.deep.test.json --param deep=true
labby snippet test --all
labby snippet test homelab-readonly-pulse --live
```

A failed test ends with an exit code other than 0, and `--json` still gives the whole report. `--all` tests up to 100 snippets, one after another. It fails if one has no test or can't be read, or if there are none. Programs use `snippets.test` with `name` or `all: true`, inputs in `params`, and `fixture` or `live: true` for a single one.

### The file with made-up answers

```json
{
  "calls": [
    {
      "tool": "github::get_me",
      "match": {},
      "result": { "login": "fixture-user" }
    }
  ],
  "expect": { "/login": "fixture-user" },
  "budgets": {
    "wall_clock_ms": 20000,
    "tool_calls": 1,
    "output_bytes": 16000
  }
}
```

- `calls` has one rule for each call. `match` compares some of the inputs: those you name have to be equal. A rule counts once, unless `times` says more.
- In place of `result`, a rule can have `error: {"kind":"network_error","message":"synthetic failure"}`.
- `expect` names places in the result (JSON Pointer) and what has to be there.
- You can also compare the whole result with a stored one. `ignore_paths`, such as `["/summary/elapsedMs"]`, leaves out what changes each time.
- If the snippet declares `tools`, each rule has to use one of them. Anything unknown in the file is refused.

A test fails on a call without a rule, a rule that wasn't used, an error, a wrong result, or a limit that was broken. Catching the error in the script doesn't help. To test for a failure, expect `"/ok": false`.

**Put nothing real in these files:** no passwords and nothing personal. Labby doesn't record real answers for you.

`labby snippet fixture <name>` writes a first version, from what your tools say they take, and runs none of them. It makes one call for each tool. The branches and the results to expect are up to you.

| Option | What it does |
| --- | --- |
| `--tool` | Names the tools, for a snippet without `tools` |
| `--check` | Compares a saved file with your tools of today, and fails if they differ |
| `--schemas` | Uses saved descriptions of the tools, offline |
| `--results` | Takes your made-up answers |
| `--variant minimal` | Leaves out what isn't needed |
| `--output` | Writes to a new file, and only if it is complete |

`snippets.fixture` gives the same without saving. With `schemas` in the file, the test also checks inputs and answers against the saved descriptions, which carry a SHA-256. [Testing snippets](../dev/SNIPPET_TESTING.md#generating-schema-backed-fixtures) has more.

### What a test can do

Tests use the real parser and sandbox, without any server, key or file. `callTool()` and `codemode.batch()` work, and `codemode.run()` and `writeArtifact()` with made-up answers. Searching and the short form of calling tools don't. A snippet that another one runs needs its own test.

| Limit | Default | Most |
| --- | --- | --- |
| Time | 20,000 ms | 30,000 ms |
| Calls | 40 | 512 |
| Size of the result | 16,000 bytes | 16,000 bytes |
| Size of the file | | 512 KiB |

The report has time, calls, size, a guess at the tokens (bytes divided by 4) and how many calls ran at once. The times say nothing about your real servers.

With `--live`, all your usual limits hold. It fails if a call failed, or if the result had to be changed or cut. It never changes your settings or repairs a server.

### Limits of checking

Four snippets are checked at once, each in a process of its own, so one that crashes harms nothing else. One that can't start within 10 seconds fails, with `rate_limited` if others are in the way. One that takes longer than 10 seconds counts as broken, and is tried again after 5 minutes. Results are remembered by the content of the file, for up to 128 snippets and 8 MiB, and not for files over 2 MiB. See [how fast it is](../dev/SNIPPET_PERFORMANCE.md).

## Read more

- [Test snippets](../dev/SNIPPET_TESTING.md)
- [Code Mode](../dev/CODE_MODE.md)
- [Write snippets](../snippets/README.md)
- [Gateway](./GATEWAY.md)
- [How services work](../dev/SERVICES.md)
