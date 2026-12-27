---
title: "Skill Sources Service"
created: "2026-12-11"
updated: "2026-12-25"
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
| `skill_sources.list` | Each source with its redacted url, ref, path, interval, commit in use, last sync time and error (or why the whole source is refused), and every skill in the commit with its description, `skill://` URI, and whether it is served, shadowed by an earlier source, or invalid (not served, with the reason) |
| `skill_sources.read` | One skill's `SKILL.md` and file list, read from the source's served commit |
| `skill_sources.sync` | Fetch one named source, or every source, now; a failed fetch is reported in the status and keeps the last commit live |
| `skill_sources.add` | Add a source, or update the one with the same name, in `config.toml`, then start syncing it |
| `skill_sources.remove` | Remove a source from `config.toml`; its skills stop being served and its cache is deleted (destructive) |

`add` and `remove` edit `config.toml` under the host config lock with
`toml_edit`, so comments and other sections are preserved, and validate the
whole file before writing. The running daemon applies the change immediately;
the config watcher applies the same edit when it is made by hand.

## Limits

All sources share the [first-party limits](./SKILLS.md#storage-and-recovery)
with bundled Skills, `$LABBY_HOME/skills`, and active Artifact Skills. Sources
are admitted after those, in configured order. A source that breaks a limit is
refused whole: every other source that fits is still served, and a later source
may provide a name the refused one also has.

What a refused source serves depends on what no longer fits:

- **A new commit does not fit.** It is not published. The source stays on its
  previous commit, and the new one is tried again at every interval. A source
  with no previous commit serves nothing.
- **The commit in use no longer fits**, because the directory, an Artifact, or
  an earlier source grew. The source serves nothing. It comes back at the next
  rescan or sync that has room for it, without a new commit.

`skill_sources.list` gives the reason in the source's last error, with the limit
and the size needed, and marks the skills it leaves out as invalid. Labby also
logs a warning.

When the Skills in `$LABBY_HOME/skills` themselves break a limit, nothing new is
published, from the directory or from any source: what was live stays live, and
after a start only bundled Skills and active Artifact Skills are served. A skill
that is not served for this reason is marked invalid and its source's last error
says so. The next rescan or sync after the directory fits again publishes it.

An Artifact activation that would exceed a limit is still refused; it does not
displace a source that is being served.

Surfaces: the `skill_sources` MCP tool and `POST /v1/skill_sources` (mounted
when API authentication is configured). There is no dedicated CLI command;
`labby` CLI users edit `[[skills.sources]]` directly.
