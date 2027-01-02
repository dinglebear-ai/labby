---
title: "Use tools that websites offer"
created: "2026-08-29"
updated: "2027-01-02"
---

# Use tools that websites offer

Some websites offer tools to agents, such as "add to cart" or "create an issue". The standard for that is called WebMCP. With Labby's Chrome extension, your agents can find these tools on the pages you have open, and use the ones you allow.

The extension is in `apps/chrome`, and its [README](../../apps/chrome/README.md) says how to install it. It needs Chrome 116 or newer. It talks straight to your Labby, and nothing else has to run. You control it with the `browser` service and the web page. The [services](../generated/service-catalog.md) and [actions](../generated/action-catalog.md) lists have the exact fields.

## Connect the extension

1. Select **Pair** in the extension. Until then it stays offline.
2. It shows a short code, the fingerprint. In Labby, approve the request and type the same code (`browser.pairing.approve`). That proves that you approve this browser, and not another one that uses its name.

The extension stays connected from then on, and connects again after a restart. If a request is refused or runs out, it stops asking. Labby closes connections that haven't signed in after two minutes, and logs `handshake_timeout`.

**To disconnect,** open `chrome://extensions` and turn off **Labby Browser Bridge**. Turn it on again to come back. **Pause scanning** keeps the connection, but finds and runs nothing.

Your Labby needs an HTTPS address. Only on this same computer may it be HTTP. The host name has to be one that Labby allows.

## Allow a page

Labby lists the tools it finds, but a page starts turned off. To allow one:

1. Look at it with `browser.session.get`. You see its tools, and a `catalog_digest` that stands for exactly what you see.
2. Turn it on with `browser.session.enable`, and send that `catalog_digest`. Each `browser.call` needs it too.

**If the page then changes its tools, your approval no longer counts**, and you have to look again. The digest covers the site, the version and each tool with what it takes. If another site put a tool into the page, its `origin` shows that, and the web page tells you.

With `enabled: false` you turn a page off. That also stops its running calls: each ends with `stale_document`, and the page is asked to stop. A page that ignores this may still finish, so look at the page before you assume that nothing happened. Other pages aren't touched.

**Every `browser.call` counts as something that could destroy data**, whatever the page says about its tools. So you need admin access and the page's approval, and your app may ask you as well.

## When a call fails

Every failure has a `kind`. Labby takes only the kinds below from the browser, and makes `tool_failed` of any other. The message is always Labby's own, and never the text of the page.

| Kind | What it means | HTTP |
| --- | --- | --- |
| `tool_failed` | The page's tool failed, or the browser reported something that Labby doesn't know. | 422 |
| `permission_denied` | Scanning is paused, or the extension may no longer use this site. The tool didn't start. | 403 |
| `stale_document` | The page was replaced, closed, or never allowed with these tools. | 409 |
| `stale_catalog` | The page's tools are no longer the ones you looked at. | 409 |
| `tool_not_found` | The page no longer has this tool. | 404 |
| `webmcp_unavailable` | The page has no WebMCP that works. | 503 |
| `result_too_large` | The result has more than 128 KiB or 32 levels. The tool may have done its work. | 413 |
| `browser_call_capacity_exhausted` | The page can't keep track of more calls. Reload it. | 409 |
| `renderer_crashed`, `worker_crashed` | The page or the extension stopped during the call. | 502 |
| `cancelled` | The call was stopped. | 502 |

**Only after `permission_denied` can you be sure that nothing happened** (`side_effects: none_expected`). After any other kind, the page may already have done something. `side_effects` is then `possible` or `unknown`, and `recovery.same_arguments` is `discouraged` or `never`. Look at the page before you repeat a change.

Calls also fail when the browser disconnects, the page or its tools change, there are too many calls, or time runs out.

## If you have to connect again

The extension has a secret key (Ed25519) that it can use but never hand out. It is in this Chrome profile's IndexedDB, and not in `chrome.storage.local`. If it is missing, broken, taken back or of the old kind (JWK), the extension deletes it, makes a new one and asks you to approve it again. The same happens when you remove and install the extension again. You can't export the key, and there is no recovery code. Take back the old connection in Labby, and approve the new one.

## What Labby keeps

For each page: its site, its path without secrets, its title, Chrome's ID for it, and its tools. Labby never keeps what is on the page, cookies, what you typed, or code.

`browser.sessions` lists up to 100 pages at a time, with a `next_cursor` for more. It leaves out the tools, so use `browser.session.get` for one page.

## Limits

| What | Limit |
| --- | --- |
| Connections | 64 |
| Connections from one address that haven't signed in | 8 at once, each for two minutes |
| Requests to pair from one address | 8 in five minutes |
| Sending a message to a browser | 5 seconds |
| Calls that Labby keeps track of for one page | 1,024. After that, new calls fail until you reload the page |
| Tools on one page | 64, with 32 levels and 256 KiB of JSON |
| Title of a page | 200 in the extension, 512 in Labby |
| Name of a tool | 128 and 256 |
| Description of a tool | 1,000 and 8,192 |

Texts are counted in UTF-16 units. The address is the one that connects. If `api.trust_forwarded_headers` is on, behind a proxy that cleans these headers, it is the first one in `X-Forwarded-For`.

## How it works inside

This part is for people who work on Labby. The code is in `labby-browser`.

**Messages.** The extension connects to `/browser/socket` and speaks JSON with a version. Labby understands versions 1 and 2, and the extension speaks version 1. Anything else is refused. Every 20 seconds the extension sends a sign of life, which keeps Chrome from stopping it. If no answer comes, it connects again. JavaScript is used only where it has to be: inside the page, where WebMCP lives.

**Who is who.** The extension's ID and the Origin only say which program knocks. The key says which browser it is, so several browsers can be paired at once. A challenge can be used once, runs out soon, and each browser has one at a time. Asking again with the same key keeps the same request and its end time. Another key can't change a request that you are looking at.

**Starting.** The first checked connection of an extension opens the store. Before that, actions answer `browser_unavailable`, while `help` and `schema` work. If opening fails, that connection is refused, and the next one tries again, so you can fix the cause without a restart. A command or a stdio process has to ask the running Labby, and doesn't open a second store.

**The store.** One process owns it, with a lock that backup and restore use too. It wants a private folder of its own, without links to its files. It refuses a shared one and doesn't change its permissions. Backup and restore also work when a folder above can be written to by others, as `/mnt/user/appdata` on Unraid. The live store doesn't.

**Updates of the store** happen in numbered steps, and a store from a newer Labby is refused. Step 3 to 4 takes back every browser whose key was used twice, closes its pages and ends its open requests. Step 4 to 5 adds an index, so that calls which were cut off can be marked `abandoned` quickly. A Labby that knows only version 4 can't open the store after that.

**Connections and calls.** An answer counts only on the connection that the call started on. When it ends, its calls are cancelled, and late answers go nowhere.

**One page can't break the others.** All pages share one connection. A message about one page that isn't right gets an `error` of kind `invalid_request` with its `request_id`, and Labby closes that page's session if it refused its tools. The connection ends only for a change of version, text that isn't a message at all, a lost approval, or a store that fails. The extension repairs broken characters before it sends anything.

`catalog_fingerprint` in `browser.sessions` is a short digest of what the browser sent, and `browser.session.get` shows that itself. Today's extension sends a SHA-256, and older ones send all the tools.

### Check your changes

```bash
npm ci --prefix apps/chrome
npm test --prefix apps/chrome
npm run typecheck --prefix apps/chrome
```
