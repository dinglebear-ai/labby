---
title: "File Stash"
created: "2026-09-05"
updated: "2026-12-31"
---

# File Stash

File Stash is Labby's built-in service for personal- or Team-scoped arbitrary
files owned by an authenticated principal or one explicitly selected Team. Labby owns the local metadata and
blob lifecycle, so this capability meets the built-in-service exception. An
explicitly configured remote target never falls back to File Stash.

This document is the normative File Stash contract. File Stash is registered on Linux
and is available through authenticated HTTP, generic service
dispatch, MCP resources, and the web UI. Unsupported platforms omit the service
rather than advertising handlers that cannot honor its filesystem contract.

## Boundary and non-goals

File Stash stores principal-owned files organized in virtual folders. It is not the retired Agent
Artifact Manager. V1 has no components, revisions, workspaces, component kinds,
providers, push/pull, deployment targets, Marketplace forks, drift detection,
directory import/export, or implicit synchronization. The archived Stash docs
are historical evidence only and must not be used as an implementation pattern.
The versions of [agents' artifacts](#agents-artifacts) are the one exception: a short
history that Labby writes and nobody edits, publishes or merges.

## Identity and isolation

Network and stdio operations consume the middleware-derived canonical
`VerifiedIdentity` and ask the existing AccessStore to resolve its
`PrincipalLink` to the durable AccessStore `PrincipalId`. File Stash does not
derive, hash, cache, or migrate a parallel principal namespace. The private
in-process peer is the sole exception: its host-controlled metadata may carry a
pre-resolved `access_principal_id`, which AccessStore must confirm is still
active before Stash authorization. Network and stdio transports never trust a
serialized principal ID. MCP must preserve caller
authorization through `resolve_caller_authorization`; it must never fall back to
trusted-local identity. Static bearer, Unix-peer, and trusted-local stdio
credentials work only when their stable local `PrincipalLink` is explicitly
mapped to an active service/bootstrap Principal in AccessStore. Missing,
ambiguous, inactive, or unavailable resolution fails closed before any filename,
object, grant, quota, or recipient lookup. Observability actor keys are not
authorization identities.

Personal is the compatibility default and retains the historical durable
principal key. Team operations require explicit `owner_kind=team` plus an
opaque Team ID (HTTP uses the corresponding `X-Labby-Owner-*` headers; browser
downloads use same-origin query parameters because links cannot attach
headers). Labby resolves current Team capability before lookup, and mutations
and opened downloads re-observe authority at their final boundary. Team members
may read Team files; Team administrators may manage them according to the fixed
role templates. Removing membership blocks new opens without affecting the
caller's personal files. Durable Team keys are type-prefixed, so no principal
or Team identifier can alias another owner's quota or objects. The
per-surface selector list, including the MCP `_meta` owner selection, is in
[Selecting the authority context](../access-control/MULTI_USER_AUTHORITY.md#selecting-the-authority-context).

Grant recipients are selected by a validated opaque AccessStore `PrincipalId`
from an authoritative, non-enumerating identity-selection surface, never by
email or display name. The owner and grantee IDs are in the same AccessStore
namespace. V1 rejects self-grants and duplicate active grants. Credential
rotation that keeps the same resolved Principal preserves access; a link change,
issuer change, or deleted/deactivated recipient denies access and never silently
retargets a grant.

## Object and filename contract

Each upload receives a random opaque file ID. The canonical reference is:

```text
stash://me/files/{opaque_file_id}
```

`me` is a fixed authorization-context authority label, not an ownership
namespace embedded in the URI. The opaque ID selects one object; each read then
authorizes the resolved caller as its owner or an active grantee. The exact same
URI therefore works for owner and grantee. It stays bound to that one object
until deletion; rename and move preserve it, and a later upload never reuses it. Only saving
the same name again changes what the URI returns: the file then holds the new content, and
what it held before stays reachable as an older version (see
[Older versions](#older-versions)).
Owner and shared files with equal display names remain unambiguous.

List, search, metadata, save, rename, move, and `stash.read_text` (in `file`)
return `owner_ref` with each file, so a caller can tell which files belong to
the same owner without learning who that is. An upload answer and MCP
`resources/list` do not carry it; read it with `stash.metadata`. It is an HMAC of
the caller's scope and the file's owner, keyed by the Stash's private
`snapshot-id`:

- one owner's files always have the same `owner_ref` for one caller, across
  restarts and matching restores, and two owners' files never share one;
- a Team's files carry the Team's code, not the uploading member's;
- the same owner has a different code for each caller, and for the caller's
  Personal and Team views, so compare codes only within one scope;
- it is not a principal ID, and no action accepts it.

Treat `snapshot-id` and its copy inside `metadata.sqlite3` as secrets. Anyone who
has the value can check a guessed principal ID against an `owner_ref`.

Anyone can share a file into any folder name, so a client that groups shared
files by folder or filename must group them by `owner_ref` too.

MCP clients select a Team-owned resource view per request with the
`ai.dinglebear.labby/stashOwner` request `_meta` object, for example
`{"kind":"team","id":"team-id"}`. Omitting it (or selecting
`{"kind":"personal"}`) uses the caller's Personal Stash. This is only a
scope selector: Labby resolves the verified identity and rechecks current Team
membership and read capability before listing or opening any resource.

The client filename is display metadata only and never becomes a storage path.
For multipart input, take only the final path component after splitting the raw
filename on both `/` and `\\`, in that order before Unicode normalization; this
turns browser values such as `C:\\fakepath\\report.pdf` into `report.pdf`.
Normalize that component to Unicode NFC, then reject an empty value, `.`/`..`,
controls, remaining separators, NUL, invalid UTF-8, or more than 255 UTF-8 bytes.
An owner cannot have two live files with the same case-folded normalized name
in the same folder. Pending uploads also reserve that name. The same filename
may exist in different folders. The owner saving or
uploading a name again replaces that file's content and keeps the previous content
as an older version. Every other collision returns `conflict`: renames, moves, and
one-time links never overwrite, and neither does a save with `replace: false`.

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

Unix-peer and other owners need the same active AccessStore principal as for any
other Stash operation, which is checked again before the content is written.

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
started off stay as they are.  This is a filter by surface, not by credential: a program
that calls the HTTP API with the owner's credential reads what the owner can.

A Loadout can hold agents on its route to [listed files](../guides/SKILLS_AND_LOADOUTS.md#loadouts-of-single-items).
Every other file then does not exist there, and saving, uploading and watching are
refused. Listing a file does not turn its `agent_access` on.

## Context documents and repo folders

Use `stash.save_text` to save exact UTF-8 Markdown or plain text from a ChatGPT
conversation. It returns file metadata and the stable MCP resource URI. Documents
are private in the caller's Personal Stash by default; an explicit Team selector
or grant uses the same existing Stash authorization rules.

Where Code Mode serves the `labby` namespace (see
[Code Mode](../dev/CODE_MODE.md)), Stash is the Code Mode `labby::stash` tool
for callers with a verified identity on a native transport; elsewhere the
router stays on `tools/list`. Each call runs with the
original request's context, so Stash receives the caller's identity; direct
calls to the native `stash` tool keep working. Stash is excluded from the
context-free `__in_process__` synthetic peers.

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
with `text/markdown`, or plain text with `text/plain`. `stash.read_text` is a tool
fallback: it returns at most 16 KiB of UTF-8 content plus `next_cursor`; continue
with the same URI and that cursor until it is null. Every continuation rechecks
file access, and answers `conflict` when the file got a new version meanwhile: start
again without a cursor. Every other file is a binary MCP resource that carries its
own media type; saving text explicitly selects text resource behavior.

Documents are capped at 512 KiB and also consume ordinary Stash quota. The save
result contains metadata, not an echo of the content. To save a revision, save
the same name again: what the document held stays as an older version.
Content remains untrusted passive context, not executable instructions or a
rendered inline preview. If a request is interrupted, list/search before retrying;
a save may have completed even when the client did not receive its result.

`folder` is optional display metadata. Omit it when saving to use Unfiled (`""`).
Use repo names such as `dinglebear-ai/labby`, or arbitrary folders such as
`research`. Slash-separated segments support organization without creating host
directories. Paths normalize to Unicode NFC, are case-sensitive, and reject
controls, backslashes, empty segments, `.`/`..`, or more than 1,024 UTF-8 bytes
(255 bytes per segment). A folder does not change ownership, grants, or the URI.
Empty folders are not persisted; `stash.folders` lists only folders with visible
files and their file counts, with a bounded continuation cursor.

`stash.list` and `stash.search` accept an exact `folder` filter. Omission searches
all visible folders; `""` selects only Unfiled. `stash.move` accepts `file_id` and a
destination `folder`, including `""`. The web UI offers folder selection, uploads
into the selected folder, moving owned files through their Manage dialog,
deleting a chosen folder's files after one confirmation, picture thumbnails and
previews, and how much of the quota is used. Thumbnails and previews are ordinary
downloads drawn from a local blob; SVG files are never drawn.
HTTP listing accepts `?folder=...`; folder enumeration is `GET /v1/stash/folders`.
Binary HTTP uploads accept the percent-encoded `X-Labby-Stash-Folder` header.

Labby does not infer a current local repository from a ChatGPT connection and
does not write into a Git checkout. An agent that knows its checkout can identify
the repository from its Git remote and pass that folder when saving/searching;
ChatGPT can use a repository or folder named in the conversation. Without that
context, use Unfiled and move the document later. Folder organization and saved
content survive a Labby restart. The schema v3 migration retains existing files,
reservations, quotas, and grants as Unfiled binary objects. The schema v4 migration
adds expiry, one-time links, and who saved a file; no existing file gets an expiry.
Schema v5 adds agents' artifacts, their versions, and agent access, and changes no
existing file. Schema v6 lets a file keep the versions that a later save replaced, and
adds the text index; the text of existing files is indexed in the background after the
upgrade. Schema v7 adds public links and makes no existing file public. Older binaries cannot open an upgraded database, so rollback requires a
matching backup.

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

### Upgrading existing Stash state

Before upgrading, block client traffic, let uploads finish, and stop the owning
Labby service. Check that `pending_uploads` is empty, then copy the **entire**
Stash root with ownership and permissions preserved: `metadata.sqlite3` and any
WAL/SHM files, `blobs/`, `tmp/`, and `snapshot-id`. Retain the previous binary.
Copying the database alone does not provide a restorable Stash snapshot.

Start the qualified new binary while client traffic remains blocked and wait
until `/ready` answers 200 without `file_stash_unavailable` in `degraded`; with
that code the Stash is blocked although the process serves. Run the following
read-only comparison, replacing both absolute paths with the upgraded and preserved roots. This procedure requires
zero pending uploads so restart recovery cannot change the baseline. Every
difference count must be zero; version must be `7`, integrity must be `ok`, and
the foreign-key check must return no rows. Ignore `incorrect_legacy_defaults` when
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

Verify authenticated listing and an existing binary resource before reopening
client traffic. If verification fails, stop the new service, preserve the
upgraded root separately, restore the complete matching backup, restore the
previous binary, then start it and verify readiness the same way. Never point an
older binary at v7 state. Once client writes resume, restoring the pre-upgrade backup
discards subsequent changes; preserve the upgraded state for recovery.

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

## Operations and metadata

Stash supports upload, text and file save, text read, picture view and compare, one-time links, folder watches, folder enumeration and moves, list/search,
metadata read, download, delete, grant create, grant list, and grant revoke. Lists are cursor-paginated in stable
`created_at DESC, file_id DESC` order. Search matches a case-insensitive substring
of the normalized display name against every visible file, so a page holds only
matches and a null cursor means there are no more. With `in: "content"` it
matches the text inside stored documents instead (see Search inside documents).
The stats response defines:

- `owned_file_count`: committed, non-deleted files owned by the caller;
- `owned_shared_file_count`: those owned files with at least one currently
  active, non-expired grant (one file counts once regardless of grant count);
- `owned_committed_bytes`: persisted bytes of committed, non-deleted owned files
  and of their older versions;
- `owned_reserved_bytes`: declared bytes held by the caller's pending uploads;
- `quota_used_bytes` and `quota_bytes`: what counts against the caller's quota,
  including 8 KiB per file and per kept older version, and that quota.

The mock's **Shared** summary card is `owned_shared_file_count`, not grant count
or files shared with the caller. All stats come from one authoritative snapshot,
not UI aggregation.

Rename, move, delete, version restore, agent access, grant creation, and grant revocation stage their metadata
inside an unpublished transaction and revalidate the caller's selected owner
authority immediately before commit. Rejection or an authority-check timeout
rolls back metadata, name claims, grants, and quota changes. The owned operation
finishes that check even if its requesting transport disconnects. Authority
validation spans separate Access and Stash stores; this is not a cross-database
transaction.

Delete is destructive. It takes exactly one of `file_id`, `file_ids`, and
`folder` (the files the owner has in exactly that folder), and
atomically removes the metadata rows and their cascade-owned grants in one
metadata transaction, for all of the files or none. Delete and revoke prevent all new opens immediately.
Authorization is snapshot-on-open: a stream whose authorized regular-file handle
was already opened may finish, while later opens fail. Physical reclamation may
be asynchronous, but a deleted object never becomes newly readable. Upload and
grant creation mutate state but are not destructive. Shared action metadata is the only source for
`requires_admin` and `destructive`; surface adapters must not reclassify them.

Over MCP, a person confirms each delete and each new grant through the client's
form elicitation. The question names what it covers: the filename, size, and
folder, or the count, total size, and first names for several files, and for a
grant the recipient. An answer counts only for the very files it was asked about.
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

Grants are explicit, read-only, and bind one file to one grantee AccessStore
`PrincipalId`. Revocation is effective for the next open, including an already
discovered URI; it does not abort a stream opened under an earlier valid
snapshot. V1 does not expire grants or permit re-sharing. The only bearer links
are the short-lived one-time links above.

## Limits and backpressure

Defaults are intentionally conservative for a local operator service:

| Limit | Default | Configurable maximum |
| --- | ---: | ---: |
| file bytes | 100 MiB | 1 GiB |
| principal committed plus reserved bytes | 1 GiB | 100 GiB |
| instance committed plus reserved bytes | 10 GiB | 1 TiB |
| live files per principal | none | any |
| live files per instance | none | any |
| file saved in one action call | 8 MiB | fixed |
| list page | 50 | 200 |
| search query | 128 UTF-8 bytes | 1,024 bytes |
| request-header bytes | 16 KiB | 64 KiB |
| grant recipients returned per page | 50 | 200 |
| MCP resource read | 10 MiB | 25 MiB |

Bytes, not a file count, bound a Stash. Set `max_live_files_per_principal` or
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

The runtime also bounds concurrent uploads per principal (2) and instance (8),
instance downloads/disk reads (16), MCP resource reads (4), and database blocking
work (one 64-entry queue). Defaults may be lowered. Implementations must provide
bounded maxima for every exposed override and reject invalid startup config.

Uploads require exactly one valid `Content-Length`, reject any unsupported
`Transfer-Encoding`, and require absent or `identity` `Content-Encoding`.
Absent, malformed, duplicate, understated, overstated, or body-mismatched lengths
are rejected. The runtime reserves exactly the declared bytes transactionally,
checks the incremental byte count while reading, and compares the final persisted
byte count exactly to `Content-Length` before publication. Upload and download
idle and total deadlines default to 30 seconds and 10 minutes, respectively.

Both download deadlines run beside the response, so they also end a download
whose client has stopped reading. An HTTP download is idle when, for
`download_idle_seconds`, the HTTP layer has taken no more of the file and the
client has acknowledged none of what is still queued on its connection. The
check runs every tenth of that period, so a stalled download ends at most about
a tenth late. A slow client that keeps reading is not idle; only the total
deadline bounds it. The client's queue is visible on Linux for HTTP/1.1 over
TCP. For HTTP/2, Unix-socket listeners, and clients behind a reverse proxy,
progress is what the connection's other end takes: over a Unix socket, a client
too slow to make room in the socket buffer for a whole idle period is ended.

A deadline closes the file and returns the download's concurrency slots at once,
even if the connection stays open because the client still does not read. The
status and `Content-Length` are already sent, so there is no error response: a
client that resumes receives what was buffered, fewer bytes than declared, and
the connection closes. A download also returns its file and slots as soon as its
last byte is handed to the HTTP layer.

Pending reservations expire after 30 minutes. An upload that fails does not wait
for that: it releases its name and quota before the error is returned, or leaves
them to the next janitor pass if the metadata writer stays unavailable. Finishing
or releasing an admitted upload waits at least five seconds for that writer
before it gives up as `busy`. A
bounded janitor processes at most 100 expired items per pass with exponential
backoff capped at five minutes; the cap cannot be shorter than the normal
janitor interval. Permit or queue saturation returns a retryable
`busy` error; quota exhaustion returns `quota_exceeded` and is not retried until
state or limits change.

## Storage, durability, and content safety

Metadata is durable SQLite state under Labby's configured state root. Blobs use
opaque storage names beneath a dedicated root. Startup validates the root and
every existing ancestor without following links, rejects symlinks/reparse points
and insecure ownership or permissions, and creates missing descendants with
owner-only permissions. All create/read/delete/reconcile operations are
descriptor-relative beneath the validated root and no-follow. They accept only
regular-file handles, create temporary and final blob names exclusively, and
reject links, reparse points, devices, sockets, FIFOs, or other special files at
every lifecycle stage.

SQLite and the filesystem cannot commit atomically. Upload therefore uses an
explicit crash-consistent state machine: (1) commit `pending` metadata and quota
reservation; (2) stream to an exclusively created temp file, verify the exact
length, fsync the file, exclusively publish the opaque blob, then fsync the blob
directory; (3) commit metadata as `committed`; and (4) release the reservation.
Only `committed` rows with a verified regular blob are readable. Restart recovery
reconciles pending publication state before readiness: it completes or rolls back
pending rows, releases orphaned reservations, and fails closed on ambiguous state.
After readiness, a cancellation-aware background scrub checks committed blobs and
removes unreferenced temp/blob files in bounded batches. A missing, resized, or
unreadable blob, an unremovable file, or an entry Labby did not create is logged
by its ID or name and skipped; it does not stop the pass. While a committed blob
is missing, unreferenced blobs are kept and a warning is logged: the metadata may
then be older than the files beside it. Restoring the missing blob, or deleting
the file that lost it, ends that. Save a copy of the blobs folder first: once
no committed blob is missing, the next pass removes the blobs it had kept. Reads independently verify
the selected blob before opening it, so a database/blob mismatch remains an
`integrity_error`, never an empty or missing file, while the scrub is in progress.

Startup opens and validates the root and database, then performs crash-critical
pending-upload reconciliation in a background lifecycle task. Readiness and
every Stash operation fail closed with a recovering/unavailable state until
that pass finishes. Its cursor is durably checkpointed after each bounded batch,
so an interrupted process resumes without replaying completed entries. Once the
runtime becomes ready, committed-blob verification and orphan hygiene continue
as non-critical background work; opened blobs still verify their expected size.
Synchronous descriptor-relative filesystem batches run on the blocking pool.
A recovery error changes the runtime to a blocked state and prevents the janitor
from starting.

Metadata is created only while `blobs/` is empty; any entry there counts. If
`metadata.sqlite3` is missing, zero-length, or has no schema while `blobs/` is
not empty, the Stash stays blocked and removes nothing: starting empty would
leave every blob unreferenced, and the scrub would remove them. `snapshot-id` is
created only together with new metadata, so metadata without it is blocked too.
[Restoring a blocked Stash](#restoring-a-blocked-stash) describes the way back.

`/ready` answers 503 while recovery runs. A blocked Stash does not hold the rest
of the gateway back: `/ready` answers 200 with `status: "degraded"` and the code
`file_stash_unavailable`, and Stash operations answer `service_unavailable`.

SQLite mutations retain one serialized transactional writer. Query-only work is
distributed across a bounded four-connection read pool, with shared queue and
deadline admission, so unrelated reads can overlap without weakening write
ordering or overload behavior.

File content is untrusted and plaintext at rest in v1. Operators must include
both database and blob directories in a consistent backup and restrict host
access; restore must preserve their shared generation. Encryption at rest,
malware scanning, content preview/rendering, deduplication, and
remote replication are deferred. HTTP downloads use attachment disposition with
an escaped ASCII-safe quoted `filename` fallback plus an RFC 5987 `filename*`,
`X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, a Content Security
Policy of `default-src 'none'; sandbox`, private no-store caching, and a generic
binary media type. Header construction replaces control characters, quotes, and
path separators that cannot be represented safely. The web UI never executes,
frames, or previews uploaded content inline.

### Restoring a blocked Stash

The startup log names the reason: `file stash runtime initialization blocked`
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

## Surfaces and errors

File Stash is default `gateway-host` functionality on supported platforms with
authenticated HTTP, generic service action metadata/tool dispatch, MCP resource
reads, and the web UI. It has no bespoke clap tree. Feature slices agree: a
surface is absent when its owning runtime is not compiled or available, rather
than advertising a handler that fails later.

The v1 durable runtime is available only where Labby can anchor SQLite and blob
operations to verified directory handles. Linux is the currently qualified
target. Android, macOS, Windows, and other unsupported targets fail initialization
closed and must not register or advertise File Stash until a sanctioned
handle-relative implementation exists; the rest of `gateway-host` remains
available.

Apart from the one-time links, every Stash route is under `/v1/stash/*` and remains behind the ordinary `/v1` authentication,
host/origin, and authorization middleware. Cookie-authenticated mutations also
require the shared CSRF validation. No loopback, multipart, download, or MCP
adapter bypass is permitted. HTTP streams large bodies without JSON/base64 wrapping. MCP resource reads apply
the lower MCP ceiling and return `quota_exceeded` when the object is too large;
clients use HTTP download for larger files. Stable agent error kinds are
`invalid_param`, `not_found`, `conflict`, `quota_exceeded`, `busy`,
`service_unavailable`, and `integrity_error`. Authorization failures and probes
of another principal's object or grant use the same non-enumerating `not_found`
shape. Authentication failures occur before service dispatch. Every error keeps
the shared agent error envelope and HTTP mapping; raw paths, identity material,
filenames, authorization values, and file content are excluded from logs.

A failed MCP `resources/read` carries the same envelope in the JSON-RPC error
`data`, with the requested URI as `uri` and `resource` and with
`side_effects: none_expected`:

| `kind` | When | `recovery.action` |
| --- | --- | --- |
| `not_found` | the URI is malformed, the file does not exist, or the caller may not read it | `rediscover` |
| `quota_exceeded` | the file is over the MCP read limit | `reduce_work` |
| `busy` | no read capacity became free in time | `retry_later` |
| `integrity_error` | the stored bytes do not match the file's metadata | `inspect_and_escalate` |
| `service_unavailable` | any other storage failure | `retry_later` |
| `access_setup_required` | owner setup is not complete (this answer has no `uri` or `resource`) | `start_dependency` |

The three `not_found` cases have the same code, message, and data apart from the
caller's own URI, so a read does not reveal whether a file exists. A failed
`resources/list` or `resources/templates/list` carries the envelope without a URI.

Each HTTP download request that reaches the handler writes one terminal
`action=stash.download` event:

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
