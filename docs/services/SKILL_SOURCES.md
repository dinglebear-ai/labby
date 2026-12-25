---
title: "Skill Sources Service"
created: "2026-12-11"
updated: "2026-12-11"
---

# Skill Sources Service

The `skill_sources` service manages the git repositories Labby ingests Agent
Skills from and keeps in sync (`[[skills.sources]]` in `config.toml`). Every
action except `help` and `schema` requires `lab:admin`: a source decides what
Labby serves as its own first-party `skill://labby/...` skills.

The generated [action catalog](../generated/action-catalog.md) is authoritative
for the exact action schema. [Runtime Configuration](../runtime/CONFIG.md#git-skill-sources)
owns the configuration keys, fetch behavior, precedence, and credential rules.

| Action | Effect |
| --- | --- |
| `skill_sources.list` | Each source with its redacted url, ref, path, interval, served commit, last sync time and error, and every skill in the commit with its description, `skill://` URI, and whether it is served, shadowed by an earlier source, or invalid. A skill clients cannot load is never `served`: one missing from the published skill set is `invalid` with a `reason`, and a source that is held back has no served commit and says why in `last_error` |
| `skill_sources.read` | One skill's `SKILL.md` and file list, read from the source's served commit |
| `skill_sources.sync` | Fetch one named source, or every source, now; a failed fetch is reported in the status and keeps the last commit live |
| `skill_sources.add` | Add a source, or update the one with the same name, in `config.toml`, then start syncing it |
| `skill_sources.remove` | Remove a source from `config.toml`; its skills stop being served and its cache is deleted (destructive) |

`add` and `remove` edit `config.toml` under the host config lock with
`toml_edit`, so comments and other sections are preserved, and validate the
whole file before writing. The running daemon applies the change immediately;
the config watcher applies the same edit when it is made by hand.

Surfaces: the `skill_sources` MCP tool and `POST /v1/skill_sources` (mounted
when API authentication is configured). There is no dedicated CLI command;
`labby` CLI users edit `[[skills.sources]]` directly.
