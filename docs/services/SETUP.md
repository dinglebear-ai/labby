---
title: "Set up Labby"
created: "2026-08-18"
updated: "2027-01-02"
---

# Set up Labby

`labby setup` gets Labby going: it asks a few questions, makes the keys, saves the settings and connects your apps. Later it also checks and repairs a setup. The same things can be done in the web page and by an agent, through the `setup` service.

New here? Run this and answer the questions:

```bash
labby setup
```

It offers 3 choices:

- connect ChatGPT to sandboxes on this computer
- connect this computer to a Labby you already have
- run Labby on this computer as a service

The [action catalog](../generated/action-catalog.md) has the exact list of what the service can do.

## Connect ChatGPT to local sandboxes

A sandbox is a small closed-off machine where an agent can run code without touching your files. This sets one up on your computer and lets ChatGPT use it.

Run `npx -y @dinglebear/labby setup` and choose **Connect ChatGPT to local sandboxes**, or go there directly with `labby setup --chatgpt`.

**1. Setup checks what you need:** Node.js 22 or newer, npx, Tailscale, and a computer that can run virtual machines. If something is missing, it offers to install it:

- On a Mac, Node and the Tailscale app through Homebrew, if you have that.
- On Linux, Node through mise, if you have that, and Tailscale through its official installer with sudo.
- Otherwise it prints the download link.

You may have to approve something, sign in or open a new terminal. Then run setup again. `--skip-deps` turns the offers off. To start with `npx`, you need Node and npm already.

**2. It looks at your Tailscale address.** ChatGPT will reach your computer there, through Tailscale Funnel, at HTTPS port **443**. Nothing is public yet. That port is at Tailscale: Labby doesn't need port 443 on your computer, and doesn't run as root.

If something else already uses that address, setup leaves it alone and stops. Use another Tailscale machine or address, or try `--port 8443` or `--port 10000`. Tailscale allows both, but ChatGPT couldn't find 8443 when we tried it, and we haven't tried 10000.

**3. You make a sign-in at Google.** Setup prints the callback, the address that Google sends people back to, and tries to open Google Cloud. `--no-browser` keeps it from opening. There:

1. Fill in Branding and Audience. Add your Google account as a test user if Google asks for it.
2. Make a client of the type **Web application**.
3. Paste the exact callback into **Authorized redirect URIs**.
4. Paste the client's ID and secret into setup when it asks.

**4. Start it.** Accept **Start the proxy now**, or run:

```bash
npx -y @dinglebear/labby proxy
```

Keep the terminal open. In ChatGPT's Developer mode, add an app with OAuth and the MCP address that setup printed, then sign in with Google. Ask it to run `runtime_check` before it makes a sandbox.

**What is saved.** The sign-in settings and the keys that protect them are in `LABBY_HOME`, normally `~/.labby`. No service is installed. Setup adds `microsandbox-mcp@0.7.6` to `.mcp.json` and keeps your other servers, and your own Microsandbox entry if you changed it. Keep npm's optional dependencies on, because the sandbox program comes that way. A Mac uses its built-in virtual machines. Linux needs a working `/dev/kvm`. If your processor can't run virtual machines, Labby can't change that.

**Look first.** `labby setup --chatgpt --dry-run` installs, opens, saves and publishes nothing. Use it before you make the client at Google, to see the callback. Tailscale has to be installed and signed in for that. It names the keys that are missing but never shows them, and it doesn't tell you whether the sign-in will work.

## Google OAuth and ChatGPT web

ChatGPT on the web needs 2 things: a Labby with OAuth sign-in, and a public HTTPS address for it. A Labby with only a token works for local apps and the command line, but not for ChatGPT on the web.

### Make the sign-in at Google

Decide on Labby's public address first. If that is `https://labby.example.com`, then the callback is exactly:

```text
https://labby.example.com/auth/google/callback
```

