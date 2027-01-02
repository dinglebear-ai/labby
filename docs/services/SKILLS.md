---
title: "Keep and share skills and other artifacts"
created: "2026-08-26"
updated: "2027-01-02"
---

# Keep and share skills and other artifacts

An artifact is something an agent can use that Labby keeps for you, with all its versions. A skill, which is a set of instructions, is one kind. In the library you write skills, try new versions, go back to old ones, and choose who sees them.

Agents get skills through the MCP Skills extension: `skills/list` shows them, `skills/get` opens one, and `resources/read` reads its files. You manage them with the `artifacts.*` actions, on the web page, or on a card that Labby shows inside a chat. The older actions `skills.list`, `skills.search`, `skills.get` and `skills.read` still work on the command line and the web API, and only read.

For the exact protocol, see [the Skills extension](../contracts/skills-extension.md).

## Write, turn on, go back

Saving a skill and giving it to agents are two steps:

1. **Write and save.** `artifacts.create`, `.save` and `.import` store a version that never changes again. Agents don't get it yet.
2. **Turn it on.** `artifacts.activate` gives agents exactly one version. `artifacts.rollback` goes back to an older one. Each skill appears to agents as soon as Labby has published the new set.
3. **Turn it off.** `artifacts.deactivate` takes it away from agents and keeps every version.
4. **Put it away.** `artifacts.archive` hides it from others. You and admins keep its history, and turning a version on brings it back.

After each change, ask for the list again. Labby sends no message that the library changed.

| For | Actions | What to know |
| --- | --- | --- |
| Looking | `artifacts.search`, `.list`, `.get`, `.history`, `.read` | You see only what you may see. Only `.read` gives you a file's text, one file at a time |
| Writing | `artifacts.validate`, `.create`, `.save` | Text files in UTF-8. Validating changes nothing, and saving turns nothing on |
| Turning on | `artifacts.activate`, `.deactivate`, `.rollback`, `.refresh` | You name the exact version. The change happens completely or not at all |
| Getting from elsewhere | `artifacts.import`, `.import_batch` | An exact version, from a source in Labby's settings. You can't pass in an address, a path, file contents or a password |
| Following someone else's | `artifacts.transfer_options`, `.pin`, `.follow_managed`, `.follow_update`, `.fork_personal` | See what you may do with it, keep a copy that follows it, or make one of your own |
| Putting away | `artifacts.archive` | Others no longer see it. You and admins keep its history |

**To save an edit,** send the `expected_revision_id` you got when you opened the skill. Then you can't overwrite a change by someone else, and changes to other skills don't get in your way. If you need the whole library to be unchanged, send `expected_library_version`. If you send both, both have to match.

**Each change needs an `idempotency_key`**, a name you make up for it. If you don't know whether a change worked, send it again with the same key and the same data. You get the first answer back, and nothing happens twice.

## Who can see a skill

- A new skill is **private**: only you and admins can find and read it.
- A **shared** skill can be read by everyone in the company while it is turned on.
- Only you and admins can change it.
- If you may not see something, Labby doesn't tell you that it exists.

Labby checks this at the last moment, from your sign-in. What an app claims about your name, role or email counts for nothing. Lists never show who owns something by name, where it came from exactly, paths, passwords or file contents. `allowed_actions` says what you can do with an item right now.

At an address that belongs to a Project or a Team, calls stay in it: `x-labby-project-id` and `x-labby-team-id` may repeat it, but can't choose another. If a loadout turns tools off, the `artifacts` tool is off too. `artifacts.transfer_options` really fetches the version, so it needs the same rights as `artifacts.import`.

The card in the chat gets everything through the app. It never goes to other addresses, reads files on your computer, keeps passwords or decides who may do what.

## Skills that come with Labby

Labby has four skills inside: `using-labby`, `using-codemode`, `using-snippets` and `making-pages`. Agents find them at `skill://labby/<name>/SKILL.md`, over `labby mcp` and over HTTP at `/mcp`. At an address with a loadout, they show only if the loadout has skills turned on. The same goes for your own skills in `$LABBY_HOME/skills`.

### If a skill shows twice

Claude Code names a skill from a server `<server>:<skill>`, and doesn't notice that you also have it on your computer. The Labby plugin installs these skills locally, so its connection tells Labby to leave them out of the list. If you have a copy from elsewhere, such as `~/.claude/skills/using-labby`, do one of these:

- Set `LABBY_MCP_NO_BUNDLED_SKILLS=1` in the entry for Labby in that app, or start it with `labby mcp --no-bundled-skills`.
- Block Labby's copy in Claude Code, with a rule such as `Skill(labby:using-labby)`. `/mcp` shows the server's name.
- Delete the copy on your computer.

