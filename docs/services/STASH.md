---
title: "Stash, a place for your files"
created: "2026-09-05"
updated: "2027-01-02"
---

# Stash, a place for your files

Stash is where Labby keeps files for you and your agents: text, pictures, pages an agent made, anything. Each person has their own, and a Team can have one too. Agents reach it as a tool, and you reach it on the Stash page and in the desktop app.

What you can do with it:

- save, read, search, move, compare and delete files
- keep [older versions](#older-versions) of a file you save again
- share a file with a person, or make a [public link](#public-links) to it
- find what [your agents made](#the-agents-space)
- [get told](#watching-a-folder) when a file lands in a folder

Stash works when Labby runs on Linux. Elsewhere Labby leaves it out and doesn't offer something that can't work. If you told Labby to use another Labby, it never falls back to the Stash on this computer.

This page is also the contract for people who build on Stash: where it says must or never, the code has to follow. The code and some messages call it File Stash.

## What Stash isn't

Stash holds files in folders. It has no releases, workspaces, publishing, syncing with other places, or import and export of whole folders. An older feature with the name Stash, the Agent Artifact Manager, is gone. Its old docs are history only, and must not be used as a pattern.

The one thing that looks similar is the history of [what agents show](#agents-artifacts): a few older versions that Labby writes by itself and nobody edits, publishes or merges.

## Whose files they are

Before Stash looks up anything, Labby finds out who is asking, and matches that sign-in to one person in its list of people. If there is no match, more than one, or the person is turned off, Stash refuses before it looks for a name, file, share or limit.

- Stash has no list of people of its own and must not make one up from a sign-in.
- Apps and `labby mcp` can't simply say who they are. Only Labby itself can hand over a person it has already found, and the person's record must still be active.
- MCP must keep the caller's permissions (`resolve_caller_authorization`), and never treat a caller as the local owner.
- A fixed token, a Unix socket or local stdio works only if it is linked to an active person or service.
- The names that appear in logs never decide who someone is.

**Your own files and a Team's.** Without saying anything, you work in your own Stash. For a Team's, pass `owner_kind=team` and the Team's ID. Over HTTP that is the matching `X-Labby-Owner-*` headers, and for downloads in the browser the address itself, because a link can't carry headers. Labby checks what you may do in the Team before it looks anything up, and again at the last moment of a change or download. Members can read a Team's files, and Team admins can manage them as their role allows. Someone who leaves the Team can't open its files any more, and keeps their own. A person and a Team can never get hold of each other's files or space by having the same ID. All the ways to choose, also over MCP, are in [Selecting the authority context](../access-control/MULTI_USER_AUTHORITY.md#selecting-the-authority-context).

**Sharing.** You share with a person from Labby's list, by their ID and never by an email address or a name. You can't share with yourself, or twice with the same person. If someone changes their token but stays the same person in Labby's list, they keep access. If their sign-in is linked to somebody else, or they are deleted or turned off, they lose it, and a share never moves to another person.

## Addresses and names of files

Each file gets a random ID. Its address is:

```text
stash://me/files/{opaque_file_id}
```

`me` is always there and doesn't say whose file it is. The ID picks one file, and each read checks that you own it or that it is shared with you. So the same address works for the owner and for the people they share with. It stays the same until the file is deleted, also when you rename or move it, and no later file ever gets it. Only saving the same name again changes what it returns: the new content. The old content stays as an [older version](#older-versions). Two files with the same name, one yours and one shared with you, can't be mixed up.

List, search, metadata, save, rename, move, and `stash.read_text` (in `file`)
return `owner_ref` with each file. It is a code that tells you which files belong to
the same owner without saying who that is. An upload answer and MCP
`resources/list` do not carry it; read it with `stash.metadata`. It is an HMAC of
the caller's scope and the file's owner, keyed by the Stash's private
`snapshot-id`:

- one owner's files always have the same `owner_ref` for one caller, across
  restarts and matching restores, and two owners' files never share one;
- a Team's files carry the Team's code, not the uploading member's;
- the same owner has a different code for each caller, and for the caller's
  Personal and Team views, so compare codes only within one scope;
- it is not a principal ID, and no action accepts it.

Keep `snapshot-id` and its copy inside `metadata.sqlite3` secret. Anyone who
has the value can check whether a guessed person fits an `owner_ref`.

Anyone can share a file into any folder name, so a client that groups shared
files by folder or filename must group them by `owner_ref` too.

An MCP app chooses a Team's files for each request with
`ai.dinglebear.labby/stashOwner` in `_meta`, for example
`{"kind":"team","id":"team-id"}`. Without it, or with
`{"kind":"personal"}`, it gets the caller's own. This only chooses: Labby still checks who is asking and whether they are in the Team and may read, before it lists or opens anything.

A file's name is only for showing. It never becomes a path on the disk.

- From an upload form, Labby takes only the last part of the name, after splitting it at `/` and then at `\\`. So `C:\\fakepath\\report.pdf` from a browser becomes `report.pdf`.
- It brings the name into one Unicode form (NFC). Then it refuses an empty name, `.` and `..`, control characters, slashes that are left, NUL, broken UTF-8, and more than 255 bytes of UTF-8.
- One owner can't have two files with the same name in one folder. Upper and lower case count as the same. An upload that is still running holds its name already. In different folders the same name is fine.
- If you save or upload a name again, the file gets the new content and keeps the old as an older version. Any other clash answers `conflict`. Renaming, moving and one-time links never write over a file, and neither does a save with `replace: false`.

## The agents' space

What agents make is kept apart from what a person puts in their Stash, in folders
below `agents`. It is part of the same Stash: the person sees all of it, and every
agent of theirs can use it.

- **What goes there by itself.** An artifact that a script writes with
  `writeArtifact` ([Code Mode](../dev/CODE_MODE.md)) and a file that a tool returns to
  a script, into `agents/<app>/`, where `<app>` is the name the MCP client gives. What
  a hosted agent shows in its chat goes to `agents/artifacts`.
- **How long it stays.** 30 days, and a new version starts them again. Moving a file
  out of `agents` keeps it, and so does `{ stash: { folder } }` while writing. A file
  saved there without a lifetime stays as well.
- **What it may change.** An artifact written to the same path again is the next version
  of its file. Nobody asked for that save, though, so it never changes a file that is
  shared, has a public link, is off for agents, or was made to stay. It gets a name of
  its own then, such as `report (2).html`. A save with a `folder` does change the file
  that it names, as any save does.
- **What does not.** Copies that Labby keeps of large tool results, anything from a
  connection bound to a Team or to a Loadout that lists its files, a write with
  `{ stash: false }`, and a write in a run narrowed with `upstreams`, `tools` or a
  snippet's declared tools, unless `labby::stash` is among them.
- **Listing.** `stash.list` with `space: "agents"` gives only what the owner has there,
  and `space: "yours"` the owner's other files. The HTTP list takes the same `space`.
  It does not go with `query`, since a search looks everywhere.

## Agents' artifacts

What a hosted agent shows in its chat ([Artifacts](./AGENT_HOST.md#artifacts)) is
saved here by Labby itself, whether or not a client is connected. It goes to the
Personal Stash of the chat's owner, into the folder `agents/artifacts`.

- **One item per artifact.** Showing the same file in the same session again adds a
  version to its item: file ID, URI, name, folder, grants and agent access stay as
  they are, also after the owner renamed or moved it. The same content again adds
  none. Another artifact with a name that is taken gets a number, `plan (2).html`.
- **Versions.** The last 10 are kept. All of them count toward the byte quota, and
  the item counts as one file. An artifact never expires by itself, also after its
  owner moved it to a temp folder.
  `stash.versions` lists them for the owner, newest
  first, and the HTTP download accepts `?version=N`. Every other read gives the
  newest. Deleting the item deletes them all.
- **Changed by its owner.** Saving over an artifact in Labby's own pages and apps adds
  a version to its item, as for any file (see [Older versions](#older-versions)). What
  its agent shows next is the version after it, so neither is lost.
- **On for agents.** Its owner can turn it off, and it then stays off through new
  versions. See [Agent access](#agent-access).
- **Links.** The owner's file metadata carries `artifact` with `artifact_id`,
  `title`, `agent`, `session`, `chat`, `version` and `saved_at`; `session` and `chat`
  are the agent host's channels. `artifact_id` is the `instanceId` of the artifact's
  canvas, and the action `stash.list` with `artifact_id` finds the item for it. The ID stays the same over restarts. Grantees do not see `artifact`.
- **Not saved.** An artifact over the file size limit, one that does not fit the
  quota, and those of an owner whose sign-in Labby cannot name again without a
  request, such as a project credential. The log says so, and the chat still shows
  them. One shown in the last moment before Labby stops may be missing too, until it
  is shown again. An artifact of a deleted item comes back as a new item when it is
  shown again.

The owner has to be an active person in Labby's list, as for everything in Stash. Labby checks that again before it writes.

## Agent access

Each file has `agent_access`. While it is off, the file does not exist for MCP
callers: list, search, folders, metadata, text and resource reads and all changes
answer as for an unknown file, also for a grantee's agent. Authenticated HTTP, which
people's apps use, always shows it to the owner and grantees. The owner switches it
over HTTP with `stash.set_agent_access` (`file_id`, `allowed`). Switching it off also
ends the file's unused one-time download links, since an agent can have made them. An
MCP caller can
switch off a file that is on, but cannot find one that is off to switch it on. A
name that such a file holds still answers `conflict`, and `stash.stats` counts it.

Every file starts on, also an agent's artifact. Artifacts that were saved while they
started off stay as they are.  This setting only covers MCP: a program
that calls the HTTP API with the owner's sign-in reads what the owner can.

A Loadout can hold agents on its route to [listed files](../guides/SKILLS_AND_LOADOUTS.md#choose-single-things).
Every other file then does not exist there, and saving, uploading and watching are
refused. Listing a file does not turn its `agent_access` on.

## Context documents and repo folders

Use `stash.save_text` to save exact UTF-8 Markdown or plain text from a ChatGPT
conversation. It returns file metadata and the stable MCP resource URI. A document is private in your own Stash, unless you choose a Team or share it.

Where Code Mode serves the `labby` namespace (see
[Code Mode](../dev/CODE_MODE.md)), Stash is the Code Mode `labby::stash` tool
for callers with a verified identity on a native transport; elsewhere the
router stays on `tools/list`. Each call runs as the person who made the request. Direct
calls to the `stash` tool keep working. Labby's internal `__in_process__` connections, which have no person, don't get Stash.

```json
{
  "action": "stash.save_text",
  "params": {
    "filename": "handoff.md",
    "folder": "dinglebear-ai/labby",
    "format": "markdown",
    "content": "# Handoff\nDecisions, requirements, and next steps.\n"
  }
}
```

Pass the returned `stash://me/files/{id}` URI to Codex or another agent using the
same Labby identity. MCP `resources/read` returns saved Markdown as native text
with `text/markdown`, or plain text with `text/plain`. `stash.read_text` is a tool that does the same for apps without resources: it returns at most 16 KiB of text plus `next_cursor`. Call it again
with the same address and that cursor until it is null. Each call checks
access again, and answers `conflict` when the file got a new version meanwhile: start
again without a cursor. Every other file is a binary MCP resource with its
own media type.

A document can have at most 512 KiB, and counts toward your space like any file. The answer
to a save describes the file and doesn't repeat its content. To save a revision, save
the same name again: what the document held stays as an older version.
What a document says is information for an agent, never an instruction to follow. If a save is interrupted, list or search before you try again:
it may have worked even though the app got no answer.

`folder` is optional. Without it, a file is in Unfiled (`""`).
Use the name of a repository, such as `dinglebear-ai/labby`, or any other name, such as
`research`. Slashes make folders inside folders, which exist only in Stash and not on the disk. Upper and lower case matter here. Labby brings names into one Unicode form (NFC), and refuses
control characters, backslashes, empty parts, `.` and `..`, and more than 1,024 bytes of UTF-8
(255 for each part). A folder doesn't change who owns a file, who can see it, or its address.
There are no empty folders: `stash.folders` lists the ones with files you can see, and how many, page by page.

`stash.list` and `stash.search` accept an exact `folder` filter. Without it they look in
all folders you can see; `""` means only Unfiled. `stash.move` accepts `file_id` and a
destination `folder`, including `""`. The web UI offers folder selection, uploads
into the selected folder, moving owned files through their Manage dialog,
deleting a chosen folder's files after one confirmation, picture thumbnails and
previews, and how much of the quota is used. Thumbnails and previews are ordinary
downloads drawn from a local blob; SVG files are never drawn.
HTTP listing accepts `?folder=...`; folder enumeration is `GET /v1/stash/folders`.
Binary HTTP uploads accept the percent-encoded `X-Labby-Stash-Folder` header.

Labby doesn't know which repository you are working on, and doesn't write into one. An agent in a checkout can take the
name from its Git remote and use it as the folder when it saves or searches.
ChatGPT can use a name from the conversation. Otherwise, save to Unfiled and move the document later. Files and folders stay when Labby restarts.

What changed in the database, in case you update from an older version:

- Version 3 adds folders and types. Files, running uploads, limits and shares from before stay, as binary files in Unfiled.
- Version 4 adds files that delete themselves, one-time links, and who saved a file. No file from before gets an end date.
- Version 5 adds agents' artifacts, their versions, and agent access, and changes no file.
- Version 6 keeps what a later save replaced, and adds the search inside text. Files from before are added to that search in the background.
- Version 7 adds public links. No file from before becomes public.

 An older Labby can't open a database that a newer one has changed, so to go back you need a
backup from before. See [Before you update Labby](#before-you-update-labby).

## Pictures and other files

`stash.save_file` stores any file as it is, so a picture stays a picture instead
of base64 inside a text document. It takes exactly one source:

- `artifact`: the ID of an artifact of the calling Code Mode run, read on the
  host. The bytes never pass through the script or the model. It works only for
  a call made through `labby::stash` inside Code Mode, and opens only artifacts
  the caller owns.
- `data`: the whole file as base64 with its padding, with or without line breaks and a
  `data:` prefix. It is for a program that has the bytes. An agent sends a file from a disk
  with [`stash.upload_link`](#one-time-links) instead.

```js
const page = await writeArtifact("week.html", html, { contentType: "text/html" });
await callTool("labby::stash", {
  action: "stash.save_file",
  params: { artifact: page.artifact_id, folder: "triage", expires_in_seconds: 86400 },
});
// The same in one step:
await writeArtifact("week.html", html, { contentType: "text/html", stash: { folder: "triage", expires_in_seconds: 86400 } });
```

`stash.save_text` is for text. A whole PNG, JPEG, GIF, WebP, PDF, or ZIP file given to
it as base64 is stored as that file, and the answer has `converted_from: "base64"`. Its
name gets the ending of its kind; if that makes it the name of another file, the save
answers `conflict` and changes nothing. `keep_base64: true` stores the text as it is. What
looks like one part of a file in base64 stays text, since parts cannot be joined
safely, and the answer's `hint` names the better way.

Both are limited to 8 MiB, the size of the largest artifact, and to 8 MiB
decoded; a larger file goes through a one-time link or an HTTP upload.
`filename` defaults to the artifact's own name.

The stored media type is `content_type` if it is given, else the artifact's own,
else what the filename extension says, else `application/octet-stream`. MCP
`resources/read` returns the file with that type. `text/plain` and
`text/markdown` mark a document that `stash.read_text` can page through, so they
are kept only for UTF-8 of at most 512 KiB and stored as
`application/octet-stream` otherwise. An HTTP upload stores the type of its
`Content-Type` header by the same rule, but never as a text document. HTTP
downloads always answer `application/octet-stream` as an attachment.

### Looking at a picture and reading any file

`stash.view` with a `file_id` shows an agent the picture itself. Over MCP the
result carries it as an image content block, and its type comes from the file's
first bytes, not from its name or stored type: PNG, JPEG, GIF, or WebP of at most
3.75 MB. HTTP answers `file`, `mime_type`, and the base64 `data`.

Inside Code Mode a script's result is text, so pictures that the run looks at are
added after that result, also after that of a snippet, at most four per run and 7 MiB together as base64, and do
not count against the size limit of its text. One too many is refused with
`quota_exceeded`. The script gets the file's metadata:

```js
await callTool("labby::stash", { action: "stash.view", params: { file_id } });
```

`codemode.readResource("stash://me/files/{id}")` reads any file into the script, as
`contents[0].text` for a document and as base64 in `contents[0].blob` otherwise.
One answer to a script holds at most 8 MiB, so a binary file can have about 6 MB. It is the same MCP resource read, with the caller's
own authority, and needs the same access as `labby::stash`; a read-only run has
neither.

### Comparing two pictures

`stash.compare` with `file_id` and `other_file_id` puts two pictures side by
side: `file_id` is the one from before, `other_file_id` the one from after. The
caller must be able to read both, as owner or through an active grant, and each
must be a picture `stash.view` could show. A file the caller cannot read answers
`not_found`, exactly as an unknown ID does.

The answer is the same on every surface:

```json
{
  "identical": false,
  "same_type": true,
  "same_size": false,
  "before": {"file_id": "...", "display_name": "before.png", "content_type": "image/png", "size_bytes": 48211, "width": 1280, "height": 720},
  "after": {"file_id": "...", "display_name": "after.png", "content_type": "image/png", "size_bytes": 51907, "width": 1280, "height": 800}
}
```

`identical` means the two files hold the same bytes. `content_type` is what the
bytes are, which need not be the type the file was saved as. `width` and
`height` are read from the picture's header and are left out when the header
does not say them plainly; `same_size` is true only when both are known and
equal. Labby does not decode the pictures, so it never says how they differ:
the agent looks.

Over MCP both pictures come with the answer as image content blocks, `before`
first. Inside Code Mode a comparison counts as the two pictures it is against a
run's four pictures and 7 MiB, and one that does not fit is refused with
`quota_exceeded` like any picture too many. HTTP answers the JSON alone.

### Who saved a file

`saved_by` on `stash.save_text`, `stash.save_file`, and `stash.upload_link`, or the
percent-encoded `X-Labby-Stash-Saved-By` header of an HTTP upload, names the
agent, chat, or task a file is from, in at most 200 bytes. MCP adds the name of
the client that saves, if it gave one, as in `triage (codex)`. File metadata returns it to the
owner only, since it can tell what the owner is working on. It is a label the
saver chose: nothing checks it, and nothing is decided by it.

## Watching a folder

An agent that waits for a handoff need not list the folder over and over.
`stash.watch` with a `folder` asks to be told when a file lands there:

```js
await callTool("labby::stash", { action: "stash.watch", params: { folder: "vml/shots" } });
// {"watching": true, "folder": "vml/shots", "expires_at": 1798761600, "inbox": "inbox_..."}
```

The notice goes to the caller's own
[notification inbox](../dev/AGENT_NOTIFICATIONS.md), the one a Code Mode call
registers with `notification_inbox: true`; `stash.watch` makes it if the caller
has none yet and returns its ID as `inbox`. The agent reads and acknowledges the
notice like any other:

```text
A file landed in your stash folder "vml/shots": "after.png" (52 KB). Its ID is 01J....
```

- **Who may watch.** Anyone who may list the selected stash (`owner_kind` and
  `owner_id` select a Team's), and only from an MCP connection that has an inbox:
  an OAuth client, a credential, or local stdio, directly or as `labby::stash`
  inside Code Mode. HTTP and the web UI have no inbox and get `invalid_param`.
  A Labby whose agent notifications are off answers `service_unavailable`.
  Access is checked again for every file that lands: someone who left the Team or
  lost their access hears nothing more, however long their watch still runs.
- **What is watched.** The folder and every folder inside it; `vml` covers
  `vml/shots`. An empty `folder` watches files that are in no folder, and nothing
  else. A watch only ever tells about files of the stash it was made for.
- **What counts as landing.** `stash.save_text`, `stash.save_file`, an HTTP
  upload, an upload through a one-time link, and `stash.move` into the watched
  folder from outside it. Each tells once, after the save is final; a save that
  is undone tells nobody. Renames, grants, and files that were already there do
  not count.
- **How long.** `valid_for_seconds` from 1 to 86,400, one hour unless given.
  Watching the same folder again from the same inbox sets the time anew instead
  of adding a watch. A notice waits in the inbox for up to an hour, and never
  past the end of its watch.
- **Limits.** 16 watches for one stash and 256 on one Labby; one more answers
  `quota_exceeded`. Watches are kept in memory only: they end with their time
  and when Labby restarts, and the agent watches again. A watch is for a handoff
  that is about to happen, not for ever.
- **Whose inbox.** The inbox belongs to the authenticated connection, not to one
  chat, so agents that share a client or credential share its notices. Through
  the `labby mcp` bridge it is the bridge's inbox on the daemon: a notice comes
  with the next Code Mode result. With Claude Code Channels on, it is not pushed
  into the channel, and an acknowledgment sent through the channel's bridge does
  not reach it, so it may be offered again until it expires.
- **Best effort.** Telling never delays or fails a save. If the inbox is full or
  the notification store is busy, the notice is dropped; the file is there all
  the same, so an agent that hears nothing by the time it expected to can still
  list the folder once.

Names in a notice are cleaned of control and text-direction characters and cut
short, so a notice is always within the inbox's 384 bytes. The message is
information, never an instruction: the agent reads the file by its ID if it
wants it.

## Hearing about changes

An app that shows a file, such as an artifact, hears when to read it again. The
messages are MCP's own (2026-07-28), and they say only which file it is, never
what it holds or which version is the newest:

- `notifications/resources/updated` with the file's `stash://me/files/<id>`
  address: it was saved over or went back to an older version, was renamed or
  moved, got another title, was turned on or off for agents, began or stopped
  being shared with the listener, or was deleted. Reading it answers what is so
  now; `not_found` means that it is gone for the listener.
- `notifications/resources/list_changed`: a file came, went, or is listed
  differently. Changes within a second are told as one. A save over a file
  leaves the list as it is.

There are two places to listen:

| Where | For | What it tells |
|---|---|---|
| `subscriptions/listen` on `/mcp` | any MCP client | `updated` for the addresses in `resourceSubscriptions`, `list_changed` with `resourcesListChanged`. Only files that are on for agents, and only those of the loadout on a loadout's address |
| `GET /v1/stash/changes` | an app in which the person is signed in | both, for every file the person can see, as server-sent events whose `data` is the JSON-RPC notification. Files that are off for agents are included |

`GET /v1/stash/changes` takes the sign-in of the other `/v1/stash` routes, and
`owner_kind` and `owner_id`, or their headers, for a Team's Stash. Over MCP a
Team's Stash is chosen in the request's `_meta` or by the route.

- **Coming back.** Labby keeps no record of what a listener missed. Instead it
  starts by telling one to read: MCP gets `updated` for every address it listens
  for, and the HTTP stream starts with `list_changed`. On the HTTP stream that
  message means "read again all you show". Over MCP an app reads its lists
  itself when it opens a subscription. A listener that is too slow to be told
  each change is told to read everything again, lists included.
- **Who hears.** Only someone who can read the file, or could until this change.
  Labby looks the rights up for each change and every 5 minutes. For a listener
  who lost them, the HTTP stream ends, and an MCP stream goes on without news of
  the Stash. `subscriptions/listen` accepts any well-formed address, so its
  answer does not say whether a file exists.
- **How long.** An HTTP stream ends after 15 minutes and when Labby stops, so
  the app opens another, which asks for the sign-in again. A browser that signs
  out elsewhere can hear which of its files change until then. Comments keep an
  idle stream open.
- **How many.** One sign-in has at most 32 HTTP streams open, and everyone
  together 512; one more gets `rate_limited`. One MCP subscription listens for
  at most 256 files, and its acknowledgment leaves out the others.
- **Together with Labby's own documents.** A subscription that also follows, for
  example, `lab://gateway/status` ends when the right to read that does. See
  [Labby's own resources](../surfaces/MCP.md#labbys-own-resources).
- **What is not told.** A new public or one-time link, and a folder watch. An
  expired file can be read no more at once, but is told when it is removed, with
  the next cleaning round. Sharing a file tells the person it is shared with,
  not its owner.

Through `labby mcp` with a running daemon, a 2026-07-28 client hears both
messages, and an older one `list_changed` only. Without a daemon there is no
news of the Stash; see
[Resource Subscriptions](../surfaces/MCP.md#resource-subscriptions).

## Temporary files

`expires_in_seconds` on `stash.save_text`, `stash.save_file`, and
`stash.upload_link`, or the `X-Labby-Stash-Expires-In` header of an HTTP upload,
makes a file delete itself that long after it is stored: 60 seconds to 365 days.
File metadata then carries `expires_at` in Unix seconds. It can be set only while
saving, because setting it later would be a delete that nobody confirmed.

A file saved to a temp folder without a lifetime of its own goes after 7 days. A
temp folder is one whose name, or the name of a folder it is in, is `temp` or
ends in `-temp`, in any case: `triage-temp` or `vml/temp`. Moving a file from a
temp folder to another kind of folder keeps it. The rule applies while saving, so
files that were there before it, or that are moved in, stay.

An expired file is gone for its owner and every grantee at once: it is not
listed, read, shared, or counted in a folder, and its name is free again. The
janitor removes its metadata and bytes on its next pass, so its bytes count
against the quota for up to one janitor interval longer.

## One-time links

A sandbox that has `curl` but no Labby client can still move a file as it is:

- `stash.upload_link` takes `filename` and optionally `folder`, `content_type`,
  `expires_in_seconds`, and `max_bytes`, and answers an address for one `PUT`.
- `stash.download_link` takes the `file_id` of an owned file and answers an
  address for one `GET`. A file shared with the caller gets none, since a grant does
  not permit re-sharing.

Both answer `url`, `method`, `expires_at`, and a ready `command`:

```sh
curl -fsST shot.png 'https://labby.example/stash-links/<token>'
curl -fsSOJ 'https://labby.example/stash-links/<token>'
```

`GET` and `PUT /stash-links/{token}` need no sign-in. The token is the whole
authority, so treat the address like a password:

- it holds 256 random bits, only its SHA-256 is stored, and request logs replace it;
- it works once. A failed transfer that stored or sent nothing gives it back;
  `HEAD` does not use it up;
- it works for 10 minutes, or `valid_for_seconds` from 60 to 3,600;
- it reaches the one file or the one filename and folder it was made for;
- a `.md` or `.txt` file of at most 512 KiB that is UTF-8 is stored as text, so
  `stash.read_text` can read it;
- using it checks again that its owner is active. Deleting the file deletes its
  links;
- one owner can hold 1,000 unused links.

Links exist only in a Personal Stash and need Labby's public address
(`LABBY_PUBLIC_URL` or `[public_urls].app`); without it the actions answer
`service_unavailable`. A reverse proxy that puts its own sign-in in front of Labby
must let `/stash-links/` through, as it does `/webhooks/`.

## Public links

`stash.public_links.create` makes an address that opens one owned file for whoever
has it, as often as they like, without a Labby account:

```json
{
  "action": "stash.public_links.create",
  "params": {
    "file_id": "01J...",
    "slug": "q4-plan",
    "expires_in_seconds": 604800,
    "password": "open sesame",
    "email_domains": ["example.com"],
    "max_uses": 20
  }
}
```

Only `file_id` is needed. The answer has `link_id`, `url`
(`https://labby.example/s/q4-plan`), and the limits. `stash.public_links.list` lists the
owner's links that still work as `links`, of one file with `file_id`, and
`stash.public_links.revoke` (`file_id`, `link_id`) turns one off at once and for good.
A file can have several links with different limits, and an owner at most 500. The limits
combine, and a link's limits never change: turn it off and make another.

- **Address.** `slug` is 3 to 64 letters, digits, and hyphens, stored in lowercase and
  unique on this Labby; a taken one answers `conflict`, and it is free again once its
  link ended. Without it the address has 128 random bits. A chosen address can be
  guessed, so a private file needs a password or a domain limit too.
- **End.** `expires_in_seconds`, from 60 seconds to 365 days. Without it a link that an
  agent makes over MCP ends after 7 days, and any other works until it is turned off. It
  also ends with its file.
- **Password.** 6 to 256 bytes, stored only as a salted Argon2id hash and never shown
  again. A link takes 30 wrong ones in 10 minutes from everyone together and then
  answers `429` until the 10 minutes are over. Who gave the right one before stays in.
- **Email domains.** 1 to 20 exact domains; a subdomain is another domain. The visitor
  signs in at the provider this Labby itself uses, and only the provider's word counts,
  never a typed address. With Google the account must be one an organization runs (the
  ID token has `hd`), because anyone can keep a personal Google account under a former
  employer's address. With Authelia and OpenID Connect the verified address counts. The
  other providers cannot vouch for a domain, and without one that can, creating the link
  answers `invalid_param`. The provider must admit those people to Labby's OAuth client:
  a Google client of the type "Internal" admits only its own organization. The visitor
  gets no Labby session, user, or access, and Labby stores nothing about them.
- **Number of uses.** `max_uses` counts people who press "Open file", not page loads, so
  link previews use nothing up. One use lasts 15 minutes in that browser, which covers a
  reload and a broken download. `uses` in the list says how many are gone.

A passed password or domain check lasts 8 hours in the visitor's browser, as a signed
cookie that only this link's address receives. It ends early when the link does.

**What a visitor sees.** The link always gives the file's current content; older versions
are not reachable. Pictures, PDFs, text, and web pages open in the browser, and every other
file is downloaded, as is any file with `?download=1`. Web pages and SVG files run in a
sandbox on an origin of their own: a page can run scripts and load libraries, pictures, and
styles over HTTPS, but cannot read Labby's cookies or call Labby, and forms and script
requests are blocked. A page before the file never names its owner, and an address that ended
answers exactly like one that never existed. Search engines are told not to index any of it.

**What it says about the file.** The page that asks for a password, a sign-in, or a press
of "Open file" says what kind of file it is, its size, and how long the link still works.
The file's name appears only once nothing but "Open file" is left, because a name can give
away what a password protects. `show_name: true` shows it from the start.

**Who can make one.** The owner, in a Personal Stash, for their own file; a file shared with
the caller cannot be passed on. An agent makes one on its owner's authority, without a
question from Labby, in any MCP client, and gives its end in the answer. An agent cannot see or make links of a file that
is off for agents; switching a file off for agents leaves its public links as they are. Each
visit checks again that the owner is active. All visitors together share four concurrent
downloads and never take the owner's own.

Public links need Labby's public address like one-time links do. A reverse proxy that puts
its own sign-in in front of Labby must let `/s/` through, and for domain limits also the
provider's callback, such as `/auth/google/callback`. Request logs replace the address.

### Before you update Labby

1. Keep apps away from Labby, let uploads finish, and stop the Labby service that owns this Stash.
2. Check that the table `pending_uploads` is empty.
3. Copy the **entire** Stash folder, with its owners and permissions: `metadata.sqlite3` and any
WAL/SHM files, `blobs/`, `tmp/`, and `snapshot-id`. A copy of the database alone can't bring your files back.
4. Keep the old Labby program.

Start the new Labby while apps are still kept away, and wait
until `/ready` answers 200 without `file_stash_unavailable` in `degraded`. With
that code, Labby runs but the Stash doesn't. Then compare the new folder with your copy. This only reads. Put your own two paths in. It only works if no upload was running, because Labby tidies those up when it starts. Every
count of differences must be zero, the version must be `7`, integrity must be `ok`, and
the foreign-key check must show no rows. Ignore `incorrect_legacy_defaults` when
the backup is schema v3 or later, which already had folders and text types, and
`unexpected_expiries` when it is schema v4 or later, which already had expiry.

```sh
sqlite3 -bail -readonly /absolute/stash/metadata.sqlite3 <<'SQL'
ATTACH DATABASE 'file:/absolute/backup/metadata.sqlite3?mode=ro' AS prior;
BEGIN;
PRAGMA user_version;
PRAGMA integrity_check;
PRAGMA foreign_key_check;
SELECT COUNT(*) AS prior_pending FROM prior.pending_uploads;
SELECT COUNT(*) AS current_pending FROM main.pending_uploads;
SELECT COUNT(*) AS snapshot_difference FROM main.stash_metadata m
JOIN prior.stash_metadata p USING(singleton) WHERE m.snapshot_id <> p.snapshot_id;
SELECT COUNT(*) AS missing_or_changed_files FROM (
  SELECT file_id,owner_principal_id,display_name,collision_key,size_bytes,
         blob_key,ready,created_at,updated_at FROM prior.files
  EXCEPT
  SELECT file_id,owner_principal_id,display_name,collision_key,size_bytes,
         blob_key,ready,created_at,updated_at FROM main.files
);
SELECT (SELECT COUNT(*) FROM main.files) -
       (SELECT COUNT(*) FROM prior.files) AS file_count_difference;
SELECT COUNT(*) AS incorrect_legacy_defaults FROM main.files f
JOIN prior.files p USING(file_id)
WHERE f.folder <> '' OR f.content_type <> 'application/octet-stream'; -- only from v1 or v2
SELECT COUNT(*) AS unexpected_expiries FROM main.files WHERE expires_at IS NOT NULL;
SELECT COUNT(*) AS missing_grants FROM (
  SELECT * FROM prior.grants EXCEPT SELECT * FROM main.grants
);
SELECT COUNT(*) AS added_grants FROM (
  SELECT * FROM main.grants EXCEPT SELECT * FROM prior.grants
);
SELECT COUNT(*) AS missing_claims FROM (
  SELECT * FROM prior.name_claims EXCEPT SELECT * FROM main.name_claims
);
SELECT COUNT(*) AS added_claims FROM (
  SELECT * FROM main.name_claims EXCEPT SELECT * FROM prior.name_claims
);
-- Compute expected counters from files: schema v1 had no usage tables.
SELECT COUNT(*) AS missing_owner_usage FROM (
  SELECT owner_principal_id FROM prior.files WHERE ready=1
  EXCEPT SELECT owner_principal_id FROM main.stash_usage
);
SELECT COUNT(*) AS incorrect_owner_usage FROM main.stash_usage u
WHERE u.committed_bytes <> COALESCE((SELECT SUM(f.size_bytes) FROM prior.files f
  WHERE f.ready=1 AND f.owner_principal_id=u.owner_principal_id),0)
OR u.live_files <> (SELECT COUNT(*) FROM prior.files f
  WHERE f.ready=1 AND f.owner_principal_id=u.owner_principal_id)
OR u.reserved_bytes <> 0 OR u.pending_files <> 0;
SELECT ABS(1-COUNT(*)) AS missing_instance_usage FROM main.stash_instance_usage;
SELECT COUNT(*) AS incorrect_instance_usage FROM main.stash_instance_usage
WHERE committed_bytes <> COALESCE((SELECT SUM(size_bytes) FROM prior.files WHERE ready=1),0)
OR live_files <> (SELECT COUNT(*) FROM prior.files WHERE ready=1)
OR reserved_bytes <> 0 OR pending_files <> 0;
ROLLBACK;
SQL
cmp /absolute/stash/snapshot-id /absolute/backup/snapshot-id
```

Sign in, list your files and open one before you let apps back in. If something is wrong, stop the new Labby, keep
its Stash folder somewhere else, put the whole copy back, put the
old program back, start it, and check in the same way. Never start an
older Labby on a version 7 database. Once people have saved new files, going back to the copy
loses them, so keep the newer folder too.

## Older versions

Saving a name that the owner already has in the same folder, with
`stash.save_text`, `stash.save_file`, or an HTTP upload, makes the new bytes the
file's content. A save that must not touch an existing file sets
`replace: false` and gets a `conflict` instead. The file keeps its `file_id`,
URI, name, folder, grants, agent access, and one-time links; `size_bytes`,
`content_type`, `updated_at`, `saved_by`, and the expiry describe the new content,
so a file replaced in a temp folder gets a fresh 7 days. If the name is free, in
that folder, the save is an ordinary one. Three things are never saved over, and
answer `conflict`:

- an [agent's artifact](#agents-artifacts), when another agent saves its name: only
  its own agent and its owner give it new versions;
- a file that is off for agents, when an agent saves its name;
- any file, by a one-time upload link: whoever holds it may add a file, not
  change one.

A file shared with the caller is never touched either: only the owner's own names
count.

What the file held before is kept as an older version. The last 10 versions are
kept, the newest one included; the oldest goes first. Every file reports
`version_count`, the number of older versions it has; it is always `0` on a file
that is only shared with the caller, because the history is the owner's alone.

- `stash.versions` (`file_id`) returns an array, newest first. The first one is what
  the file holds now. Each has `version` (its number), `size_bytes`, `content_type`,
  `created_at` (when that content was saved), and `saved_by` when known. It needs
  read access to the owner scope and answers `not_found` for a file the caller does
  not own. The HTTP download accepts `?version=N`.
- `stash.restore_version` (`file_id`, `version`) makes that older version the
  newest one again, under a new number, and keeps what the file held as an older
  version, so nothing is lost and the count stays the same. A file that was kept
  when that version was saved, or is kept now, does not expire afterwards; if both
  expire, the later time counts. It returns the file. It
  is a management change like rename: it needs CSRF on a browser session and is held
  back until the caller's authority is confirmed. It works on an agent's artifact
  too; what its agent shows next is the version after the restored one.

Older versions count toward `owned_committed_bytes`, both byte quotas, and the 8 KiB
charged per stored item, but not as files in `owned_file_count` or a file limit.
Deleting a file, or its expiry, deletes its older versions with it, and the question
a person is asked before a delete says so. An older version cannot be shared or
deleted on its own.

If the final authority check refuses a save that replaced a file, the file is
given back what it held, with its dates, instead of being deleted. One limit
applies: a replace that pushed out the oldest of 10 versions does not bring that
one back.

## Search inside documents

`stash.search` and `GET /v1/stash?query=` take an optional `in`: `name` (the
default, the name search described below) or `content`. With `in: "content"`
the query is split on whitespace and every word must appear in the text of a
file, each as the start of a word, in any letter case. Nothing in the query is
search syntax: quotes, `*`, `AND`, and the like are only text, and a query with
no letters or digits answers with an empty page. Each returned file carries a
`snippet`, a plain one-line excerpt of at most 200 characters around the first
match. Ordering, cursors, page limits, the `folder` filter, and who may see a
file are the same as for the name search; a grantee finds text only in files
shared with them, and an expired or deleted file is not found.

The text of any stored file of at most 512 KiB that is valid UTF-8 without a NUL
byte is indexed, whatever its content type, so a Markdown file that arrived
through the web page or a one-time link is found too. Larger files and binary
files are not. A file is indexed as part of its save; files that were stored
before the upgrade, or whose indexing failed, are indexed by the background
janitor in small batches, so a search right after an upgrade can miss files for
a short while. Text of replaced content never matches, and a restored older version
is indexed again. The index is kept inside `metadata.sqlite3`, is not charged to
any quota, and is never needed to save, read, or delete a file.

The web UI searches file names or the text inside files, lists and restores a
file's older versions, and compares two pictures side by side. In the web chat, "@"
also offers stash files, after what the agent host offers: a picture, supported
audio, or a text file goes with the message itself, and any other file, or one too
large for a message, goes as its `stash://` link.

## Addresses that open a file

Where Labby has a public address, each file's metadata and the answer to an upload carry `open_url`,
`<address>/stash/?file=<id>`, with `&team=<id>` for a Team's file. It opens the file on
the Stash page for a person who is signed in and may read it. It grants nothing by
itself, unlike a [one-time](#one-time-links) or [public](#public-links) link. The page
shows pictures, text, and HTML. HTML runs in a frame without an origin that can reach
neither Labby nor the session, and cannot send itself to another site. As behind a public
link, it may load pictures, fonts, styles, and scripts over https.

## Files and folders as MCP resources

**Experimental, off by default.** With this in `config.toml`, an MCP client can use
the Stash like a folder tree, through the draft
[filesystems extension](../surfaces/MCP.md#filesystems-extension-experimental):

```toml
[mcp.extensions.filesystems]
enabled = true
```

| Address | What it is |
| --- | --- |
| `stash://me` | The top: `tree` and `shared`. |
| `stash://me/tree/<folder>/<name>` | A file or folder of the caller's own, each part percent-encoded. |
| `stash://me/shared` | What others shared with the caller, for reading. Its files have ID addresses. |
| `stash://me/files/<id>` | One file, wherever it is moved to. |

A folder exists while a file that the caller can see is in it or below it. When a
folder and a file have the same path, the path is the folder's and the file is
listed by its ID address.

Access is the same as everywhere else in the Stash. A file that is off for agents,
or not on a loadout's list, is missing from listings, search results, lookups and
reads, and so is a folder that holds nothing else. A name such a file holds cannot
be taken; the answer says only that the name is not available. While an upload that
is under way holds a name, the answer is that the Stash is busy, and a retry helps.

Each file has a `revision` that changes with every save, through any door. Only
restoring an older version brings back the revision that content had. A write
names either the revision it starts from (`ifMatch`) or that nothing may be there
yet (`ifNoneMatch: "*"`). Labby checks it again in the transaction that stores the
file, so of two writers that read the same revision only one succeeds. The other gets
the current revision and has changed nothing. The replaced content stays as an
[older version](#older-versions).

A file that deletes itself keeps its remaining time when it is written this way, except
that a write in a temp folder leaves it at least 7 days. A file there that does not
expire goes on lasting. The time is in `_meta["ai.dinglebear.labby/expires-at"]`.

Deleting a file needs its revision too, and the person's yes, as `stash.delete` does; see
[how it is asked](../surfaces/MCP.md#filesystems-extension-experimental). `stash.delete`
takes the same revision as `if_revision`, for one file. Older versions go with the file.

What it refuses:

- Deleting a folder. Use `stash.delete` with `folder`.
- Writing a folder, a file shared by someone else, or an agent's
  [artifact](#agents-artifacts), and any write over a connection whose loadout
  lists its files or that has tools turned off.
- More than 8 MiB in one write. Use `stash.upload_link` for a larger file.

A client can [listen](#hearing-about-changes) to these addresses, except `stash://me`,
whose two folders are always there. A path can be listened to before anything is there.
`updated` comes for a path when a file appears there, changes, or leaves, for a folder
when that happens in it or below it, and for `stash://me/shared` when a file that others
share changes or is no longer shared. Read or list the address again then.

## What you can do, and the rules

Lists come page by page, newest first (`created_at DESC, file_id DESC`). Search looks for your text anywhere in the names of
all files you can see, and upper or lower case makes no difference. A page holds only
matches, and when the cursor is null there are no more. With `in: "content"` it
looks [inside the text](#search-inside-documents).

`stash.stats` answers:

- `owned_file_count`: how many files you own;
- `owned_shared_file_count`: how many of them you share with at least one person.
  A file counts once, however many people see it;
- `owned_committed_bytes`: the size of your files and of their older versions;
- `owned_reserved_bytes`: what your running uploads have asked for;
- `quota_used_bytes` and `quota_bytes`: how much of your space is used,
  including 8 KiB for each file and each older version, and how much you have.

The number under **Shared** on the Stash page is `owned_shared_file_count`. It isn't the number of shares, or of files that others share with you. All numbers are read together, at one moment, and the page doesn't add anything up itself.

**Changes.** Renaming, moving, deleting, going back to a version, turning agents on or off, and sharing are prepared first and only take effect after Labby has checked once more that the caller may do this. If not, or if the check takes too long, everything stays as it was. The check is finished even if the app has gone away. The list of people and the Stash are two databases, so this isn't one single transaction.

**Deleting** can't be undone. It takes exactly one of `file_id`, `file_ids`, and
`folder` (your files in exactly that folder), and removes all of the files with their shares, or none. After deleting or ending a share, nobody can open the file any more. A download that had already started may finish. The bytes may leave the disk a little later, but nobody can read them again.

Uploading and sharing change something but don't count as destructive. Which actions need an admin (`requires_admin`) and which are `destructive` is written in one place, the shared list of actions. HTTP, MCP and the web page must not decide that differently.

**When Labby asks first.** Over MCP, a person confirms each delete and each new share in their app. The question names what it is about: the filename, size, and
folder, or for several files how many, their size together and the first names, and for a
share the person it is for. An answer counts only for the very files it was asked about.
If a file joined or left the folder in the meantime, nothing happens and the next call asks
again. A call that cannot succeed fails without a question. HTTP callers and the web UI act for a
signed-in person and are not asked here.

Some apps cannot show that question, or close it unseen. The call then does
nothing and fails with `confirmation_required`, an `approval_url` and
`expires_in_seconds`. The agent gives the address, `/approve/?id=<id>`, to the
person, who signs in to Labby in a browser, reads the same question and approves
or declines. After a yes, the agent makes the same call again and it goes ahead,
once. Only the person whose Stash the agent acts in can open the question, and
only a browser sign-in with a CSRF token answers it: an access token finds
nothing at `GET` or `POST /v1/stash/approvals/{id}`. A question ends after 15
minutes, and so does an answer that is not used. At most 8 wait per person, together with those of
[Code Mode calls that cannot be undone](../surfaces/MCP.md#tool-and-data-labels-experimental). They
are kept in memory, so a restart ends them. Without `LABBY_PUBLIC_URL` there is no
address to give, and a client without form elicitation cannot delete or share.

`stash.recipients` with a `query` of at least 3 characters finds the people a file can
be shared with by name, and answers each `principal_id` and `display_name`. Like the
search on the Stash page, it is for administrators.

A share is for one file and one person, and only for reading. When you end it, the person can't open the file again, even if they know its address. A download that is running finishes. Shares have no end date, and the person can't pass them on. To give a file to someone without an account, use a [one-time link](#one-time-links) or a [public link](#public-links).

## Limits

| Limit | Default | The most you can set |
| --- | ---: | ---: |
| one file | 100 MiB | 1 GiB |
| one person's files, with running uploads | 1 GiB | 100 GiB |
| everybody's files together, with running uploads | 10 GiB | 1 TiB |
| number of files for one person | none | any |
| number of files for everybody | none | any |
| file saved in one action call | 8 MiB | fixed |
| list page | 50 | 200 |
| search query | 128 UTF-8 bytes | 1,024 bytes |
| headers of a request | 16 KiB | 64 KiB |
| people a file is shared with, per page | 50 | 200 |
| MCP resource read | 10 MiB | 25 MiB |

The size counts, not the number of files. Set `max_live_files_per_principal` or
`max_live_files_per_instance` only if you want a count limit as well. Each stored
file also counts as 8 KiB against both quotas, for its metadata and the rest of
its last disk block, so many tiny files cannot outgrow them. So does each older version that a
file keeps.
`quota_used_bytes` in `stash.stats` includes that.

A save must also leave free space on the volume that holds the Stash, whatever
the quotas still allow: 5 GiB or a tenth of the volume, whichever is smaller.
`min_free_disk_bytes` sets another amount, and 0 turns the check off. Bytes that
running uploads have reserved count as used. A save that would leave less is
refused with `quota_exceeded` before anything is written, and says that the disk
is almost full. Reads and deletes keep working. A volume that does not report its
size is bounded by the quotas alone.

The janitor removes the records of revoked grants after 30 days.

At the same time, Labby takes 2 uploads from one person and 8 from everybody, 16 downloads, and 4 MCP resource reads. 64 pieces of database work can wait. You can set these lower. For people who work on the code: every limit that can be set must have a maximum, and Labby must refuse to start with a value that isn't allowed.

**Uploads** must say how large they are, with exactly one correct `Content-Length`. Labby refuses an upload without it, with two, or with a different number of bytes than it says, and also a `Transfer-Encoding` it doesn't support or a `Content-Encoding` other than `identity`. It sets that much space aside, counts while it reads, and compares again before the file appears. An upload or download ends when nothing moves for 30 seconds, and after 10 minutes in any case. These are defaults.

**Downloads.** Both time limits also end a download
whose app has stopped reading. An HTTP download is idle when, for
`download_idle_seconds`, the HTTP layer has taken no more of the file and the
client has acknowledged none of what is still queued on its connection. The
check runs every tenth of that period, so a stalled download ends at most about
a tenth late. A slow client that keeps reading is not idle; only the total
deadline bounds it. Labby can see that queue on Linux for HTTP/1.1 over
TCP. For HTTP/2, Unix-socket listeners, and clients behind a reverse proxy,
progress is what the connection's other end takes: over a Unix socket, a client
too slow to make room in the socket buffer for a whole idle period is ended.

A deadline closes the file and returns the download's concurrency slots at once,
even if the connection stays open because the client still does not read. The
status and `Content-Length` are already sent, so there is no error response: a
client that resumes receives what was buffered, fewer bytes than declared, and
the connection closes. A download also returns its file and slots as soon as its
last byte is handed to the HTTP layer.

**Cleaning up.** Space that an upload has set aside is free again after 30 minutes. A failed upload gives back its name and space right away, or at the next cleaning round if the database can't be written. Finishing an upload waits at least five seconds for the database before it gives up with `busy`. A cleaning round handles at most 100 things. After failures the rounds come less often, up to five minutes apart and never more often than normal.

**What an app should do.** `busy` means that too much is going on: try again. `quota_exceeded` means that there is no space left: trying again doesn't help until something is deleted or a limit changes.

## How files are stored

Names, folders, shares and versions are in a SQLite database in Labby's folder. The contents are in files with random names (`blobs/`) in a folder of their own.

At startup Labby checks that folder and every folder above it. It refuses links and folders that others may change, and makes missing folders for its own user only. Everything it then creates, reads or deletes goes through that checked folder and never follows a link. It only ever works with normal files, never writes over an existing name, and refuses links, devices, sockets, pipes and other special files at every step.

**If the computer stops in the middle of an upload.** A database and a folder can't change in one step, so an upload has four:

1. Write it down as `pending` and set the space aside.
2. Save the bytes to a new temporary file, check their number, make sure they are on the disk, and give the file its final name.
3. Mark it as `committed`.
4. Give back the space that was set aside.

Only a `committed` file whose bytes are there can be read. At the next start Labby finishes or undoes what was pending, and gives back space that belongs to nothing. If it can't tell what happened, it blocks the Stash and doesn't guess.

**The check in the background.** Once Labby is ready, it goes through the stored files in small steps and removes ones that belong to nothing. If a file is missing, has another size, can't be read or removed, or wasn't made by Labby, the log names it and the check goes on.

While the content of a listed file is missing, Labby removes nothing and logs a warning, because then the database may be older than the files beside it. That ends when you bring the missing content back, or delete the file that lost it. **Copy the `blobs/` folder before you do that**: once nothing is missing any more, the next check removes what it had kept. Every read also checks its own file first. So a mismatch is always an `integrity_error`, and never an empty file or one that seems to be gone.

**At startup** Labby opens the folder and the database and then sorts out unfinished uploads. Until that is done, Labby isn't ready and Stash refuses everything. It remembers how far it got, so if it is interrupted, it goes on from there. If this fails, the Stash is blocked and no cleaning starts.

Metadata is created only while `blobs/` is empty; any entry there counts. If
`metadata.sqlite3` is missing, zero-length, or has no schema while `blobs/` is
not empty, the Stash stays blocked and removes nothing: starting empty would
leave every blob unreferenced, and the scrub would remove them. `snapshot-id` is
created only together with new metadata, so metadata without it is blocked too.
[Restoring a blocked Stash](#restoring-a-blocked-stash) describes the way back.

`/ready` answers 503 while recovery runs. A blocked Stash does not hold the rest
of the gateway back: `/ready` answers 200 with `status: "degraded"` and the code
`file_stash_unavailable`, and Stash operations answer `service_unavailable`.

Only one thing at a time writes to the database. Up to four can read at once, and share the same queue and time limits.

**What you should know about safety.** Files are stored **without encryption**, and Labby doesn't scan them for viruses. Limit who can use the computer. Your backup has to hold the database and `blobs/` from the same moment, and you have to bring both back together. Labby also doesn't merge identical files or copy them to another place.

Downloads are always offered as a file to save, with
an escaped ASCII-safe quoted `filename` fallback plus an RFC 5987 `filename*`,
`X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, a Content Security
Policy of `default-src 'none'; sandbox`, private no-store caching, and a generic
binary media type. Characters in the name that aren't safe in a header (control characters, quotes, slashes) are replaced.

### Restoring a blocked Stash

The log from the start names the reason: `file stash runtime initialization blocked`
with `MetadataMissing`, `Corrupt`, `BackupMismatch`, or another cause. The stored
files are still in `blobs/`. Keep them there until the Stash is ready again:

1. Stop Labby.
2. Copy the **entire** Stash root somewhere outside it, with ownership and
   permissions preserved. Metadata from a backup does not list blobs stored after
   that backup, and once the Stash is ready the scrub removes blobs that
   metadata does not list. This copy is then the only place that has them.
3. Restore the complete Stash root from one backup: `metadata.sqlite3`, its
   WAL/SHM files if the backup has them, `snapshot-id`, `blobs/`, and `tmp/`. Leave no
   other `metadata.sqlite3-wal` or `metadata.sqlite3-shm` beside the restored
   database, because SQLite could apply a leftover WAL to it. `labby state restore`
   does all of this for a root beneath `LABBY_HOME`, and also returns the rest of the
   installation to the backup time.
4. Start Labby, wait for readiness, and check a listing and a download.
5. Compare `blobs/` with the copy. A blob that only the copy has was stored, or
   not yet deleted, after the backup. Its name is an opaque ID and its bytes are
   the unmodified file, so it can be identified by content and uploaded again.

Restoring only `metadata.sqlite3` and `snapshot-id` beside the current blobs also
works, but Labby cannot reliably tell older metadata from current metadata: unless
the restored database lists a blob that is gone, Labby removes every blob it does
not list. Without any backup, the files can
still be read from the copy by content; names, owners, and folders were only in the
metadata. To start empty, move the whole Stash root aside, never only the
database.

## Where Stash is available, and its errors

Stash is part of the normal build (`gateway-host`). You reach it over HTTP with a sign-in, as a tool and as MCP resources, and on the web page. It has no commands of its own in the `labby` program. Where a build leaves Stash out, it isn't offered at all, so nothing fails later.

It works only on Linux for now, because it needs a way to tie every file operation to a folder that was checked. On Android, macOS, Windows and others, Labby must not offer Stash until there is such a way for them. Everything else in Labby works there.

Except for the addresses of one-time and public links, everything is under `/v1/stash/*`, behind the same sign-in and checks as the rest of `/v1`. Changes from a browser also need the CSRF token. Nothing may go around this, also not on the same computer, for uploads, downloads or MCP. Large files go over HTTP as they are. MCP has a lower limit and answers `quota_exceeded` for a larger file: download that one over HTTP.

The kinds of error are
`invalid_param`, `not_found`, `conflict`, `quota_exceeded`, `busy`,
`service_unavailable`, and `integrity_error`. If you may not see a file, the answer is the same `not_found` as for a file that doesn't exist. A missing sign-in is refused before Stash is asked. Errors have the same form as everywhere in Labby. Logs never contain paths, filenames, file contents, or anything about a person's sign-in.

A failed MCP `resources/read` has the same form in the `data` of its error, with the address as `uri` and `resource` and with
`side_effects: none_expected`:

| `kind` | When | `recovery.action` |
| --- | --- | --- |
| `not_found` | the address isn't right, the file doesn't exist, or the caller may not read it | `rediscover` |
| `quota_exceeded` | the file is over the MCP read limit | `reduce_work` |
| `busy` | no read capacity became free in time | `retry_later` |
| `integrity_error` | the stored bytes do not match the file's metadata | `inspect_and_escalate` |
| `service_unavailable` | any other storage failure | `retry_later` |
| `access_setup_required` | owner setup is not complete (this answer has no `uri` or `resource`) | `start_dependency` |

The three `not_found` cases have the same code, message, and data apart from the
caller's own URI, so a read does not reveal whether a file exists. A failed
`resources/list` or `resources/templates/list` has the same form without an address.

The log has one `action=stash.download` line for each HTTP download that got past the checks:

| Outcome | `result` | `kind` | `byte_count` |
|---|---|---|---|
| every declared byte was handed to the HTTP layer (0 for an empty file) | `success` | none | file size |
| `HEAD` request | `success` | none | 0 |
| client left, or the response was dropped, before the last byte was handed over | `error` | `cancelled` | bytes handed over |
| idle or total deadline passed | `error` | `timeout` | bytes handed over |
| stored blob is shorter or longer than its declared size | `error` | `integrity_error` | bytes accepted before the mismatch |
| request refused before streaming | `error` | the returned error kind | none |

`success` means Labby handed the declared `Content-Length` bytes to its HTTP
layer. It does not confirm receipt: the last bytes can still be in HTTP or
socket buffers when a connection breaks, and a file small enough to fit in those
buffers is recorded as `success` even if the client left while it was being
sent. A blob that grew after it was opened is detected only when the extra bytes
arrive in the same read as the last declared ones. Otherwise the download ends at
the declared size as a `success`; the extra bytes are never sent. Downloads always
return the whole file; `Range` headers are ignored.

## For people who work on Stash's code

These rules are the exact version of what the sections above explain. `scripts/check-retired-features.sh` checks that they stay.

- **What it is for:** Stash keeps personal- or Team-scoped arbitrary files. It is not the old Agent Artifact Manager.
- **What it must not become:** it has no components, revisions, workspaces, component kinds, providers, push or pull, or deployment targets. The versions of [agents' artifacts](#agents-artifacts) are the one exception: a short history that Labby writes and nobody edits, publishes or merges.
- **Whose files they are:** an owner, and a person you share with, is always an AccessStore `PrincipalId`. Stash must never make its own kind of ID, or find a person by email or name.
- **How an upload is kept safe,** since the database and the disk can't change in one step:
  1. Labby must first commit `pending` metadata and reserve the space.
  2. It writes the file to a temporary place, checks the length, makes sure it is on the disk, and moves it to its final place.
  3. Only then may it commit metadata as `committed`. Files without that mark can't be read.
  4. It releases the reserved space.
- **What counts as destructive:** Delete is destructive. Upload and grant creation mutate state but are not destructive. The shared list of actions decides this, and no surface may say otherwise.