1. Open your project in Google Auth Platform. On the Branding page, fill in the app's name and contact details.
2. Under Audience, choose who may sign in. If the app is External and still in testing, add each Google account as a test user.
3. Under Clients, make an OAuth 2.0 client of the type **Web application**.
4. Add the callback above to **Authorized redirect URIs**. It has to match exactly: no wildcard, other path, query or `/` at the end.
5. Copy the Client ID and Client secret. **Treat the secret as a password.** Don't put it in `config.toml`, in a command or in a document.
6. Keep the scopes that Labby expects, which are the defaults: `openid`, `email` and `profile`.
7. Run Labby's setup and choose Google. It prints the callback before it asks for the ID and secret.

### Run setup

With questions:

```bash
labby setup
# workflow: Install a managed Labby gateway
# authentication: OAuth + bearer break-glass
# OAuth provider: Google
# public URL: https://labby.example.com
```

Without questions, with the secrets in environment variables so that they aren't in the command:

```bash
export LABBY_GOOGLE_CLIENT_ID='...apps.googleusercontent.com'
export LABBY_GOOGLE_CLIENT_SECRET='...'
export LABBY_AUTH_ADMIN_EMAIL='you@example.com'

labby setup \
  --role server \
  --auth both \
  --oauth google \
  --public-url https://labby.example.com \
  --yes
```

The admin email has to be the verified Google account that should be Labby's first admin. Labby makes the other keys itself. Google's tokens stay on your server.

`--role server` alone only saves the sign-in settings. It installs and starts nothing. Add `--deployment native` to run Labby as a service. The installer does that for you when you choose a server.

### Check it, then add it to ChatGPT

```bash
curl -fsS https://labby.example.com/.well-known/oauth-authorization-server
curl -fsS https://labby.example.com/.well-known/oauth-protected-resource
curl -i https://labby.example.com/mcp
```

The first 2 should answer with JSON. The last one should refuse you and say where to sign in.

If a reverse proxy, a program that passes requests on, stands in front of Labby, it has to let these through: the addresses above, and `POST /register`, `/authorize`, `/token` and `/mcp`. If a firewall blocks `/register`, ChatGPT finds Labby but can't sign in. [OAuth](../runtime/OAUTH.md) says how to find out.

In ChatGPT on the web, make a custom MCP app in the developer or app settings of your workspace. Use `https://labby.example.com/mcp` as its address, choose OAuth, scan the tools and sign in with Google. The names in ChatGPT depend on your plan and may change.

### Connect Codex and other local apps

On a Mac or Linux, setup can connect apps such as Codex through `labby mcp`. They then use the sign-in you already have, and need none of their own. To do that later:

```bash
labby setup clients connect --clients codex
```

- This needs a connection that setup has saved in the same `LABBY_HOME` as the sign-in. `auth login` alone isn't enough. Without a saved connection, name the server with `--server`, as [this guide](../design/REMOTE_GATEWAY_TARGET.md#share-the-cli-sign-in-with-a-local-mcp-client) shows.
- It writes to the folders in `CODEX_HOME` and `CLAUDE_CONFIG_DIR`, if you have set them.
- Your sign-in stays with Labby. It is renewed by itself, and signing out ends it for the app too.
- With `--connection oauth`, the app connects by HTTP and has a sign-in of its own.

## macOS server and automatic updates

On a Mac with an Apple chip, one background service can run Labby and keep it up to date. Automatic updates are off unless you ask for them. Install the `labby` program first, then run this from a copy of the repository that you trust:

```bash
LABBY_SERVICE_AUTO_UPDATE=1 bash scripts/install-macos-service.sh install
bash scripts/install-macos-service.sh status
```