The first one only takes these four out of `skills/list` on that connection. An agent that knows a skill's address can still open it, and all other skills stay. An older Labby ignores the setting. Over HTTP there is no such setting for one app. Labby can't see what an app has installed, and the extension has no way to say so.

## Skills from a folder

Put your own skills in `$LABBY_HOME/skills`. Labby watches the folder, and a few moments after you save, agents have the change. Apps that asked for it get `notifications/resources/list_changed`. On systems that can't watch a folder, Labby looks every five seconds.

- `.git`, `__pycache__`, `.DS_Store` and `Thumbs.db` are left out.
- If a skill in the folder has the same name as one that is turned on in the library, the library's counts. The other one returns when you turn that off.
- If the folder breaks a limit, what was there before stays, and the log says which limit.

Skills from [Git repositories](./SKILL_SOURCES.md) come after the folder, in the order of your settings. One that breaks a limit is left out whole, and everything else stays. See [its limits](./SKILL_SOURCES.md#limits).

## Get a skill from elsewhere

Name a source in the settings, and import one exact version from it. Importing doesn't turn it on. Once a skill is in your library, Labby doesn't need the source anymore. See [the sources](../runtime/CONFIG.md#where-artifacts-may-be-fetched-from) and [how to import](../runtime/CONFIG.md#bring-in-an-artifact-and-keep-it).

`artifacts.follow_managed` takes only `update_policy: "pinned"`, because no source tells Labby about new versions. To update, send `artifacts.follow_update` with the version you want. Labby checks these copies now and then, and deletes one when its owner no longer lets you have it.

A catalog of skills that is an MCP server, such as Depot, is added as [one of your servers](./GATEWAY.md). Its skills then come straight from there, and aren't kept in your library.

## When two skills have the same name

Agents find a skill by its name alone, as `skill://labby/...`, so only one skill with a name can be turned on in the whole Labby. That also holds across people, Teams and Projects. Turning on a second one gives `active_skill_collision`, and the first stays. The error tells you that the name is taken, and not by whom. If two are on already, perhaps from an older version, agents get neither, and the log has the name. Rename one, or turn one off.

## Storage and recovery

The library is in `$LABBY_HOME/artifacts`. Versions never change, and a record with checksums says which ones are on. Labby writes that record first and then shows the new set. When it starts, it builds the same set again. It reports versions it can't read, names that clash and what breaks a limit, and everything else stays available.

If something goes wrong halfway, agents keep the set they had. `artifacts.refresh` publishes the library again. It doesn't look at your folder.

**Limits**

| What | Limit |
| --- | --- |
| Library skills turned on for one tenant, with all its people, Teams and Projects | 256 |
| All of Labby's skills together | 16,384 skills, 64 MiB and 131,072 files |
| One page of a list | 50 entries, and 100 if you ask |

Another version of a skill that is on doesn't count again. Limits are used up in this order: skills inside Labby, your folder, the library, then Git repositories.

## How it works inside

This part is for people who work on Labby.

**Four states** are kept apart: *stored* (a version is saved), *materialized* (its files passed the check), *active* (it belongs to the saved set) and *published* (that set is what readers see). Each change answers with the saved and the published library version, and a digest.

**One lock** covers turning skills on and reading the folder again. If the folder changed after an activation was prepared, the activation is refused with a conflict, so list again and retry. Neither can undo the other. Starting up and replays use the same lock.

**Readers keep their version.** Who started to read a set goes on reading it while the next is published, so a list and its files always fit together.

**Lists are kept in memory** for the same caller, and only when all servers answered. Before each use, Labby checks whether its own skills, a server's list or your settings have changed, without asking over the network. If nothing is in memory, `skills/get` asks for the skill and the list at the same time. A skill that isn't listed is given out only once the list has shown that it clashes with nothing, and not if a sign-in or the list changed meanwhile.

**The store remembers what it has read**, and checks each file's identity, times, size and mode before it relies on that. Where Unix doesn't tell when a file changed, it reads every one again. The debug log has the time it took and the counts, without contents.

**In the log,** each decision about who may do what gets an ID from Labby. An app's `x-request-id` is only noted. Repeated entries may be joined in the short list that Labby keeps in memory, but each goes to the trace. If old entries drop out of that list, the trace says how many. Errors of a source are turned into Labby's own, and its raw text isn't passed on.

**Before a release that changes the library,** prove each of these by itself. Unit tests, or a page that only opens, aren't proof:

- a saved version and its ID
- its files and their digests
- turning it on, and the saved and published versions
- `skills/list`, `skills/get` and `resources/read`
- a restart, who may see what, going back after a failed refresh, names that clash, and working without the source
- the card: console, network, CSP, accessibility, on a computer and on a phone
