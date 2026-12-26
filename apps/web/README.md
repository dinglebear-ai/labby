# Gateway Admin UI

Static-exportable Next.js admin UI for the `gateway` surface, vendored into the `labby` repo at `apps/web`.

The app is designed to be served as static assets while talking directly to the Rust gateway backend over HTTP. It can still be run in standalone frontend mode during development.

## Current State

- App framework: Next.js 16 + React 19
- Package manager: `pnpm` (lockfile included)
- Data mode: browser client over the Rust `/v1/gateway` endpoint, with same-origin browser session auth for hosted deployments and optional mock data for local UI work
- Security rule: browser-facing flows must use backend-supported redacted payloads for any response that can contain secrets. The Settings > Extract page requests redacted extract scan results and never receives raw extracted secret values.

## Local Usage

From this directory:

```bash
pnpm install
pnpm dev
```

The dev server binds on `0.0.0.0` so the UI is reachable from other devices on the local network during development.

The app defaults `NEXT_PUBLIC_API_URL` to `/v1`, which is the expected same-origin path once `labby serve` hosts both API and UI. Override it when pointing the UI at a different backend origin.

```bash
NEXT_PUBLIC_API_URL=http://127.0.0.1:8765/v1 pnpm dev
```

In hosted mode, the UI expects Rust-owned browser session auth:

- `GET /auth/session` boots the browser auth state
- `GET /auth/login` starts the Rust-owned login flow
- `POST /auth/logout` clears the browser session
- `/v1/*` uses same-origin requests with `credentials: 'include'`

For local binary-served UI work, first run `pnpm build` in `apps/web`.
Then, from the repository root, start `labby serve` with web auth disabled for
the browser surface only and point it at that export:

```bash
LABBY_WEB_UI_AUTH_DISABLED=true \
LABBY_WEB_ASSETS_DIR=apps/web/out \
LABBY_MCP_HTTP_TOKEN=your-local-dev-token \
cargo run --bin labby -- serve --host 0.0.0.0 --port 8765
```

That mode keeps the MCP/backend token in place while making `/auth/session` and `/v1/*` immediately usable from the exported UI on the same origin. Hosted deployments should leave `LABBY_WEB_UI_AUTH_DISABLED` unset so browser OAuth remains active. `LABBY_WEB_UI_DISABLE_AUTH` is accepted as a legacy alias.

There is also a repo shortcut for that local no-auth mode:

```bash
just chat-local
```

## Authenticated local development

Build the static export with `pnpm build`, then start the Rust host from the
repository root with both browser auth-disable variables removed. Bind the
preview to loopback and use an isolated absolute `LABBY_HOME` for disposable
preview state:

```bash
env -u LABBY_WEB_UI_AUTH_DISABLED -u LABBY_WEB_UI_DISABLE_AUTH \
LABBY_HOME=/absolute/path/to/disposable-labby-preview \
LABBY_WEB_ASSETS_DIR=apps/web/out \
cargo run --bin labby -- serve --host 127.0.0.1 --port 8765
```

Use the preview's configured sign-in provider or enter its operator bearer token
once on the sign-in screen. The UI exchanges that token through
`POST /auth/bearer-session` for a Rust-owned browser session and clears the token
input. A failed sign-in is announced to screen readers, and the message describes
the token field. The field is marked invalid only when the server refused the
token itself. Subsequent `/v1/*` requests use the session cookie and CSRF
headers. Do not embed operator tokens in public frontend environment variables.

Open the Rust origin (`http://127.0.0.1:8765`) so `/auth/*` and `/v1/*` share
cookies and CSRF state. Rebuild the export after frontend changes. A standalone
Next dev server or `pnpm start` only serves frontend assets; it does not proxy
Rust's session endpoints. CORS and a public browser token do not supply that proxy.
The no-auth flow and `just chat-local` above are separate development bypasses;
they do not exercise authenticated browser behavior.

## Static Export

Build the export artifact:

```bash
pnpm build
```

This writes the static site to `out/`.

Preview the exported assets locally:

```bash
pnpm start
```

## Module and Test Tooling Contract

This app is authored as a Next.js bundler-style ESM project. The canonical module
model is:

- `package.json` sets `"type": "module"`
- `tsconfig.json` uses `"module": "esnext"` and `"moduleResolution": "bundler"`
- absolute app imports use the `@/*` alias from `tsconfig.json`
- local relative imports may omit extensions when they are consumed by Next or
  the `tsx` test runner

The default verification path follows that same model:

```bash
pnpm test
```

`pnpm test` runs the Node-compatible unit suite through `tsx`, which honors the
same TypeScript and ESM assumptions used by the app. Browser-only checks remain
under `pnpm run test:browser`; they are intentionally separate from the default
unit gate.

Full `tsc --noEmit -p tsconfig.json` is not yet the default gate because older
UI surfaces still have unrelated strict-type debt. Do not add a package-level
`typecheck` script until that full command is green; otherwise contributors get
a verification command whose failures are unrelated to the module contract.

`lib/tooling-contract.test.ts` guards this contract so future script or
`tsconfig.json` changes do not silently split authoring, typecheck, and test
resolution semantics.

## Notes

- The imported UI code was originally developed as its own repository and is now tracked as normal source under this repo.
- Nested git metadata was removed on import so `apps/web` behaves like a standard in-repo app directory.

