# Labby Browser Bridge

Some websites offer tools to agents. The standard for that is called WebMCP. This Chrome extension lets your Labby find those tools on the pages you have open and use them. It connects straight to your Labby, at `/browser/socket`, and needs nothing else running.

On a page without WebMCP it does nothing. It never clicks around in a page in its place.

## Install it

You need Chrome 116 or newer. In Chrome's extensions page, turn on developer mode and load this folder as an unpacked extension.

Your Labby needs an HTTPS address. Only a Labby on this same computer may use HTTP.

## Connect it to your Labby

The extension shows a short code, the fingerprint. Give Labby the same code when you approve the connection there. That way you approve this browser, and not another one that uses the same name.

It then stays connected. It sends a sign of life every 20 seconds, which also keeps Chrome from stopping it, and connects again if no answer comes.

## Choose which pages Labby can see

- **Only sites you allowed** (`granted_sites`, the default): Labby looks at the pages that Chrome already lets the extension see. If you start Labby on a tab yourself, it may look at that one tab.
- **All tabs** (`all_tabs`): Chrome asks you for permission, and a warning stays visible. If you go back to allowed sites, the permission is taken away again.

## If you have to connect again

When you connect, the extension makes a secret key (Ed25519) that it can use but never hand out. The key stays in this Chrome profile, in IndexedDB. `chrome.storage.local` holds only settings and the connection's ID, so copying those gives nobody the key. **Your computer's key hardware doesn't protect it, though.** Whoever controls your Chrome profile and the running browser may still be able to use it.

You can't export the key, and there is no recovery code. If the key is missing, broken, taken back or of the old kind (JWK), the extension forgets the connection, makes a new key and asks you to approve it again. The same happens after you remove the extension or clear its data.

**If someone may have got into your browser, or you give the computer away:**

1. Remove this browser in Labby.
2. Clear or reinstall the extension.
3. Approve only the new request that you see.

## Check your changes

```bash
npm ci
npm test
npm run typecheck
```
