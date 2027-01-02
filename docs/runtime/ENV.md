---
title: "Environment variables"
created: "2026-07-30"
updated: "2027-01-02"
---

# Environment variables

You can set some of Labby's settings, and all of its keys, as environment variables. Put them in `~/.labby/.env`, one `NAME=value` on each line, or set them where Labby is started.

This page explains the ones you need for reaching Labby, signing in, Code Mode and updates. The complete list is generated from the code: [as a page](../generated/env-reference.md) or [as JSON](../generated/env-reference.json). Most settings that aren't secret can also go in [`config.toml`](./CONFIG.md).

## Labby's folder

`LABBY_HOME` is the folder where Labby keeps its settings and data. It must be a full path. Without it, the folder is `~/.labby`. Labby then reads `config.toml` and `.env` there and nowhere else, also when it saves a key, and keeps the list of people and permissions in `access.db` there. If it can't read `.env`, it says so and stops. [Files and which value wins](CONFIG.md#files-and-which-value-wins) says which folders Labby accepts.

**Sign-ins.** By default `auth.db` and its signing key `auth-jwt.pem` are in the same folder. Only `LABBY_AUTH_SQLITE_PATH` and `LABBY_AUTH_KEY_PATH`, or the same settings under `[auth]`, put them somewhere else. They don't move `access.db`, which can't be moved on its own.

**If you set `LABBY_HOME` on a Labby that already runs,** it no longer reads the old `~/.labby/auth.db`, where the sign-ins and known apps are. It starts with an empty one and a new key. Labby never moves, copies or deletes the old files. It warns at startup, and Doctor shows `auth:legacy-store` with both paths. Move `auth.db` and `auth-jwt.pem` into the new folder, or set the two variables above to the old files.

**The service `labby.service`** checks its port before it is installed or restarted. It takes it from `/home/labby/.labby/.env`, then `/home/labby/.labby/config.toml`, then 8765. The `LABBY_MCP_HTTP_PORT`, `HOME` or `LABBY_HOME` of the admin who types the command make no difference, because systemd doesn't get them.

