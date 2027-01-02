---
title: "Skills from Git repositories"
created: "2026-12-11"
updated: "2027-01-02"
---

# Skills from Git repositories

Labby can follow a Git repository that holds skills, and keep them up to date for your agents. Such a
repository is called a source. In the web page, you manage them under **Gateway**, then **Skills** and
**Plugins**. In `config.toml` each is a `[[skills.sources]]`.

You need admin access (`lab:admin`), because Labby gives these skills out as its own, as
`skill://labby/...`. Add only repositories that you trust.

These are the actions of the `skill_sources` service. The [action list](../generated/action-catalog.md) has the exact fields,
and [Settings](../runtime/CONFIG.md#git-skill-sources) has the keys, how often Labby looks, what counts first, and the
rules for passwords.

| Action | What it does |
| --- | --- |
| `skill_sources.list` | Each source with its address (without secrets), ref, path, interval, commit in use, last sync time and error (or why the whole source is refused), the folders that hold skills (or why one is left out), and every skill in the commit with its folder, description, `skill://` URI, skipped copies, and whether it is served, off, unlisted (only Code Mode finds it), shadowed by another source, or invalid (not served, with the reason). Also every [subagent](#subagents), with its plugin, file, tools, name in Codex, what Codex does not keep of it, and whether chats get it |
| `skill_sources.read` | One skill's `SKILL.md` and file list, read from the source's served commit |
| `skill_sources.sync` | Fetch one named source, or every source, now; a failed fetch is reported in the status and keeps the last commit live |
| `skill_sources.add` | Add a source, or update the one with the same name, in `config.toml`, then start syncing it. What it exposes stays as it is unless `expose_skills`, `expose_agents` or `only_skills` is given. With `create`, a name that is taken is refused with `conflict` |
| `skill_sources.expose` | Pick the skills and subagents of one source that are given out, as `skills` and `agents`; `null` goes back to the default. Each list replaces the one before it, so when two people change one source at the same time, the last one wins |
| `skill_sources.keep_server` | Copy the plugin files that one [MCP server](#mcp-servers-of-plugins) runs; it starts nothing |
| `skill_sources.set_agent_access` | Turn one skill (`name`, `skill`, `allowed`) on or off, and answer once clients can or cannot load it |
| `skill_sources.remove` | Remove a source from `config.toml`; its skills stop being served and its copy is deleted. You can't undo this |

`add`, `expose`, `set_agent_access` and `remove` edit `config.toml` under the host config lock with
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

Plugins that a marketplace lists from another repository are not fetched until
you [add one](#plugins-in-other-repositories). Symlinks are never followed. A `SKILL.md` at
the top level of the repository itself is not served. At most 256 folders are
scanned for one source, and at most 256 plugins and 256 of their MCP servers are read.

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

## Show a skill in every chat, or let agents find it

A skill that every client lists takes room in every chat. `expose_skills` picks
the ones worth that. The rest of the source stays within reach: Code Mode's
`codemode.search`, `codemode.listSkills` and `codemode.readSkill` cover every
skill that is not [off](#turn-a-skill-off), listed or not, and an unlisted one can also be read by its URI.
`skills/list`, `resources/list` and the `skills` service leave it out.

Unlisted skills are loaded after all others. They never take a name or room from
a listed one, whichever source it is in, and one folder's unlisted skills that
break a [limit](#limits) are left out by themselves.

In `skill_sources.list`, `exposed` says whether `expose_skills` picks a skill,
also when another source has its name and it is not the one that is served.

## Turn a skill off

Every skill of a source starts on, also one that a later commit adds. While a
skill is off, the source keeps syncing it but Labby does not serve it: it is not
listed, `skills/get` and `resources/read` do not find it, and it uses no room in
the limits. `skill_sources.list` marks it `off` and `agent_access: false`. Its
name is free meanwhile, so a later source that has the same skill serves its own
copy; each source has its own switch. Off covers every folder of the source that
has the skill, so no other copy of it there takes its place, and it wins over
[what the source exposes](#show-a-skill-in-every-chat-or-let-agents-find-it): Code Mode does not find it either.

MCP callers do not see a skill that is off in `skill_sources.list`, and cannot
read it or turn it on. The HTTP API shows it and switches it.

The names are kept as `disabled_skills` of the source in `config.toml`. They
survive `skill_sources.add` for the same source name, and a commit that drops the
skill and one that brings it back. Removing the source forgets them. A Labby
version from before this key refuses a `config.toml` that has it, so turn every
skill on before going back to one.

When a switch cannot be applied because your own skills break a limit
(see below), the action answers `conflict` and the skill stays `served` in the
list until they fit.

## Use only some skills

A source with `only_skills` uses the skills it names and nothing else of the
repository. The others do not exist for clients, Code Mode included, and
`skill_sources.list` leaves them out. An empty list uses none, which keeps a
repository in Stash only to [browse](DISCOVER.md). Discover adds to the list when
you add one more skill. Unlike `disabled_skills`, it also leaves out a skill that
a later commit adds. A Labby version from before this key refuses a `config.toml`
that has it.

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
one, which starts with everything off.

## MCP servers of plugins

A plugin can bring MCP servers, in its `.mcp.json` or under `mcpServers` in its
manifest. `skill_sources.list` names them under `servers`, and Labby starts or
contacts none of them until you turn one on: in **Gateway, Plugins**, which shows
first what it runs or connects to, or by passing its `spec` to `gateway.add`. When
it has `files`, call `skill_sources.keep_server` with them first. From then on it is a server like any other of yours, with the same checks, sharing rules and
[exposure](GATEWAY.md).

- **`asks`** names the values that the plugin leaves to you, and where each goes:
  `text` replaces `${NAME}` in the `spec`, `bearer_token` is
  `bearer_token_value`, `secret_env` is an entry of `secret_env_values`, and
  `labby_env` is a variable in Labby's own environment that the plugin wants sent
  to its server. The web UI shows its name and the host it goes to, and adds the
  server only after you allow it.
- **`upstream`** is there once it was turned on, with the `target` that it runs or
  connects to now.
- **`refusal`** says why Labby cannot run it. Labby refuses a server that asks for
  a variable that Labby itself uses, or that holds the key of another server, one
  that sets `cwd`, and one with an argument, variable or header that is not text.

A server that runs a file of its plugin (`${CLAUDE_PLUGIN_ROOT}`) runs it from a
copy in `$LABBY_HOME/plugin-files/`. Listing copies nothing: `skill_sources.keep_server`
makes the copy, and refuses with `conflict` when the plugin has changed since it was
listed. A copy that no server runs is removed after an hour, the next time a copy
is made or a source is removed. What such a server keeps under
`${CLAUDE_PLUGIN_DATA}` is in `$LABBY_HOME/plugin-data/<source>/<plugin>/`.

**When the plugin changes.** The server you turned on stays as it is, and
`upstream.outdated` is true when the plugin now has another command, address,
environment, header or file. The switch only turns on or off what you approved
before. **Update** shows what the plugin holds now and asks for its values again.
It replaces the command or address, the environment and the headers together.
Keys that are stored apart stay, unless the address now has another scheme,
host or port: then `upstream.asks` names them again, and `upstream.moved` is true.

A server you turned on stays when its source is removed; remove it like any other.

Labby does not run a plugin's hooks.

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

**Claude** gets the file as it is, in a plugin that holds nothing else, so the
subagent is `review-kit:security-reviewer` there. The plugin's hooks do
not run, and its [MCP servers](#mcp-servers-of-plugins) reach chats through Labby.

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

All sources share the [limits](./SKILLS.md#storage-and-recovery)
with the skills inside Labby, those in `$LABBY_HOME/skills` and the ones you turned on in the artifact
library. Sources come after those, in the order of your settings. A source that breaks a limit is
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

## Where you can use it

There is the `skill_sources` MCP tool and `POST /v1/skill_sources`, which needs a sign-in to be set up for the web API. There
is no command for it. On the command line, edit `[[skills.sources]]` in `config.toml`.