You don't need GitHub's `gh` for it, see [Release verification](#release-verification). Your settings and data stay in `LABBY_HOME` (`~/.labby` by default). If you had the separate update job, `net.labby.auto-update`, it is removed once the server works. If the new service doesn't start, the old one is put back.

**How updates work**

- The server looks for a new version 60 seconds after it starts, and then every 24 hours. If that fails, Labby keeps running and looks again next time.
- Only a newer, finished version that passes its check is installed. That may take up to 15 minutes.
- Labby then takes no new connections, gives running requests up to 30 seconds and starts again. Apps with a long connection have to connect again.
- Only the program on this Mac is updated.
- If an update was interrupted, the next one first puts things right, offline. A dry run only tells you that this is needed.
- If you stop the server during an update, the update stops too.

**If install or restart fails**

- Both succeed only when this very service answers on `/health`. If another program uses the address, for example a Labby that you started by hand, the command says so. Stop that program or set `LABBY_SERVICE_PORT`.
- `LABBY_SERVICE_HOST` takes an IPv6 address such as `::1`, with or without brackets. With `0.0.0.0` or `::`, the check uses this computer's own address.
- When a write fails, for example because the disk is full, or the new program doesn't run, you keep the version you had and its backup.
- When you stop the installer with Ctrl-C, it cleans up first. When it was killed or the power went out, the next run takes over: at once if the old installer is gone, or after 10 minutes if its lock names nobody.
- If it says that another install is running and none is, remove the lock folder that the message names.

Messages are in `~/.labby/serve.log` and `~/.labby/serve.error.log`, or in `LABBY_STATE_DIR` if you set it. The version before is kept in `<install-dir>/.labby-install/`.

To turn updates off and keep the server:

```bash
LABBY_SERVICE_AUTO_UPDATE=0 bash scripts/install-macos-service.sh install
```

If you start `labby serve --auto-update` another way, use something that starts it again after it ends normally. It doesn't work for `labby mcp`.

If you only use the command line, `labby host update auto enable` makes a separate daily update job, and `labby host update auto disable` removes it. macOS may still list an old job under Login Items. What really starts is what has a service file.

## Safety model

Looking never needs a confirmation: `check`, `help`, `schema` and `schema.get` change nothing. Whether an action needs an admin and whether it can't be undone are 2 separate things, and each action says both.

What may change this computer is also limited by Labby's rules for local actions. Code for the command line, MCP or the web page has to go through the shared setup code and must not copy it.

`labby setup check` looks at the following, and `labby setup repair` looks and makes what is missing. A **blocking** finding means that Labby wouldn't work.

### Config validation

- **`lab_home`** (blocking): the folder for settings and data is missing, isn't a folder, or is in a place that `labby serve` refuses. Repair makes a missing folder, but not in a refused place. See [Files and precedence](../runtime/CONFIG.md#files-and-which-value-wins).
- **`config`** (blocking): reads `config.toml` the way `labby serve` does and finds what would stop Labby or turn a part of it off. That covers the gateway's servers, Loadouts and protected routes, the `[openapi]` specs, sign-in settings from `config.toml` and `.env`, `[artifacts.private_hosts]`, `[[artifacts.sources]]` and what the Skill Library imports from.

The `config` check opens no connections, and uses a temporary folder and never `LABBY_HOME` for its trials. Each problem is one line:

- `fatal [<code>]: <error chain>`: Labby won't start.
- `degraded [<code>]: <error chain>`: Labby starts without Artifacts, or without the named `[[artifacts.sources]]` entry, for example because its `pinned_addresses` aren't allowed for its host.

`doctor system.checks` shows the same as `capability:<code>`, or as `capability:startup_config` when all is well. See [Doctor](./DOCTOR.md#configuration-codes).

### Secrets file permissions

`.env` holds your passwords and keys, so only you should be able to read it. Repair makes a missing one that way (mode `0600`).

On Mac and Linux, the **`env_file`** check warns when others can read an existing `.env`, and gives its mode. The exit status doesn't change, and repair doesn't change the file. Fix it with `chmod 600`. `labby serve` also fixes it, and its backups, each time it starts. `doctor system.checks` shows this as `config:installation-root/.env:permissions`.

Commands that need `.env` stop with status 2 when they can't read it, and name its path. One cause is a container that made a folder in its place.

### Startup files

**`state_files`** checks the files Labby keeps its state in, with the `state:<file>` findings of `doctor system.checks`. It blocks when `labby serve` wouldn't start or never become ready, and only warns when one feature would be off.

### Access-store projection

**`access_store`** checks the database of accounts and roles, `access.db`. It reads the same as `doctor access.check`:

- `ready`: fine.
- `missing` or `uninitialized`: a warning while access control is off. Set up the first owner before you turn it on.
- `migration_required`: a warning. The database is fine but of an older version. The message names `labby state access migrate` and both versions. You don't need to set up an owner again.
- `insecure`, `corrupt`, `newer_schema`, `locked`, `read_only` or `unavailable`: blocking.

**Repair never touches this database**: it doesn't make, update, fix or change permissions of `access.db` or the files beside it. Otherwise it could silently change who may do what. Use the [access guide](./ACCESS.md) for that.

The files that prove who the first owner is are checked closely:

- Each may be 1 MiB at most. Before reading one, Labby checks who owns it, that it is a normal file, and that no other name links to it.
- New folders for them are private.
- On Windows, a file gets its owner-only protection before anything is written, and never replaces an existing one. Labby refuses junctions, alternate data streams, swapped files or folders, and files that inherit access or give it to others. A folder above them may inherit rules, but only you, Windows SYSTEM or local Administrators may own it, write to it, delete in it or change its permissions. Labby refuses an unsafe folder and doesn't change it.
- On Windows, before Labby deletes such a file it compares its content and the identity of the file and its folder, and deletes exactly that file.
- On Windows, files are written out fully before they appear. Windows gives no guarantee, as Linux and Mac do, that the folder's own entry has reached the disk.

## Main action families

| For | Actions |
| --- | --- |
| Setting up and repairing | `bootstrap`, `check`, `repair`, `finalize` |
| Settings that aren't applied yet | `draft.get`, `draft.set`, `draft.commit`, `draft.discard` |
| Settings | `settings.state`, `settings.schema`, `settings.env_schema`, `settings.update`, `settings.env.update`, `settings.config.update` |
| Restarting after a change | `settings.restart.state`, `settings.restart`, `settings.restart.confirm` ([how it works](../design/SETTINGS_RESTART.md)) |
| Sharing one server | `proxy.configure` |
| How setup stands | `state` |

`settings.schema` gives an app all it needs to draw a settings page. Each setting has:

- the words to show: `label`, `description`, `for_example`, and `effect`, which says what a change does to people and apps
- its `group`, whether it is `advanced`, its `default` and the `related` setting
- `unit`, `step` and `presets` for numbers
- `options`, which are the only values for an `enum` and suggestions for a `text`

`groups` lists the groups in the order to show them. When one field's key is the `env_override` of another, both are the same setting. An app can show only the other one, and Labby writes to the file that has the value. The words are in `crates/labby/src/dispatch/setup/settings/explanations.rs`, and a test fails when a setting has none.

Setup doesn't manage Claude Code plugins anymore. The Claude plugin only connects to Labby and doesn't change the server. Problems with settings show in `doctor capabilities.status`, in Doctor and as a warning to admins in the web page.

### First-use checks

`readiness.state` tells the signed-in owner whether Labby really works. There are 5 checks: `gateway_authenticated`, `agent_provider`, `agent_run`, `selected_clients` and `mcp_tool_call`. Each counts for the settings it was done with, so a change that matters asks for a new check. You can leave `selected_clients` for later when you chose no app.

To pass `mcp_tool_call`, open a server in Gateway, go to its **Catalog** tab and use **Verify a tool call**. It uses 2 HTTP actions, for admins only:

1. `mcp.verification.tools` lists the tools of one server that say they only read and change nothing, and that take simple input. You send the server's name and the address you looked at. Each tool comes with a fingerprint of its description, input, labels and version.
2. `mcp.verification.call` runs the one tool you approved, with that fingerprint. Labby first checks again that the address, the tool, your rights and the list are the same, and stops if something changes during the call.

A call may take 10 seconds, with 8 KiB of input and 16 KiB of output at most. Only a finished call without an error counts. You see the tool's name and the size of its answer, and the answer itself is neither shown nor kept. **What a server says about its own tools is only a hint**, so you approve the tool, its input and where it goes.

## CLI

`labby setup --help` and the [list of all commands](../generated/cli-help.md) have every option.

### Run a server

- `labby setup` with no options asks you. If you choose to run Labby here, it is installed as a service.
- `--role server` without `--deployment` only saves settings. Add `--deployment native` for the service.
- It uses `127.0.0.1:8765`, which only this computer can reach. In a new setup it picks a free port when that one is taken, saves it and tells you. A port you chose, or one saved before, stays.
- `--role server --advanced` asks for the address and port too, and suggests the saved ones. With `--deployment native` on Linux it suggests the defaults, because a normal user can't read the service's files. An address that is neither an IP address nor a host name is refused before anything is saved.
- Run setup as your normal user. On Linux it asks for more rights only for the service.

### Choose how people sign in

| Option | What opens Labby |
| --- | --- |
| `--auth bearer` | A token that Labby makes |
| `--auth oauth` | An OAuth sign-in |
| `--auth both` | An OAuth sign-in, and a token for emergencies |

For OAuth, pick one: `--oauth google` or `--oauth authelia`. It needs the ID and secret from there, the email of the first admin and a public address. If you give `--oauth` without `--auth`, you get `both`, as in older versions.

**Changing the sign-in clears all settings of the ones you no longer use**, not only their passwords. That goes for Google, Authelia, Linear and OpenID Connect (`oidc`), so you can also move away from one that setup can't set up. A cleared setting stays in `.env` without a value, and wins over one in `config.toml`. Setup keeps the settings of the sign-in you chose, `LABBY_PUBLIC_URL`, and those of other features, and a setting that `config.toml` names, for example in a server with `client_secret_env = "LABBY_GOOGLE_CLIENT_SECRET"`.

**The old values stay in a backup** beside `.env`, named `.env.bak.*`. Only you can read it, and Labby keeps the 10 newest. Delete them if the old passwords must not stay on this computer. `--dry-run` shows what you chose and clears nothing.

`--public-url` has to be a full `https://` or `http://` address. OAuth needs HTTPS, except for an address on this computer. Setup checks this before it writes anything. If a saved address isn't right, it names the setting and the file.

### The first owner

In a new setup with only a token, the token becomes the first owner, with or without `--deployment`. A Labby that is already running sees that after a restart. An owner you already have stays, and setup stops when the access database is blocked. With OAuth, the first owner is the person who signs in.

Setup with only a token stops when `LABBY_AUTH_MODE=oauth` is set where you run it. **It can't see a value that only the service or container has. Don't run it on such a server**, or the token becomes the owner in place of the person who signs in.

### Sign in to the web page with a token

Your browser sends the token once and gets a session cookie. It doesn't keep the token, and restarting Labby ends the session. Sign out before you switch to another way of signing in.

This works only over HTTPS or a direct loopback connection, which means from the same computer. Over plain HTTP from another computer, or through a proxy that doesn't handle HTTPS, the page shows no field for the token, and Labby answers `forbidden`. If a proxy handles HTTPS for Labby, set `LABBY_PUBLIC_URL=https://labby.example.com` to allow it. Apps and commands that send the token themselves aren't affected.

When setup opens your browser, the link signs you in without the token. It works once, for 60 seconds, also in a tab that already shows the sign-in page. The page takes the secret out of the address bar before it uses it. If the link is refused, run setup again for a new one. A tab that is already signed in stays as it is.

### Connect this computer to another Labby

- Setup saves the address, and signs in with OAuth in the browser or with a token. It saves only after the sign-in has worked, so a failed try changes nothing.
- OAuth needs a browser, so `--no-browser` with it is refused. With a token you don't need one.
- `--server-url` takes an https address. Plain http works only for a Labby on this computer, such as `http://127.0.0.1:8765`, and then uses the token.

**One `.env` holds the token of one server.** Setup takes the token from your environment or asks for it. It uses the saved one only for the server it was saved for. It won't replace a local server's token, and won't set up a server in a file that connects to another Labby. `labby serve` doesn't save a new token there either. Use a separate `LABBY_HOME` for each. Installing the service is different: it moves this computer's connection to the new server.

### Examples

```bash
# What would a server with only a token look like? Changes nothing.
labby setup --role server --deployment native --auth bearer --oauth none --yes --dry-run

# The same with Google. Its ID and secret stay in environment variables.
labby setup --role server --auth oauth --oauth google --public-url https://labby.example.com --yes --dry-run

# Authelia, and a token for emergencies.
labby setup --role server --auth both --oauth authelia --public-url https://labby.example.com --yes --dry-run

# Connect this computer to a Labby with OAuth.
labby setup --role client --server-url https://labby.example.com --oauth google --yes

# Connect to a Labby on this computer. LABBY_MCP_HTTP_TOKEN holds its token.
labby setup --role client --server-url http://127.0.0.1:8765 --oauth none --yes

# Look at how setup stands, without starting it.
labby setup state --json
```

### Setup from the installer

The installer starts the same setup once the program is in place. To run it without questions, set `LABBY_SETUP_ROLE`. These help too: `LABBY_SETUP_DEPLOYMENT`, `LABBY_SETUP_HOST`, `LABBY_SETUP_PORT`, `LABBY_SETUP_SERVER_URL`, `LABBY_SETUP_PUBLIC_URL`, `LABBY_SETUP_AUTH`, `LABBY_SETUP_OAUTH` and `LABBY_SETUP_NO_BROWSER`. Give secrets in their normal environment variables and never in the command.

Set `LABBY_INSTALL_NO_SETUP=1` to install only the program. Updates do that by themselves. Releases up to `v1.13.3` are too old for this page and don't know `labby setup --role ...`.

### Edits on the Settings pages

When you change something on the Core, Surfaces, Features, Authentication or Advanced page and open another page before saving, your edit stays and is marked **Unsaved changes** when you come back. If the setting changed on the server in the meantime, its new value shows beside your edit.

Edits are kept only in that browser tab. **Closing or reloading it loses them**, and the browser warns you only while the page with the edits is open. A password you typed isn't kept when you leave the page.

### What is gone

- `labby setup wizard`, `--mode`, `--smoke` and the `/setup` page. Use `labby setup`, `labby setup state --json` and the Settings pages. `--no-setup` and `LABBY_SKIP_SETUP=1` still skip setup.
- The old desktop app, `--desktop` and the `/auth/desktop/*` addresses. `--no-desktop` is still accepted and does nothing. An old copy can't sign in anymore, so delete it:
  - Linux: `~/.local/bin/labby-desktop`, `~/.local/share/applications/labby.desktop` and `~/.config/tv.tootie.labby.desktop`
  - Mac: `~/Applications/Labby.app` and `~/Library/Application Support/tv.tootie.labby.desktop`

### Release verification

Before it installs a release, Labby checks where it was built and that the download is whole. The installer, `labby host update` and both kinds of automatic update on a Mac do this the same way:

- **You don't have to install `gh`**, GitHub's command line tool. The installer uses yours if it is 2.102.0 or newer. If not, as with the `gh 2.46.0` that comes with Ubuntu 26.04, it downloads 2.102.0, checks its SHA-256 and runs it from a private temporary folder. On a Mac this also uses `unzip`, which is part of the system.
- **You don't need a GitHub account** for a release with an `<archive>.sigstore.jsonl` file.
- **An older release without that file needs a GitHub sign-in.** Without one, the installer stops before the download and keeps the version you have. Automatic updates don't see the `GH_TOKEN` of your terminal, so run `gh auth login` as the user that runs them.

## Related docs

- [Settings](../runtime/CONFIG.md)
- [Environment variables](../runtime/ENV.md)
- [Labby on its own server](../runtime/HOST_GATEWAY.md)
- [Plugins](../PLUGINS.md)
- [How services are made](../dev/SERVICES.md)
