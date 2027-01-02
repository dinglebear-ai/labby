---
title: "Set up the first owner without OAuth"
created: "2026-08-27"
updated: "2027-01-02"
---

# Set up the first owner without OAuth

Every Labby with access control needs a first owner. This way of setting one up needs no OAuth. It also makes a first Project, gives it a set of tools, and creates a key that lasts a short while.

It takes 2 steps. With Labby stopped, you make a **proof**, a secret file. With Labby running, you hand in the proof. **Whoever has the proof becomes the owner.** Being first or being on the same computer isn't enough.

## Before you begin

- Stop Labby before you run `prepare`, `recover` or `cleanup`.
- Choose a protected route that is turned on and uses a Loadout that exists. A Loadout is a set of things agents may use. This doesn't make either for you.
- Choose 2 new files, with full paths, in folders that only you can open. The files must not exist yet.
- **Keep the proof and the key file secret.** Keep them out of commands, logs, terminals, reports and Git.

Labby and these commands use the same lock, so they never work on the files at once. While Labby runs, only Labby changes its notes or deletes the files.

## 1. Prepare, with Labby stopped

```bash
labby auth bootstrap prepare \
  --proof-file /secure/new/labby-bootstrap-proof.json \
  --credential-file /secure/new/labby-project-credential \
  --organization-name "Example Org" \
  --project-name "Default Project" \
  --subject local-operator \
  --loadout-id production \
  --route-id operator \
  --resource https://mcp.example.com/operator \
  --scope lab:read \
  --scope lab:admin \
  --ttl 600
```

This makes the proof and the key, and writes down what it did, without the secrets, so that it can pick up after a crash. It never replaces an existing file.

Only you can read the new files. Labby notes exactly which files they are and what is in them, and doesn't follow symlinks. Your key is made here and never sent to Labby, which keeps only a fingerprint of it.

This works on Linux and Mac. On Windows it stops with an error, because Labby can't protect the files there well enough yet.

## 2. Hand in the proof, with Labby running

```bash
labby auth bootstrap consume --prepare-id PREPARE_ID
```

`PREPARE_ID` is what the first step printed. The command talks to `http://127.0.0.1:8765`. If your Labby uses another port, set `LABBY_API_BASE_URL` to its address on this computer. It isn't the same setting as `LABBY_SERVER_URL`. Labby accepts a proof only straight from this computer, never from another one or through a proxy.

The command makes sure that the files are still the same, and sends them without using a proxy from your settings. Labby then takes these steps, each only after the one before:

1. Accept the request, within limits.
2. Hold on to the Loadout and route as they are now.
3. Wait for its turn to write to the access database.
4. Make all changes in one SQLite `IMMEDIATE` transaction, so either all of them happen or none.

That makes the owner, the Project, its members, its Loadout, the links to the sign-in and key, and a record of it all. Then the proof is used up. Labby touches no files and no network during this step, and updates its notes only when it is done.

If Labby answers with an error, the command first checks whether the key already works, then tries the same thing again. If the connection breaks, it stops. **Run `consume` again with the same ID to find out how it ended.** Repeating a request that worked shows the same result and makes no new secret. A changed one is refused.

## See how it stands, and clean up

```bash
labby auth bootstrap status --prepare-id PREPARE_ID
```

This asks the running Labby and shows only what isn't secret: the state, the ID and, after it worked, the key's ID. When something doesn't match, the answer is always the same, so nobody learns what exists.

To clean up while Labby runs, use `POST /auth/bootstrap/cleanup` with the `X-Labby-Bootstrap-Proof` header and a JSON `prepare_id`. The `cleanup` command below needs Labby stopped.

Cleaning up first marks the proof and the key as dead, for good. Then it deletes exactly the files it made. If a file was replaced, shared, linked or changed, Labby leaves it and reports `manual_file_cleanup_required`. The proof and key are dead all the same. Labby never deletes a file that it isn't sure about.

## When something went wrong

With Labby stopped:

```bash
labby auth bootstrap recover --prepare-id PREPARE_ID --complete
labby auth bootstrap recover --prepare-id PREPARE_ID --revoke
labby auth bootstrap cleanup --prepare-id PREPARE_ID
```

- `--complete` finishes what was prepared. It works only with the same files, before they expire, and while the access database is still empty.
- `--revoke` makes the proof and the key useless **for good**, then cleans up.

Files that were replaced or can't be checked are never used and never deleted by themselves.

When Labby starts, its database counts more than its notes. If the database says that the proof was used and the notes still say `proof_active`, the notes are corrected. A half-finished or expired preparation is finished under the same strict conditions, or else marked as dead. What is marked as dead stays dead, even when the file still exists.

## Use the key

With the key, you can use:

- `POST /v1/access/credentials`: make another key that may do the same or less.
- `GET /v1/access/credentials/self`: see what this key is.
- `DELETE /v1/access/credentials/{credential_id}`: make a key stop working.
- `POST /auth/local-session`: sign in to the web page, over HTTPS.
- `DELETE /auth/local-session`, with the session's CSRF token: sign out.

For MCP, use the key at the protected route you made it for. Labby's main MCP address answers it with 401.

A new key can't do more or last longer than the one that made it. You make its secret yourself and send only the fingerprint. A browser session ends with the key it came from, and Labby checks the access database on each request. When that database is busy or can't be read, the answer is no. Answers aren't stored by browsers, and never tell what else exists.

## Stay safe

- Don't make the proof addresses reachable through a reverse proxy or from other computers.
- Don't copy the proof or the key into tickets, chats, test output or crash reports.
- Don't use the same file paths again, and don't repair the database by hand.
- `manual_file_cleanup_required` is a safe stop. It doesn't mean that Labby should delete the changed file.
- Keys from here, OAuth tokens, browser cookies and the token in `LABBY_MCP_HTTP_TOKEN` are 4 different things. One never works in place of another.

The [list of addresses](../generated/api-routes.md), the [OpenAPI file](../generated/openapi.json) and the [list of commands](../generated/cli-help.md) have the exact details.
