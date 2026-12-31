---
title: "Browser Bridge"
created: "2026-08-29"
updated: "2026-12-27"
---

# Browser Bridge

The `browser` service is Labby's Rust-native bridge to browser WebMCP tools. Labby owns durable browser identities, operator-approved pairing, authenticated live connections, sanitized catalog persistence, explicit per-document enablement, bounded invocation routing, cancellation, and stale-document protection. It does not run a separate Webby, Phoenix, LiveView, or Next.js application.

An unpacked Manifest V3 extension lives in `apps/chrome`. JavaScript remains only at the browser boundary because Chrome executes the WebMCP probe and tool call inside the page's main world. The extension connects to Labby's `/browser/socket` WebSocket and speaks the versioned JSON protocol implemented by `labby-browser`. The server accepts protocol v1 and v2 during the rolling upgrade; the shipped extension remains v1-compatible, including fingerprint-bound pairing and pairing-status polling, while unknown versions fail closed. Loopback endpoints may use HTTP/WS; remote endpoints must use HTTPS/WSS and still pass configured Host validation. Chrome 116 or newer is required; the extension sends an acknowledged versioned heartbeat every 20 seconds so WebSocket activity keeps the Manifest V3 service worker alive during otherwise idle periods and a half-open path is forced through normal reconnect handling when the heartbeat reply times out.

## Connect or turn off the extension

Select **Pair** in the extension to start a connection. An unpaired installation
stays offline until then. On startup the extension resumes a pending request or
authenticates an approved browser. A rejected or expired request stops polling
and closes the unpaired socket. Labby closes unauthenticated sockets after two
minutes and logs `handshake_timeout`. Heartbeats do not extend that deadline.

To stop all connections, open `chrome://extensions` and turn off **Labby Browser
Bridge**. Turn it back on to reconnect with the saved identity. **Pause scanning**
keeps an approved connection open and stops discovery and new page calls.

## Trust and consent

`browser.call` is classified as destructive because page callbacks may delete durable data. Page-provided read-only annotations cannot override this classification. Administrator access and catalog consent remain separate requirements; MCP clients use the gateway’s existing destructive-action confirmation contract.

Pairing uses an extension-generated Ed25519 identity and requires operator approval through the `browser` service. The Chrome extension id identifies the extension package for Origin admission; the Ed25519 public key identifies one browser installation/profile, so multiple installations of the same extension may remain paired concurrently. The private key is non-extractable and is stored as a structured-cloned `CryptoKey` in the extension's IndexedDB database; it is never exported to or stored in `chrome.storage.local`. Authentication challenges are short-lived, single-use, globally bounded, and limited to one outstanding challenge per browser identity; consumed, expired, or superseded challenge rows are pruned when Labby issues a new challenge. A pending pairing retry may be reused only by the same extension public key and never extends the request’s original expiry; a conflicting key cannot mutate an operator-visible approval target. Each pending request also has a short fingerprint derived from the request identity and public key. The extension displays that fingerprint, and `browser.pairing.approve` requires the operator to submit the matching value before Labby creates a durable browser identity. The WebSocket Origin syntax check and configured Host validation are admission filters, not proof of browser identity; a remote browser becomes trusted only after fingerprint-confirmed pairing and subsequent Ed25519 challenge authentication.

The extension intentionally fails closed when identity state is missing, corrupt, revoked, or still in the legacy extractable-JWK format. It deletes the unusable credential and its `browserId`/pending pairing association, generates a fresh non-extractable identity, and requires the operator to pair and approve it again. Removing and reinstalling the extension likewise loses the device credential and requires re-pairing. There is no key export or recovery phrase; recovery is revocation followed by a new operator-approved pairing.

The validated extension socket initializes the local daemon's browser runtime. Until that happens, runtime actions report `browser_unavailable`; `help` and `schema` remain available without opening browser state. CLI or stdio processes must target the owning daemon rather than creating a disconnected second browser runtime.

Browser storage admits one process owner through a persistent lock and requires an owned private directory with unaliased SQLite files and sidecars. Offline backup and restore share that ownership lock. Their guard also works when a folder above the directory is writable by others, as `/mnt/user/appdata` is on Unraid; the live store refuses that. Existing shared directories are refused without silently changing their permissions; repair the directory explicitly; the next extension connection retries without a daemon restart. The socket adapter admits at most 64 connections overall, at most 8 simultaneous unauthenticated handshakes per client address, and at most 8 successful pairing requests per client address in a five-minute admission window; every unauthenticated handshake is bounded to two minutes and writes are bounded to five seconds. The per-client permit is released immediately after Ed25519 authentication, so established sockets do not consume pre-authentication allowance. Direct socket peers define the client address by default; when `api.trust_forwarded_headers` is enabled behind a sanitizing reverse proxy, the first `X-Forwarded-For` address defines that admission bucket.

Once initialized, the runtime remains available after the extension socket disconnects. A failed initialization is not cached: that connection is refused with `browser_unavailable`, and the next extension connection tries again. Correct the underlying problem and let the extension reconnect; the daemon does not need a restart.

