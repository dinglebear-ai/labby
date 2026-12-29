---
title: "Skill Sources Service"
created: "2026-12-11"
updated: "2026-12-29"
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
| `skill_sources.list` | Each source with its redacted url, ref, path, interval, commit in use, last sync time and error (or why the whole source is refused), the folders that hold skills (or why one is left out), and every skill in the commit with its folder, description, `skill://` URI, skipped copies, and whether it is served, unlisted (only Code Mode finds it), shadowed by another source, or invalid (not served, with the reason). Also every [subagent](#subagents), with its plugin, file, tools, name in Codex, what Codex does not keep of it, and whether chats get it |
| `skill_sources.read` | One skill's `SKILL.md` and file list, read from the source's served commit |
| `skill_sources.sync` | Fetch one named source, or every source, now; a failed fetch is reported in the status and keeps the last commit live |
| `skill_sources.add` | Add a source, or update the one with the same name, in `config.toml`, then start syncing it. What it exposes stays as it is unless `expose_skills` or `expose_agents` is given |
| `skill_sources.expose` | Pick `skills` and `agents` for one source, or approve or revoke [Claude hooks](#claude-hooks) for one plugin |
| `skill_sources.remove` | Remove a source from `config.toml`; its skills stop being served and its cache is deleted (destructive) |

`add`, `expose` and `remove` edit `config.toml` under the host config lock with
`toml_edit`, so comments and other sections are preserved, and validate the
whole file before writing. The running daemon applies the change immediately;
the config watcher applies the same edit when it is made by hand.

## Where skills are found

A source with a `path` serves the skill folders directly under that path, and
nothing else. An empty `path` is the top level of the repository.

Without a `path`, Labby checks every place below and serves what it finds in all
of them. A skill is a folder with a `SKILL.md`.

| Order | Place |
| --- | --- |
| 1 | `skills/`, or the top-level folders of a repository without `skills/` |
| 2 | Groups inside `skills/`: `.curated`, `.system`, `.experimental`, then `skills/<group>/` by name |
| 3 | Plugins listed in `.claude-plugin/marketplace.json`, then `.agents/plugins/marketplace.json`, then `.claude-plugin/plugin.json`: the `skills/` of each plugin and the `skills` paths of its entry and `plugin.json` |
| 4 | `plugin/skills/` |
| 5 | `dist/plugins/*/skills/`, `plugins/*/skills/`, `plugins/*/.apm/skills/` |
| 6 | `.agents/skills/`, `.claude/skills/`, then every other `.<tool>/skills/` by name |
| 7 | `<tool>-plugin/skills/` by name |
| 8 | Each plugin’s `commands/*.md`, as single-file skills |

A command starts unlisted. Its filename without `.md` must be a valid skill
name. Labby supplies missing name and description fields and leaves argument
placeholders in the instructions. For example, `expose_skills = ["kit:brief"]`
lists `kit`’s `commands/brief.md`. A native skill takes precedence over a
command with the same name at the same exposure level.

Without `expose_skills`, auto-discovered marketplaces start with no skills
listed. Ordinary repositories and explicit skill paths keep listing their
native skills.

Plugins that a marketplace lists from another repository are not fetched until
you [add one](#plugins-in-other-repositories). Symlinks are never followed. A `SKILL.md` at
the top level of the repository itself is not served. At most 256 folders are
scanned for one source.

A skill may hold any kind of file, fonts and pictures included. Only its
`SKILL.md` has to be text. A file that is not text is read as base64 `blob`.

**One skill, several folders.** Repositories often hold one copy of a skill per
tool, and those copies usually differ. Each name is served once, from the first
folder in the order above whose copy is valid. The order depends only on the
files of the commit, so a fetch without a new commit never changes the choice.
`skill_sources.list` names the folder in use and every copy that was skipped,
says whether its `SKILL.md` is the same, and shows its description when that
differs, because two different skills can share a name. To serve another copy,
set `path` to its folder.

**Main and extra folders.** When step 1 finds a skill, its folder is the main
one and every other folder is extra. When it finds none, as in a marketplace,
all folders are main. The main folders of every source are read before any extra
folder, in the order the sources are listed, so what a repository keeps outside
`skills/` never replaces a skill from another source's main folders.

## Listed or found

A skill that every client lists takes room in every chat. `expose_skills` picks
the ones worth that. The rest of the source stays within reach: Code Mode's
`codemode.search`, `codemode.listSkills` and `codemode.readSkill` cover every
skill, listed or not, and an unlisted one can also be read by its URI.
`skills/list`, `resources/list` and the `skills` service leave it out.

Unlisted skills are loaded after all others. They never take a name or room from
a listed one, whichever source it is in, and one folder's unlisted skills that
break a [limit](#limits) are left out by themselves.

## Plugins in other repositories

A marketplace often lists plugins that live elsewhere. `skill_sources.list` names
them under `remote_plugins`, each with its description and with the `url`, `ref`
and `root` that `skill_sources.add` takes, and `added_as` once a source has it.
Labby fetches nothing before you add it. Entries that point to a local path, use
another scheme than `https://` or SSH, or have a login in the address are left
out.

An added plugin is a source like any other: it has its own name, stays in sync,
and can be removed alone. `expose_skills = []` adds it with nothing listed.

**Gateway, Plugins** in the web UI shows all of this by plugin: a switch for each
skill, subagent and MCP server, and the plugins of your marketplaces with a button to add
one, which starts with everything off. After your first visit, **New** marks
additions until you open the plugin or view the marketplace list. This browser
remembers item names for each source and signed-in user.

## MCP servers of plugins

A plugin can bring MCP servers, in its `.mcp.json` or under `mcpServers` in its
manifest. `skill_sources.list` names them under `servers`, and Labby starts or
contacts none of them until you turn one on: in **Gateway, Plugins**, which shows
first what it runs or connects to, or by passing its `spec` to `gateway.add`. From
then on it is an upstream like any other, with the same checks, sharing rules and
[exposure](GATEWAY.md).

- **`asks`** names the values that the plugin leaves to you, and where each goes:
  `text` replaces `${NAME}` in the `spec`, `bearer_token` is
  `bearer_token_value`, `secret_env` is an entry of `secret_env_values`, and
  `labby_env` has to be in Labby's own environment.
- **`upstream`** is there once it was turned on.
- **`refusal`** says why Labby cannot run it.

A server that runs a file of its plugin (`${CLAUDE_PLUGIN_ROOT}`) runs it from a
copy in `$LABBY_HOME/plugin-files/`. When the repository changes the plugin later,
the copy stays as it is and `upstream.outdated` is true, so an update runs only
after you ask for it. What such a server keeps under `${CLAUDE_PLUGIN_DATA}` is in
`$LABBY_HOME/plugin-data/`.

A server you turned on stays when its source is removed; remove it like any other.

## Claude hooks

Hooks start off. Under **Gateway, Plugins**, open a plugin and review its events,
matchers and actions. Choose **Enable hooks** and confirm to let Claude run them
with the chat's permissions. This applies to Claude chats started on this gateway,
across its configured accounts. The next source commit needs fresh approval.
**Turn off hooks** removes them the next time Claude starts. Running chats keep
their current files.

Labby reads `hooks/hooks.json` and inline or relative JSON definitions in the
Claude plugin manifest and marketplace entry. The definition must be safe to
display in full before it can be enabled. When a hook uses `${CLAUDE_PLUGIN_ROOT}`,
Labby points it at a copy of the plugin files under the same limits as subagents.
Claude loads the approved definition from the chat's local plugin folder. Labby
doesn't run it during discovery or approval, edit account settings, or send it
to Codex or linked hosts. Selecting a skill or subagent never enables hooks
in its Markdown frontmatter.

For the admin API, review the plugin's `definition` in `skill_sources.list` and
pass `hooks` to `skill_sources.expose` with its exact `plugin`, `revision` and
`enabled` set to `true` or `false`. The source stores only approved
`plugin:revision` pairs in `expose_hooks`. Wildcards are not accepted.

## Subagents

A source can also hold subagents: Markdown files with a `description` in their
frontmatter and instructions below it, as Claude Code reads them. Labby gives
the ones that `expose_agents` picks to every Claude and Codex chat that its
[agent host](./AGENT_HOST.md#labbys-own-library) starts. None is given out before
that. A `path` limits only where skills are looked for.

Labby looks in each plugin the repository lists or holds in `plugin/`,
`dist/plugins/*/` or `plugins/*/`, then in the repository itself:

| For | Files |
| --- | --- |
| Claude Code | the `agents` of the plugin's manifest, or else `agents/`; `.apm/agents/`; at the top level also `.claude/agents/` |
| Codex | `codex-agents/`, `.apm/agents/codex/` and `.codex/agents/`, as TOML |

A file without a `description`, such as a README, is no subagent. One name in one
plugin is listed once, from the first file. A repository that is no plugin goes
by its source's name, so `team:*` picks what is in the source `team` itself.

**Claude** gets the Markdown without inline hooks, in a plugin where the
subagent is `review-kit:security-reviewer`. [Claude hooks](#claude-hooks) require
separate approval. [MCP servers](#mcp-servers-of-plugins) reach chats through Labby.

**Codex** gets the repository's own Codex file unchanged when there is one.
Otherwise Labby converts the Markdown, as the
[Agent Package Manager](https://github.com/microsoft/apm) does: the name and
description stay, and the text becomes `developer_instructions`. Codex has no
place for the other fields. `codex_lost` lists them; a list of `tools` is one, so
**a converted subagent is not held to its tools in Codex**. The model of a Claude
subagent is left out too, and it runs on the chat's own. Codex does not know
plugins, so when two subagents have the same name, the later one is
`<plugin>-<name>`. A subagent in the person's own Codex folder or project keeps
its name, and Labby's is left out of that chat.

`${CLAUDE_PLUGIN_ROOT}` in a subagent stands for its plugin's folder. Labby then
keeps a copy of that folder, up to 512 files and 16 MiB, and puts its path in. A
larger plugin is not copied, and the subagent's `notes` say so.

What chats get is in `$LABBY_HOME/agent-library/`, one folder per version, so a
chat that is running keeps its files when a new commit comes in. It gets the new
ones the next time its agent starts. Labby removes old folders when it starts.

## Limits

All sources share the [first-party limits](./SKILLS.md#storage-and-recovery)
with bundled Skills, `$LABBY_HOME/skills`, and active Artifact Skills. Sources
are admitted after those, in configured order. A source that breaks a limit is
refused whole: every other source that fits is still served, and a later source
may provide a name the refused one also has. An extra folder that breaks a limit
is left out by itself, with the reason next to that folder in
`skill_sources.list`; the rest of its source is served.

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
