---
name: saving-files
description: Use when saving, sending, uploading, downloading, sharing or linking a file through Labby, such as a screenshot, log, report, page or archive, or when handing one to another agent, chat or machine. Covers the Stash, one-time upload links, files made in a script, public links, and why never to paste base64.
---

# Saving Files with Labby

The Stash is where a person's files live in Labby. What you save there, the person
sees on Labby's Stash page, and their other agents can find and read it.

## Never paste a file as base64

Do not read a file, encode it, and send the text, whole or in parts. It fills your
context, it often arrives cut, and nobody can open the result. Pick the row that
fits where the file is:

| The file is | Do this |
| --- | --- |
| On a disk you have a shell on | `stash.upload_link`, then `curl` |
| Made in your Code Mode script | `writeArtifact` |
| An artifact from an earlier run, or one a tool returned | `stash.save_file` with `artifact` |
| Text you have in hand and no script | `stash.save_text` |
| At a tool that wants a file, and already in the Stash | `{ stash: file_id }` in its place |

All `stash.*` actions go through one tool: `stash` with `{ action, params }`, or
`callTool("labby::stash", { action, params })` in Code Mode. `help` lists them by group.

### From a disk

```js
const link = await callTool("labby::stash", {
  action: "stash.upload_link",
  params: { filename: "screen.png", folder: "shop/shots" },
});
return link.command; // curl -fsST FILE 'https://…'
```

Run that command in your shell with the real path in place of `FILE`. It works once,
for ten minutes, for a file of any size up to the quota, and its answer is the saved
file. To check several files at once, ask for one link for each.

The other way round, `stash.download_link` gives a command that puts a Stash file on
your disk.

### Made in a script

```js
const receipt = await writeArtifact("reports/week.html", html, { contentType: "text/html" });
return receipt.stash; // { file_id, uri, open_url, folder, expires_at }
```

What you write is also kept in your own part of the person's Stash, under
`agents/<your app>/`, for 30 days. You can use it at once by its `file_id`.

- `{ stash: { folder: "reports" } }` keeps it in a folder of the person's and for
  good. Add `expires_in_seconds` for a limit.
- `{ stash: false }` keeps no copy. Use it for intermediate data.
- `receipt.stash.error` says why no copy was kept. The artifact itself is still there.
- The same path again makes a new version of the same file, with the same link.

A picture, PDF or other binary comes from a tool, not from your script: a tool that
returns a file gives `{ files: [{ artifactId, stash }] }`, already saved.

## Tell the person where it is

Every saved file comes with `open_url`, the page that shows it. Give the person that
link, not an ID or a `stash://` address. They must be signed in to Labby to open it.

For someone without a Labby account, make a public link:
`stash.public_links.create` with `file_id`. It ends after 7 days unless you set
`expires_in_seconds`, and it takes a `password` or `email_domains`. Anyone who has it
can open the file, so make one only when the person wants the file seen outside.

To share with a person who uses this Labby, find them with `stash.recipients`
(`query`, at least 3 letters of the name; for administrators), then
`stash.grants.create`. The person is asked first.

Sharing and deleting need the person's yes. If their app can't show the question, the
call fails with `confirmation_required` and an `approval_url`. Give them that link. They
sign in and approve there, and then you make the same call again. It lasts 15 minutes.

## Hand it to another agent

Give it the `uri`, such as `stash://me/files/…`. It reads text with
`codemode.readResource(uri)` or `stash.read_text`, and looks at a picture with
`stash.view`. To wait for a file to arrive in a folder, use `stash.watch`.

For a handoff that nobody needs later, use a folder that ends in `-temp`: files there
go after 7 days.

## Keep it tidy

- Save under a name a person would recognize, with its extension.
- Before saving a new copy, save under the same name and folder: it becomes the next
  version, and the older ones stay in `stash.versions`.
- `stash.list` with `space: "agents"` shows what agents made, and `space: "yours"`
  the rest. `stash.move` out of `agents/` keeps a file for good.
- Never save passwords, keys or tokens.