Extension authentication and page-call replies are bound to the socket generation that started them. Disconnects cancel that generation's pending page calls; late results cannot be sent through a replacement connection. Each page retains at most 1,024 cancellation/call records. If cancellation evidence exceeds this bound, new invocations fail closed until the page is reloaded, rather than evicting evidence that could allow a delayed invocation to run.

### Page-call failures

A failed page call reports its own `kind` on every surface and in the invocation audit. The kind comes from the paired browser, so Labby accepts only the kinds below; any other reported kind becomes `tool_failed`. Labby supplies the message itself and does not pass on the browser's text.

| Kind | Meaning | HTTP |
| --- | --- | --- |
| `tool_failed` | The page tool threw, or the browser reported a failure Labby does not know. | 422 |
| `permission_denied` | Scanning is paused, or the site is no longer granted in the extension. The tool was not started. | 403 |
| `stale_document` | The document was replaced, closed, or never enabled with this catalog. | 409 |
| `stale_catalog` | The page's live tools differ from the reviewed catalog. | 409 |
| `tool_not_found` | The page no longer offers the tool. | 404 |
| `webmcp_unavailable` | The page has no usable WebMCP interface. | 503 |
| `result_too_large` | The result exceeds 128 KiB or 32 levels. The tool may have completed. | 413 |
| `browser_call_capacity_exhausted` | The page's call record is full; reload the page. | 409 |
| `renderer_crashed`, `worker_crashed` | The page or the extension stopped during the call. | 502 |
| `cancelled` | The page call was aborted. | 502 |

Only `permission_denied` reports `side_effects: none_expected`. For every other kind a page callback may already have acted, so `side_effects` is `possible` or `unknown` and `recovery.same_arguments` is `discouraged` or `never`: check the page or its site before repeating a change. When a tool throws, the extension reports `tool_failed` whatever the page's error says.

Discovery stores only the origin, sanitized path, title, immutable Chrome document identity, catalog revision/fingerprint, and bounded tool metadata. It does not store page contents, cookies, form values, or executable callbacks. Observed sessions begin disabled. An administrator reads `browser.session.get` and submits its server-computed `catalog_digest` with both `browser.session.enable` and `browser.call`. The digest binds the reviewed origin, revision, fingerprint, and actual tool schemas. Each tool in the session detail also carries the page's `title` and the `origin` of the document that registered it, as the browser reports them; both are left out when they were not reported. An `origin` other than the session's own means that another site registered the tool, and the console says so. The digest covers both fields. Reusing a peer-supplied revision or fingerprint cannot preserve consent after the catalog changes. Submitting `enabled: false` turns the document off and cancels its running calls: the extension is told to abort them through the page tool's `AbortSignal`, each caller gets `stale_document`, and a call that starts at the same moment is either refused or cancelled. Calls in other documents keep running, and enabling never cancels a call. A page tool that ignores its signal can still finish its work, so check the page before assuming that nothing happened. Calls fail closed when the browser disconnects, the document or catalog revision changes, the tool is absent, capacity is exhausted, or the deadline expires.

Every page shares one socket, so a message about one page never ends the connection. An observation outside the protocol bounds, or a message whose payload cannot be decoded, gets an `error` reply of kind `invalid_request` with its `request_id`, and Labby closes the session of a document whose new catalog it refused. The socket still closes for a protocol version change, text that is not an envelope, lost authority, or a storage failure. Both sides count text in UTF-16 units: a page title has at most 200 in the extension and 512 in Labby, a tool name 128 and 256, and a description 1,000 and 8,192. A catalog has at most 64 tools, 32 levels of nesting and 256 KiB of JSON on both sides. The extension replaces lone surrogates before it sends anything.

`browser.sessions` returns metadata-only pages of at most 100 sessions and an opaque `next_cursor`; it never expands stored tool schemas. Its `catalog_fingerprint` is a fixed-size digest of the fingerprint the browser reported, which `browser.session.get` returns as reported. The shipped extension reports the SHA-256 of the canonical catalog; an older one reports the catalog itself. Use `browser.session.get` with an exact `session_id` when an operator needs the bounded catalog detail for one document. Browser SQLite work runs through a bounded blocking executor so database contention does not occupy Tokio request workers. The store applies numbered migrations transactionally and refuses databases created by a newer Labby version. The v3-to-v4 credential migration fails closed on ambiguous reused public keys by revoking all duplicated active identities, closing their sessions, invalidating their challenges, and expiring duplicated pending approvals before installing the new credential-uniqueness indexes.

The v4-to-v5 migration adds a partial index for invocations still marked `started`. Recovery uses the index to mark interrupted invocations `abandoned` without scanning completed audits. Builds that support only schema v4 cannot reopen a migrated database.

Use the generated [service catalog](../generated/service-catalog.md) and [action catalog](../generated/action-catalog.md) for the exact registered surfaces, parameters, and scope requirements.

## Extension checks

```bash
npm ci --prefix apps/chrome
npm test --prefix apps/chrome
npm run typecheck --prefix apps/chrome
```
