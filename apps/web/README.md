# Labby's web page

This is the page you see when you open Labby in a browser: your servers, Stash, chats and settings. It is made with Next.js and React. Building it gives plain files, which Labby carries inside its own program and serves itself. No Node server runs in production.

The page talks to Labby over `/v1/*`, for example `/v1/gateway`. **Never show a secret in it.** When an answer could hold one, ask Labby for the version with secrets taken out. **Settings**, then **Extract**, does that: it gets the results of a scan, and never the secrets that were found.

You need Node and `pnpm`, in the versions that `package.json` names.

## See your changes with a real sign-in

Use this way unless you only look at how things are drawn. Build the page in `apps/web`:

```bash
pnpm install
pnpm build
```

Then start Labby from the repository's top folder. Give it a folder of its own, as a full path, so that it can't touch the data of a Labby you use:

```bash
env -u LABBY_WEB_UI_AUTH_DISABLED -u LABBY_WEB_UI_DISABLE_AUTH \
LABBY_HOME=/absolute/path/to/disposable-labby-preview \
LABBY_WEB_ASSETS_DIR=apps/web/out \
cargo run --bin labby -- serve --host 127.0.0.1 --port 8765
```

Open `http://127.0.0.1:8765` and sign in, with the provider you set up or with this Labby's admin token. Build the page again after each change.

Use that address, and not `pnpm dev` or `pnpm start`. Those two serve only the page's files, without the sign-in, and neither other CORS settings nor a token in the page can replace it.

How the sign-in works:

- `GET /auth/session` says who you are.
- `GET /auth/login` starts the sign-in at a provider, and `POST /auth/logout` signs you out.
- `POST /auth/bearer-session` takes the token once and gives the browser a session. The page then empties the field.
- After that, `/v1/*` uses the session's cookie, with a CSRF header (`credentials: 'include'`).
- A failed sign-in is read out by screen readers. The token field is marked as wrong only when Labby refused the token itself.

**Never put an admin token in a public variable of the page.** Everybody who opens the page could read it.

## Only look at the page

```bash
pnpm install
pnpm dev
```

**This listens for every computer in your network** (`0.0.0.0`), so that you can open it on a phone.

The page asks for data at `/v1` on its own address. To ask another Labby, name it:

```bash
NEXT_PUBLIC_API_URL=http://127.0.0.1:8765/v1 pnpm dev
```

## Without any sign-in

For quick work on your own computer, you can turn the page's sign-in off. Run `pnpm build` in `apps/web` first, and then this from the top folder:

```bash
LABBY_WEB_UI_AUTH_DISABLED=true \
LABBY_WEB_ASSETS_DIR=apps/web/out \
LABBY_MCP_HTTP_TOKEN=your-local-dev-token \
cargo run --bin labby -- serve --host 127.0.0.1 --port 8765
```

Apps that connect over MCP still need the token. The page doesn't, so **anyone who can reach this address can do everything in it**. Keep it on `127.0.0.1`, and never set `LABBY_WEB_UI_AUTH_DISABLED` on a Labby that others can reach. `LABBY_WEB_UI_DISABLE_AUTH` is its older name and works too.

`just chat-local` does the same in one step, on port 8766. It listens for every computer in your network, so use it only in a network you trust. This way never tests the sign-in.

## Build the files

```bash
pnpm build
```

The files go to `out/`. `pnpm start` shows them at port 3000.

## Check your changes

```bash
pnpm lint
pnpm test
pnpm test:browser
```

`pnpm test` runs the tests that need no browser. `pnpm test:browser` runs the ones that do, and is kept apart on purpose.

There is no `typecheck` script yet: `tsc --noEmit -p tsconfig.json` still finds old problems that have nothing to do with your change. Don't add one until it passes, or it would only mislead people.

How files find each other, which `lib/tooling-contract.test.ts` guards:

- `package.json` has `"type": "module"`.
- `tsconfig.json` has `"module": "esnext"` and `"moduleResolution": "bundler"`.
- `@/*` stands for this folder.
- An import of a file nearby may leave out the ending, if Next or the test runner `tsx` reads it.
