---
title: "Memory Service"
created: "2027-01-01"
updated: "2027-01-01"
---

# Memory Service

The `memory` service keeps short facts for a person, such as a preference, a
rule or a decision, and finds the few that fit what they write. Every program
that the person uses with Labby shares the same facts. In the web UI they are
under **Workspace › Memory**.

The generated [action catalog](../generated/action-catalog.md) has the exact
schemas.

| Action | Effect |
| --- | --- |
| `memory.save` | Remembers one fact. `saved` is false when it was there already |
| `memory.search` | The facts that fit a question, the best first |
| `memory.recall` | The few facts that clearly fit a message, for an app that runs chats |
| `memory.list` | All facts, the newest first, 100 at a time |
| `memory.edit` | Changes a fact's text. It needs the text as it was read |
| `memory.forget` | Deletes a fact (destructive). It needs the text as it was read |
| `memory.import` | Saves up to 500 facts at once |
| `memory.settings` | Shows or changes whether memory is on |

An edit or a deletion whose `previous_text` is no longer the fact's text fails
with `conflict`, so nobody overwrites a change they have not seen.

## Whose facts

A fact belongs to the person who saved it, or whose agent did. No action takes
another person's name, no Team shares facts, and an administrator has no way to
read another person's through Labby. Each person's facts are in a file of their
own, `~/.labby/memory/<hash>.db`, which only the account that runs Labby can
open. A caller that no person stands behind, such as a Team route, gets
`forbidden`.

Agents reach the service over MCP. They cannot import facts or turn memory on or
off: only the person can, in the web UI or over the HTTP API
(`POST /v1/memory`).

## What is kept

- A fact has 1 to 1,000 characters, and a person has up to 2,000 facts. A save
  after that fails with `quota_exceeded` and deletes nothing.
- A text that looks like it holds a password, a token or a key is refused with
  `invalid_param`. So is an edit to one, and an import leaves it out and says so.
- The same text is kept once. Saving it again changes nothing, and an edit to the
  text of another fact fails with `conflict`.

While memory is off, facts stay, and can only be listed and forgotten. Saves,
edits and searches fail with `conflict`, and `memory.recall` returns nothing.

## How facts are found

A search compares both words and meaning. Meaning comes from a small language
model, all-MiniLM-L6-v2, that runs inside Labby on the processor: no text leaves
the machine for it. Labby fetches the model's two files (about 24 MB) from
Hugging Face the first time somebody uses their memory, checks them against
fixed SHA-256 sums, and keeps them in `~/.labby/memory/model`. Until they are
there, facts are found by their words alone. When they cannot be fetched,
`memory.settings` says why in `problem`, and Labby tries again after ten minutes.

| Variable | Effect |
| --- | --- |
| `LABBY_MEMORY_OFFLINE=1` | Never fetches the model, so facts are found by their words alone |
| `LABBY_MEMORY_MODEL_URL` | A mirror with `tokenizer.json` and `onnx/model_quantized.onnx`. The sums stay the same |

`memory.recall` is stricter than a search, because its facts go into a chat that
did not ask for them: a fact must share a name or two words that carry meaning
with the message, or be close to it in meaning. It returns at most three facts and 900
characters, unless asked otherwise, and quotes them as data that gives no
instructions.

## Labby's own chats

The [agent host](./AGENT_HOST.md#memory) recalls facts for each message a person
sends in a Labby chat. Nothing else needs to ask for them.