**Keys for your servers.** A name in `bearer_token_env` is looked up in the environment first and then in `$LABBY_HOME/.env`. A `LABBY_HOME` that isn't a full path is ignored here. The variable must hold something. Otherwise the server fails with `upstream_credential_missing` before Labby connects or starts anything. If the environment has an empty or unreadable value, Labby doesn't use an older one from the file. See [the token of a server](../services/UPSTREAM.md#bearer-token).

If `labby mcp` runs on its own, it uses the folder it finds for itself. To make it share the projects and people of a running Labby, [name that Labby](#remote-gateway-cli-usage).

## Keys from 1Password

Labby can read a key from 1Password (`op://vault/item/field`, with `op read`) in one place: the `token` of a Claude account in
[`agent_host.accounts.add`](../services/AGENT_HOST.md). Everywhere else it takes
the text as it is. Space around the reference is ignored. `op://` must be in small
letters and without quotes; Labby refuses anything else that looks like a reference with `invalid_param`, and doesn't store it as the token.

- `LABBY_OP_PROGRAM` is the `op` program to run. Default: `op` on the `PATH`.
- `op` must be signed in for the OS user that runs Labby. For a service, set
  `OP_SERVICE_ACCOUNT_TOKEN` or a 1Password Connect server in its environment.
  On a workstation the 1Password desktop app also works.
- Each read may take up to 30 seconds, then fails.

## Putting one stdio server on an address

The proxy has a token of its own, not the admin token of your Labby:

```env
LABBY_PROXY_BEARER_TOKEN=replace-with-a-generated-secret
```

`proxy.bearer_token_env` can name another variable. `labby config proxy set --auth bearer` makes a token and saves it if there is none. Pipe one into `--bearer-token-stdin` to replace it. It never goes into `config.toml`.

Two more variables have to do with it:

```env
LABBY_TAILSCALE_BIN=tailscale
LABBY_GW_UPSTREAM_STDERR=debug
```

`LABBY_PROXY_TEST_RENEW_MS` is only for tests (the feature `proxy-testkit`). With sign-ins, the proxy also uses the variables for a running Labby below. The other `[proxy]` settings (who can reach it, sign-in, path, port and range, permissions, environment, shutdown) have no variables. See the [stdio MCP proxy guide](../guides/STDIO_MCP_PROXY.md#settings) and the [generated list](../generated/env-reference.md).

## Signing in

With one fixed token:

```env
LABBY_AUTH_MODE=bearer
LABBY_MCP_HTTP_TOKEN=replace-me
```

With real sign-ins, through Google:

```env
LABBY_AUTH_MODE=oauth
LABBY_PUBLIC_URL=https://lab.example.com
LABBY_GOOGLE_CLIENT_ID=google-client-id
LABBY_GOOGLE_CLIENT_SECRET=google-client-secret
LABBY_AUTH_ADMIN_EMAIL=admin@example.com
```

Through Authelia (open beta; don't set Google's variables at the same time):

```env
LABBY_AUTH_MODE=oauth
LABBY_AUTH_PROVIDER=authelia
LABBY_PUBLIC_URL=https://lab.example.com
LABBY_AUTHELIA_ISSUER_URL=https://auth.example.com
LABBY_AUTHELIA_CLIENT_ID=labby
LABBY_AUTHELIA_CLIENT_SECRET=replace-me
# Optional only when the exact issuer uses a private CA:
# LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN=https://auth.example.com
# LABBY_AUTHELIA_CA_CERT_PATH=/etc/labby/authelia-ca.pem
LABBY_AUTH_ADMIN_EMAIL=admin@example.com
```

Through Linear ([setup and who gets in](OAUTH.md#linear)):

```env
LABBY_AUTH_MODE=oauth
LABBY_AUTH_PROVIDER=linear
LABBY_PUBLIC_URL=https://lab.example.com
LABBY_LINEAR_CLIENT_ID=linear-oauth-client-id
LABBY_LINEAR_WORKSPACE_ID=2a5332a8-b7a7-465e-aaae-fc59f8e65566
LABBY_AUTH_ADMIN_EMAIL=admin@example.com
```

Through any other OpenID Connect service ([who gets in and what the service must offer](OAUTH.md#openid-connect-login)):

```env
LABBY_AUTH_MODE=oauth
LABBY_AUTH_PROVIDER=oidc
LABBY_PUBLIC_URL=https://lab.example.com
LABBY_OIDC_ISSUER_URL=https://login.example.com
LABBY_OIDC_CLIENT_ID=labby
LABBY_AUTH_ADMIN_EMAIL=admin@example.com
LABBY_AUTH_ALLOWED_EMAIL_DOMAINS=example.com
```

More settings, all optional:

```env
LABBY_AUTH_SQLITE_PATH=/var/lib/labby/auth.db
LABBY_AUTH_KEY_PATH=/var/lib/labby/auth-jwt.pem
LABBY_AUTH_ALLOWED_REDIRECT_URIS=https://callback.example.com/callback/*
LABBY_AUTH_ALLOWED_EMAIL_DOMAINS=example.com,corp.example.com
LABBY_GOOGLE_CALLBACK_PATH=/auth/google/callback
LABBY_GOOGLE_SCOPES=openid,email,profile
LABBY_AUTH_ACCESS_TOKEN_TTL_SECS=3600
LABBY_AUTH_REFRESH_TOKEN_TTL_SECS=2592000
LABBY_AUTH_CODE_TTL_SECS=300
LABBY_AUTH_TOKEN_REQUESTS_PER_MINUTE=120
LABBY_AUTH_CODEX_ISSUER_COMPATIBILITY=false
LABBY_AUTH_MACHINE_CLIENTS_JSON=[{"client_id":"ci-agent","client_secret":"replace-me","resources":["https://lab.example.com/mcp"],"scopes":["lab"]}]
LABBY_AUTH_ENTERPRISE_ISSUERS_JSON=[{"issuer":"https://idp.example.com","jwks_uri":"https://idp.example.com/jwks","allowed_client_ids":["ci-agent"]}]
```

The ones that aren't secret can also go under `[auth]` in `config.toml`.

What to know:

- `LABBY_AUTH_MODE` is `bearer` unless you set it. Then the token is `LABBY_MCP_HTTP_TOKEN`.
- `oauth` needs `LABBY_PUBLIC_URL`, `LABBY_AUTH_ADMIN_EMAIL`, and the variables of exactly one sign-in service, all of them.
- `LABBY_PUBLIC_URL` is also used for the public description of Labby's sign-in (RFC 9728), inside the tokens Labby issues, and for the host names it answers to.
- **Authelia** is open beta. The tests use version 4.39.10. Register only `/auth/oidc/callback`, `client_secret_basic`, the authorization code flow and PKCE S256, with `openid email profile`. Don't allow `offline_access`.
- **Admins.** `LABBY_AUTH_ADMIN_EMAIL` is one email address or several with commas, such as `owner@example.com,second-admin@example.com`. If it's empty with `oauth`, Labby doesn't start, so that nobody gets in by accident. Only people who sign in in the browser with one of these verified addresses get full rights (by default `lab:read lab:admin`).
  - You can change the list under **Settings → Authentication → Administrators**, one address on each line or with commas. That is the `setup` action `settings.env.update`. It takes effect after a restart.
  - Only an admin in the browser, someone on the computer itself, or someone with the admin token can save it. Labby refuses an empty list or one that isn't right, whichever way it is saved (`settings.env.update`, `draft.set`, `draft.commit`).
  - If the service that starts Labby sets this variable to another value than `.env`, you can't change it in Settings, because the environment wins. `settings.state` then shows the value in use with `overridden_by_env`, the page shows it for reading only, and `settings.env.update` refuses.
- **Other people.** You let them in by email, in a list in Labby's database. That lets them in and doesn't make them admins: they get the same rights with each `<prefix>:admin` lowered to `<prefix>` (by default `lab:read lab`). To make someone an admin, use `access.platform_admin.grant`. See [what a browser sign-in may do](./OAUTH.md#browser-session-scopes-and-domain-admission).
- **Everyone from a domain.** `LABBY_AUTH_ALLOWED_EMAIL_DOMAINS` lets in everyone with a verified account of these domains. It isn't the same everywhere, which is a known problem: see [the table](./OAUTH.md#domain-allowlist-behavior-by-provider-and-surface). When someone signs in, Google goes by the company the account belongs to (`hd`), and Authelia and `oidc` by the verified email address. Later requests from the browser look at the domain only with Authelia and `oidc`. Joining a project's MCP team by itself goes by the email address with all three. Empty, the default, turns this off.
- `LABBY_GOOGLE_CALLBACK_URL` sends people back to another host after Google, if your web page isn't at `LABBY_PUBLIC_URL`.
- `LABBY_AUTH_CODEX_ISSUER_COMPATIBILITY=true` gets around [a bug in Codex](https://github.com/openai/codex/issues/34684) for now. It turns off a safety check (RFC 9207), so remove it once your Codex is fixed.
- `LABBY_OAUTH_ISSUER`, `LABBY_OAUTH_AUDIENCE` and `LABBY_OAUTH_CLIENT_ID` are no longer used.

## Remote Gateway CLI Usage

You can control a Labby on another computer from your own command line. Set its address and its token:

```env
LABBY_MCP_HTTP_TOKEN=same-token-as-the-daemon
LABBY_SERVER_URL=https://labby.example.com
```

Or sign in once with `labby auth login --server <url>` and leave the token out. Commands for servers, sign-ins, addresses, discovery, imports and Code Mode then work on that Labby, and so does `labby proxy`. They don't change your local `config.toml`. [Connect your MCP servers](../services/GATEWAY.md) explains why a running Labby is asked first. `LABBY_SERVER_URL` doesn't change where a Labby listens, and it isn't in the generated list.

- The token must be the one that the other Labby uses itself. If you set it in your shell, it wins over a saved sign-in. If it only comes from Labby's own `.env`, a sign-in saved for that address wins. Without either, you get `auth_required` or `auth_failed`.
- **Labby never falls back to this computer** when you named another one. If the address isn't right, or doesn't answer, or refuses you, or has a version that doesn't fit, the command fails and doesn't touch your local `config.toml`. The error names the address and the cause. If it happened before anything was done, the error says that there are no side effects. If Labby isn't running there, start it with `labby serve`.
- Without an address, the command looks for a running Labby by itself: on this computer, then at `LABBY_MCP_GATEWAY_URL`, then at `LABBY_PUBLIC_URL`. If it finds none in a short time, it works with the local files, which is how you set up a new Labby.
- `/mcp` at the end of the address is taken off, and a path of your proxy stays. Another computer needs HTTPS. This one can use HTTP. Labby follows no redirects, and refuses an address with a user name, a query or a `#` part.
- `--server` or `--context` on a command wins over the variables. So does a context you chose, if no variable is set. These use the sign-in saved for that address, never `LABBY_MCP_HTTP_TOKEN`, and never fall back either.
- The Claude plugin sets `CLAUDE_PLUGIN_OPTION_SERVER_URL` and `CLAUDE_PLUGIN_OPTION_API_TOKEN` for its own calls. Its address wins over `LABBY_SERVER_URL`, and only its own token is used with it, never `LABBY_MCP_HTTP_TOKEN`.
- Use these only for a Labby you run yourself. Whoever runs the address you set gets your token.

## When an app starts `labby mcp`

`labby mcp` (the same as `labby serve --transport stdio`) also looks for a running Labby first, in the same order. If there is one, it only passes messages between your app and that Labby, for tools, resources and prompts. It keeps no servers, connections or sign-ins of its own. So an app that starts `labby mcp` uses the same Labby as everything else, and not a second one that slowly becomes different.

If you named an address, it never falls back to a Labby of its own. It does so only when it looked by itself and found none.

## Code Mode and other parts of Labby



### Run scripts in a small virtual machine

Code Mode runs each script in a process of its own. On Linux with KVM it can use a small virtual machine (Microsandbox) in place of that. Set at least the first three:

```env
LABBY_CODE_MODE_RUNNER_BACKEND=microsandbox
LABBY_CODE_MODE_MICROSANDBOX_EXE=/absolute/root-or-service-owned/path/to/msb
LABBY_CODE_MODE_MICROSANDBOX_IMAGE=debian@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
LABBY_CODE_MODE_MICROSANDBOX_MAX_RUNNERS=4
LABBY_CODE_MODE_MICROSANDBOX_HELPER_TIMEOUT_MS=5000
```

- `LABBY_CODE_MODE_RUNNER_BACKEND` is `process` (the default) or `microsandbox` (Linux only).
- `LABBY_CODE_MODE_MICROSANDBOX_EXE` is the full path of `msb`. It must belong to root or the service's user, and nobody else may be able to change it.
- `LABBY_CODE_MODE_MICROSANDBOX_IMAGE` is one fixed image, `name@sha256:<64 hex>`, that is already on the computer. Labby never downloads one (`--pull never`), and refuses addresses, user names, queries, and names with only a tag.
- `LABBY_CODE_MODE_MICROSANDBOX_MAX_RUNNERS` is how many of these machines run at once (default `4`, at most `16`), whatever the other limits for runners say.
- `LABBY_CODE_MODE_MICROSANDBOX_HELPER_TIMEOUT_MS` is how long one `msb` command may take (default `5000`, read at startup). On a busy computer, one that would have finished can be stopped and shown as `cleanup_timeout`. Raise it then. Labby notices later when a command really hangs.

`labby host service install` and `labby host service restart` check the image before they stop the running service. If you have an older setting with a name that can change, or a short form, Labby looks in the `labby` user's own store for the exact version. If it finds it for certain, it registers the full name, changes `.env` or the systemd file, reloads systemd if needed, and checks the result. If it can't be certain, it stops there and your Labby keeps running.

You need working KVM, and versions of `msb` and `libkrunfw` that fit together. See [Code Mode](../dev/CODE_MODE.md#microsandbox-runner-isolation-opt-in).

### Limits for Code Mode, Discover and Memory

| Variable | Default and use |
| --- | --- |
| `LABBY_CODE_MODE_POOL_SIZE` | How many runners wait for work: 2. |
| `LABBY_CODE_MODE_POOL_MAX_OVERFLOW` | How many more may run when there is a lot to do: 64, which is also the most. Lower it on a small computer. |
| `LABBY_CODE_MODE_PRIORITY_CLIENTS` | `vml`. Code Mode runs of clients whose name starts with one of these (comma-separated, any case) go before the others', and so do their calls to a server. Once such a client has called, an eighth of the runners and of that server's calls (at least one) stays free of the others. The name is what the client says of itself, with each request (MCP 2026-07-28) or in its session, so this only decides who goes first and gives nobody extra rights. Set it empty to turn it off. |
| `LABBY_DISCOVER_OFFLINE` | `1` or `true` keeps [Discover](../services/DISCOVER.md) from looking anything up on the web. |
| `LABBY_MEMORY_OFFLINE` | `1` or `true` keeps [Memory](../services/MEMORY.md) from fetching its language model. It then finds facts by their words alone. |
| `LABBY_MEMORY_MODEL_URL` | A fixed version on Hugging Face. Set the `http(s)` address of a mirror that has the same two files. |
| `LABBY_GW_UPSTREAM_MAX_IN_FLIGHT` | How many calls one server gets at once, from all scripts and apps together: 8 (1 to 128). The rest wait. |
| `LABBY_CODE_MODE_POOL_RECYCLE_AFTER` | A runner is replaced after 100 uses. |
| `LABBY_CODE_MODE_RUNNER_EXE` | The program that runs scripts: Labby itself. If you set another, give its full path and use one from exactly the same build, because the two only understand each other then. |
| `LABBY_CODE_MODE_GIT_EXE` | The `git` for workspaces: `/usr/bin/git` on Unix and `git.exe` on Windows. Give the full path if yours is elsewhere. |
| `LABBY_CODE_MODE_AUTO_ARTIFACT_THRESHOLD_BYTES` | Answers larger than 24 KiB are kept as artifacts where possible. 0 turns this off. |
| `LABBY_CODE_MODE_ARTIFACT_MAX_MIB` | The largest artifact: 8 MiB. |
| `LABBY_CODE_MODE_ARTIFACT_MAX_STORE_MIB` | The space for all kept artifacts: 4,096 MiB. With 0, Labby doesn't clean up by size. |
| `LABBY_CODE_MODE_ARTIFACT_RETENTION_RUNS` | How many runs are kept for each person: 200. With 0, Labby doesn't clean up by number. |
| `LABBY_CODE_MODE_MAX_CALLS_PER_RUN` | How many calls one run may make: 512, and at most 2,048. |
| `LABBY_CODE_MODE_CALLTOOL_RESULT_MAX_MIB` | The largest answer of one call: 8 MiB. |
| `LABBY_CODE_MODE_WIDGET_CALLBACKS` | Off. If you turn it on, widgets can call tools they know by name while Code Mode keeps those out of the list. |

On Linux with ext4, XFS, Btrfs or tmpfs, Labby notices when something else changes the folder with artifacts, and counts that before it saves the next one. If it misses a change, it counts everything again. With other file systems, or when Linux allows no more watches, it looks at the files each time.

Where `[code_mode]` has the same setting, the environment wins.

### Variables that no longer do anything

Labby ignores `LABBY_PHOENIX_OPENAI_BASE_URL`, `LABBY_PHOENIX_OPENAI_API_KEY` and `LABBY_AGENT_PROVIDER_PROTOCOL`. They were for an older chat panel and older agents.

[The generated list](../generated/env-reference.md) has every variable that counts today, which are required or secret, and examples. Keys for your servers have names of their own, such as `LABBY_GW_GITHUB_AUTH_HEADER`. The server's entry in `config.toml` holds only the name.

### `LABBY_AGENT_RUN`

This isn't a setting, so don't set it. Labby gives it to each agent it starts, to find what the agent left running when it stops. See [the agent host](../services/AGENT_HOST.md#availability). If an agent starts a program that should go on without it, unset the variable for that program.

### Access-store migration approval

When a new version of Labby changes the form of `access.db` (currently version 9, with the fingerprint `labby-access-v9-20260918`), it doesn't do so by itself. Labby refuses an older one until you approve the change in a small file. The file names a backup you made, the old and the new version, and your yes. Stop Labby and give the file to `labby state access migrate`:

```env
LABBY_ACCESS_MIGRATION_EVIDENCE=/run/labby/access-migration-v9.json
```

This is a complete example for a version 8 store:

```json
{
  "schema_version": "labby.access-migration-approval/v1",
  "operation_id": "access-v8-to-v9-2026-12-25",
  "source_version": 8,
  "target_version": 9,
  "target_fingerprint": "labby-access-v9-20260918",
  "checkpoint_path": "/absolute/path/to/access.checkpoint.db",
  "checkpoint_sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "activate": true
}
```

Every key in it is required, and Labby refuses one it doesn't know:

| Key | Value |
| --- | --- |
| `schema_version` | The form of this file, always `labby.access-migration-approval/v1`. It isn't the version of the store. |
| `operation_id` | A name you choose, at most 96 bytes and not blank. Keep it the same if you try an interrupted change again. |
| `source_version` | The version of your store, as `PRAGMA user_version` shows it. Use `8` for both known forms of version 8. |
| `target_version` | The version this Labby needs, currently `9`. |
| `target_fingerprint` | The fingerprint of that version, currently `labby-access-v9-20260918`. |
| `checkpoint_path` | Where your backup is. It must be another file than the store. A path that isn't full starts in the folder where you run the command. |
| `checkpoint_sha256` | The SHA-256 of the backup, as 64 lowercase characters. |
| `activate` | `true`. This is your yes. |

You can leave out one more key, `source_sha256`. It is there for older files, and must be the same as `checkpoint_sha256`.

Make the backup while Labby is stopped, as one SQLite file (`VACUUM INTO` or the online backup API). Its SHA-256 must be the one in the file. Labby compares it with the store by content, table by table, so the two files don't have to be the same byte for byte.

**First try the change on a copy and keep the results**, as [the guide](../access-control/MIGRATION.md) describes. If the file is missing, old, doesn't fit, or was used before, Labby changes nothing and the part that knows people and permissions stays off. `labby state access migrate` holds a lock so that nothing else touches the installation. It doesn't make anyone the owner and hands out no keys.

## For `labby setup --provision`

To join the computer to your Tailscale network during setup:

```env
TS_AUTHKEY=tskey-auth-...
```

Setup then runs `tailscale up --auth-key=file:/run/labby-ts-authkey`. The key is in a file that only root can read, and is removed right after. Without the variable, setup installs Tailscale and doesn't join. `--skip-deps` skips both.

To also install the Android SDK and `adb`, for the claude-in-mobile MCP server:

```env
LABBY_ENABLE_ANDROID_SDK=1
```

`install_android_sdk = true` under `[setup]` in `config.toml` does the same. One of them is enough.
