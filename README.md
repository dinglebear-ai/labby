<!-- Absolute raw URL, not relative: unraid/ca/labby.xml points Community Applications at this file's raw URL, and CA renders the markdown outside any repo context where a relative path would 404. Markdown image syntax, not <img>: the fleet repository contract's readme_lead() skips lines starting with '![' when locating the lead paragraph, but not raw HTML tags. Keep this comment on ONE line for the same reason -- only a comment's first line is skipped. -->
![Labby](https://raw.githubusercontent.com/dinglebear-ai/labby/main/docs/assets/brand/labby-banner.png)

# Labby

Discover and run MCP tools, use skills and share files from one gateway with Claude and Codex chats.

In short, Labby is one place on your own server for what your AI agents use. Connect your MCP servers once, and Claude, Codex and ChatGPT can all use them. You can chat with Claude and Codex in its web page too.

An **MCP server** is a program that gives an AI app new tools, such as reading your mail or restarting a container. Without Labby, you set up every server again in every app. With Labby, each app connects to Labby, and you decide there what it may use.

## Contents

- [What Labby does](#what-labby-does)
- [Quick start](#quick-start)
- [Everyday use](#everyday-use)
- [Ways to use Labby](#ways-to-use-labby)
- [Settings](#settings)
- [Full lists](#full-lists)
- [How it is built](#how-it-is-built)
- [Work on Labby](#work-on-labby)
- [All the docs](#all-the-docs)

## What Labby does

- **Connects your MCP servers.** They can run on the same machine or elsewhere on the web. You see the tools, files and prompts each one offers, and choose which of them your agents get.
- **Keeps the door locked.** People and apps sign in with OAuth, the "Sign in with Google" kind of sign-in, or with a token, a long password for programs. You can also give a group of tools an address of its own.
- **Saves room in the chat with Code Mode.** An agent gets 1 tool, `codemode`, in place of hundreds. It searches for what it needs and writes a small script that uses it. You can save scripts you like as **snippets**.
- **Shares one server on its own.** `labby proxy /path/to/dist.js` puts a single local MCP server on your Tailscale network or on this computer only.
- **Chats with Claude and Codex** in the web page, through the [agent host](./docs/services/AGENT_HOST.md).
- **Keeps files and skills** in [Stash](./docs/services/STASH.md) (on Linux) and the [skill library](./docs/services/SKILLS.md), and [finds new ones](./docs/services/DISCOVER.md) in public lists.
- **Checks itself.** `labby doctor` tells you what is wrong and what to do, and `labby logs` shows what happened.
- **Sets up its own server.** One command prepares an Ubuntu machine just for Labby.

## Quick start

### Install Labby

Download the installer, then run it:

```bash
curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fSLo labby-install.sh \
  https://raw.githubusercontent.com/dinglebear-ai/labby/2441e48a29bcaa09c66bc62ad5e5c86620a81870/scripts/install.sh
sh labby-install.sh
```

It installs the `labby` program, then starts `labby setup`, which asks whether this computer should run Labby or connect to a Labby you already have.

**You need** Linux or a Mac, with `curl`, `tar`, and `sha256sum` or `shasum`. On a Mac it also uses `unzip`, which is part of the system. On Linux you need glibc 2.39 or newer, which Ubuntu 24.04 and Debian 13 have. On an older system, [build from source](#build-from-source). There is no download for Windows yet.

**What setup does for a server on this computer:**

1. It starts Labby as a service, so it keeps running, and lets only this computer reach it.
2. It makes the keys it needs and keeps them in a protected file.
3. It opens your browser already signed in.

Then go to Settings, connect the apps you use, add an MCP server and try one of its tools. If something that Labby needs fails, it says so and you can pick up where you stopped. Installing alone doesn't mean that everything works, so do try a tool. You don't have to edit any files.

#### How the installer checks the download

- The address above names one exact, reviewed version of the installer, so nobody can change it later without changing the address. You still trust GitHub to deliver it.
- The installer checks where each Labby release was built and that the download is whole. For that it uses GitHub's command line tool, `gh`, 2.102.0 or newer. If you don't have it, the installer fetches version 2.102.0 into a private temporary folder, checks it against a checksum built into the script, and leaves your own programs and PATH alone.
- You don't need a GitHub account for a release that comes with an `<archive>.sigstore.jsonl` file. Older releases need you to sign in to `gh` first. Without that, the installer stops before it downloads them.

[Release verification](docs/services/SETUP.md#release-verification) has the details.

#### Install without questions, or only the program

- **Without questions:** set `LABBY_SETUP_ROLE=server` or `client`, and the `LABBY_SETUP_*` options that go with it. The [setup guide](./docs/services/SETUP.md) has examples.
- **Only the program:** set `LABBY_INSTALL_NO_SETUP=1`. Updates with `labby host update` never run the first setup either.
- **Another folder, version or repository:** set `LABBY_INSTALL_DIR`, `LABBY_INSTALL_VERSION` or `LABBY_INSTALL_REPO`.
- **Build it when there is no download that runs here:** set `LABBY_ALLOW_SOURCE_FALLBACK=1`. This is off unless you ask for it. If you also set `LABBY_INSTALL_VERSION`, exactly that version is built.

#### Go back to the version before

```bash
LABBY_INSTALL_ROLLBACK=1 sh ./labby-install.sh
```

This works offline, because the installer keeps the version before in `<install-dir>/.labby-install/`. It switches only the program. Your settings, keys and data stay as they are, and **data that a newer version has changed isn't changed back**. When the version it kept is the one you already have, it stops and says so. `<install-dir>/.labby-install/receipt` says what is installed.

#### If an install is interrupted

- **You stopped it** with Ctrl-C, or closed the terminal: it removes its own temporary files first.
- **It was killed, or the power went out:** the next run puts everything back as it was before the install. If it can't, it stops and keeps its notes in `.labby-install/`.
- **A check or a write failed:** you keep the version you had, and its backup. Each new program first has to start and give the right version number.
- **It says that another install is running, and none is:** remove the lock folder that the message names. A lock whose owner is gone is taken over at once, and one without an owner after 10 minutes.

To test a release you have already downloaded, set `LABBY_INSTALL_LOCAL_BINARY` to its path and `LABBY_INSTALL_LOCAL_SHA256` to its checksum in lowercase. The installer then uses no network.

#### Let an agent help you install

The `install-labby` skill helps an agent guide you through the install, a more advanced setup or a repair. You don't need it. To add it:

```bash
npx skills add https://github.com/dinglebear-ai/labby --skill install-labby
```

Then ask for it in your agent:

```text
$install-labby
```

The skill uses the same setup commands and the same checks as you would. Labby itself writes your keys and settings, not the skill. See [the skill](./skills/install-labby/SKILL.md) and [why it works this way](./docs/adr/0001-install-labby-first-class-install-orchestrator.md).

#### Install through APM

The [Agent Package Manager](https://microsoft.github.io/apm/) gives your team the skills and the connection to Labby in one step:

```bash
apm install -g dinglebear-ai/labby
```

That deploys `install-labby`, `using-labby`, `using-codemode`, `using-snippets`, `making-pages`, and `implement-in-microsandbox` into `~/.claude/skills` and `~/.agents/skills`. It also connects Claude Code and Codex to the `labby` MCP server (`npx -y @dinglebear/labby mcp`). `apm outdated -g` tells you about new versions, and `apm.yml` in this repository is the list of what is in it.

APM doesn't install the `labby` program or set up a server. Use the installer above and `labby setup` for that.

#### Check the installer yourself

You can check the installer before you run it. You need `gh` 2.102.0 or newer, because older ones can't check the signer properly. Pick a release that has `labby-install.sh` among its files. Older releases may not match this page.

```bash
version=vX.Y.Z
base="https://github.com/dinglebear-ai/labby/releases/download/$version"
curl -fSLO "$base/labby-install.sh"
curl -fSLO "$base/labby-install.sh.sha256"
# Older releases don't have this file, and need a GitHub sign-in to check.
curl -fSLO "$base/labby-install.sh.sigstore.jsonl"
gh attestation verify labby-install.sh \
  --bundle labby-install.sh.sigstore.jsonl \
  --repo dinglebear-ai/labby \
  --signer-workflow dinglebear-ai/labby/.github/workflows/release.yml \
  --source-ref "refs/tags/$version" \
  --deny-self-hosted-runners
shasum -a 256 -c labby-install.sh.sha256
LABBY_INSTALL_VERSION="$version" sh ./labby-install.sh
```

With the `.sigstore.jsonl` file you don't need to sign in to GitHub. Without it, run `gh auth login` first or set `GH_TOKEN`.

#### Run it with npx

If your app starts MCP servers with npm, use:

```bash
npx -y @dinglebear/labby mcp
```

**This checks less than the installer does.** It compares the download with the `.sha256` file (or the `SHA256SUMS` list) next to it, but doesn't check where it was built. Use `labby-install.sh` when that matters to you.

If another program starts and stops Labby for you, let it run an installed `labby` and not `npx`. `npx` doesn't pass on the `TERM` signal, the usual way to ask a program to stop. The `labby` launcher itself passes on `TERM`, `INT`, `HUP` and `QUIT`, waits for Labby to close, and ends the same way. If it is stopped while it still downloads, it cleans up and keeps the program you had.

### Connect ChatGPT

ChatGPT on the web needs a Labby that it can reach from the internet, at an HTTPS address, with OAuth sign-in. Set that address as `LABBY_PUBLIC_URL`. A Labby with only a token works for local apps and the command line, but not for ChatGPT on the web. [The setup guide](docs/services/SETUP.md#google-oauth-and-chatgpt-web) goes through it step by step.

**Signing in to the web page with a token** works only over HTTPS or a direct loopback connection, which means from the same computer. If another program in front of Labby handles HTTPS for it, set `LABBY_PUBLIC_URL=https://...` to allow it.

### Automatic updates on macOS

Automatic updates are off until you turn them on. They need a Mac with an Apple chip.

If Labby runs as a service on your Mac, run this from a copy of this repository:

```bash
LABBY_SERVICE_AUTO_UPDATE=1 bash scripts/install-macos-service.sh install
```

The service then looks for a new version every day. The [Mac setup guide](docs/services/SETUP.md#macos-server-and-automatic-updates) says more.

If you only use the `labby` command:

```bash
labby host update auto enable
labby host update auto status
labby host update auto disable
```

Both ways install only a newer, finished release, and check it as the installer does. To see what would happen without installing anything, run `labby host update --automatic --dry-run`.

### Build from source

You need:

- Rust 1.99.1 or newer. Labby's own checks use exactly 1.99.1.
- `just`, which runs this repository's commands
- Node.js 22.x and `pnpm 9.15.9`, to build the web page. [.mise.toml](./.mise.toml) and [apps/web/package.json](./apps/web/package.json) name the versions.
- `cargo-nextest`, to run the tests
- `openssl`, only to make a token by hand

```bash
git clone git@github.com:dinglebear-ai/labby.git
cd labby
just install
labby serve --host 127.0.0.1 --port 8765
```

`just install` builds the web page, puts it inside the program and installs that as `~/.local/bin/labby`. You need Node.js and pnpm only to build.

**Keep it running on a Mac:**

```bash
just macos-service-install
just macos-service-status
```

Labby then listens on `127.0.0.1:8765`, and starts again after you log in or if it stops. Settings and logs are in `LABBY_HOME`, which is `~/.labby` unless you change it. Run `just macos-service-restart` after you change the service's settings, and `just macos-service-uninstall` to remove it. This works well behind Tailscale Serve or Funnel.

`just service-install`, `just service-status`, `just service-restart` and `just service-uninstall` do the same on Linux and on a Mac.

If you set `LABBY_SERVICE_BIN`, `LABBY_STATE_DIR` or `LABBY_HOME`, give full paths. Anything else is refused before it changes your service.

### First run

The installer's setup already does this for you. If you built Labby or installed only the program, run:

```bash
labby setup --role server --config-only
labby serve
```

Then open `http://127.0.0.1:8765/` and sign in with the token.

The first command makes the token and the owner of this Labby, and installs no service. The token is `LABBY_MCP_HTTP_TOKEN` in `~/.labby/.env`, a file that only you can read. Labby tells you where the token is but doesn't print it.

If you skip the first command, `labby serve` still makes a token (64 random characters) and sets `LABBY_AUTH_MODE=bearer`, which means that a token opens the door. But without an owner you can't add a server: you get `access_setup_required`. Stop Labby, run the first command and start it again.

`labby serve` makes a token only when there is none yet and `LABBY_AUTH_MODE` isn't `oauth`. If the token can't be saved, or this computer is set up to use another Labby (`LABBY_SERVER_URL`), it stops and says what to do. It never runs without a lock on the door.

For a guided setup that also keeps Labby running, use `labby setup`. To only look at how things are, run `labby setup state --json`. Later you change settings on the Settings pages.

To make the token yourself:

```bash
mkdir -p ~/.labby
printf 'LABBY_AUTH_MODE=bearer\nLABBY_MCP_HTTP_TOKEN=%s\n' "$(openssl rand -hex 32)" > ~/.labby/.env
chmod 600 ~/.labby/.env
labby setup --role server --config-only
labby serve --host 127.0.0.1 --port 8765
```

**This replaces the `~/.labby/.env` you have**, so use it only for a new install.

### Give Labby a server of its own

Use an amd64 machine or VM with Ubuntu 26.04. There is no Docker image, because Labby installs and starts MCP servers and agents itself.

```bash
labby setup --provision --dry-run
labby setup --provision --yes
systemctl status labby --no-pager
curl -fsS http://127.0.0.1:8765/ready
```

The first command only shows what would change. The [server guide](./docs/runtime/HOST_GATEWAY.md) has the rest, with updates and going back.

### Share one MCP server

You have one local MCP server, written in JavaScript, and want to use it from your other devices:

```bash
labby config proxy set
labby doctor proxy
labby proxy /path/to/dist.js
```

The first 2 commands are needed once: they save how to share, and check that everything is there. Labby then gives the server an address on your Tailscale network, on a random high port. Only devices on that network can use it.

Options after the file's name go to your server. With `--` you can start any other command:

```bash
labby proxy /path/to/dist.js --workspace /srv/data --read-only
labby proxy -- npx -y @modelcontextprotocol/server-filesystem /srv/data
```

To try it on this computer only, without a sign-in, use `labby proxy --local --auth none ...`. The [sharing guide](./docs/guides/STDIO_MCP_PROXY.md) covers tokens, OAuth and what to do when something goes wrong.

## Everyday use

### Start Labby

```bash
labby serve --host 127.0.0.1 --port 8765
labby mcp
```

- `labby serve` runs Labby itself: the web page, the address for AI apps (`/mcp`) and the address for your own programs (`/v1`).
- `labby mcp` is for an AI app on the same computer that starts its MCP servers by itself. It connects to the running `labby serve`, so it has the same servers and sign-ins. If none runs and you named none, it starts a small Labby of its own.

If you name a Labby with `LABBY_SERVER_URL` and it can't be reached, `labby mcp` stops. It doesn't quietly use another one. See [how the two connect](./docs/surfaces/TRANSPORT.md#local-bridge-to-the-running-daemon).

### Find a command

```bash
labby --help
labby help --all
labby help server --all
labby help --search oauth
labby help --all --json
```

Help works offline, even when your settings are broken. The [command line guide](./docs/surfaces/CLI.md) explains the commands, and [this list](./docs/generated/cli-migration.md) has the new names of old ones.

### Use a Labby on another machine

```bash
labby context add homelab --server https://example.invalid --use
labby auth login --context homelab
labby --context homelab server list
labby config check
```

A context is a saved address with a name. It holds no password. When you name a Labby with `--server` or `--context`, the command goes there or fails. It never uses a token meant for another Labby, and never runs here instead.

### Add an MCP server

```bash
labby server add github \
  --url https://example.com/mcp \
  --bearer-token-env GITHUB_MCP_TOKEN

labby gateway reload
labby server list
```

`--bearer-token-env` takes the name of the setting that holds the server's token, not the token itself. If you leave something out, `labby server add` asks for it. In a script, give everything and add `--no-input --json`.

**A server that you add with a command runs that command on Labby's machine**, also when you only test it. Look at it before you add it. Labby allows the usual starters: `npx`, `uvx`, `docker`, `dnx`, `pipx`, `node`, `bun`, `python`, `python3`, `deno`, `ssh` and `claude`. You can change that under `[gateway]` in `config.toml`.

```bash
labby server restart alpha beta --timeout 30s
labby server restart --all --dry-run
labby --context homelab completions refresh
labby completions zsh --resources
```

A restart waits until the server is back, unless you add `--no-wait`. Write times with their unit, such as `30s` or `2m`. With several servers, you get a line for each, and the command fails if one of them fails. When it isn't clear whether something worked, Labby doesn't try it again by itself.

The last 2 commands let your shell complete names with Tab. They save the names first, so Tab works offline.

### Use Code Mode

With Code Mode on, agents see 1 tool, `codemode`, in place of the tools of all your servers. To turn it on, run `labby code enable` or set `enabled = true` under `[code_mode]`.

```bash
labby code status
labby code enable
labby code search 'github issues' --limit 5
labby code describe github.search_issues
labby code run --file ./task.js
```

An agent sends a small script, first to search and then to use what it found:

```json
{ "code": "async () => (await codemode.search({\"query\":\"github issues\",\"limit\":5})).results" }
```

```json
{ "code": "async () => callTool(\"github::search_issues\", {\"query\":\"repo:dinglebear-ai/labby gateway\"})" }
```

A script can use the tools you chose to offer and some of Labby's own. It can't do more than the person or app that runs it may do.

### Save a script as a snippet

This example needs no servers. Save it as `hello-snippet.js`:

```js
async ({ name = "world" }) => ({ greeting: "Hello, " + name + "!" })
```

```bash
labby snippet add hello-snippet --file ./hello-snippet.js
labby snippet list
labby snippet get hello-snippet
labby snippet validate hello-snippet
labby snippet run hello-snippet
```

The last command prints `greeting : Hello, world!` under `result`. Add `--param name=Ada` to greet someone else, or `--json` for a form that programs can read.

An agent runs it in Code Mode with:

```json
{ "code": "async () => codemode.run(\"hello-snippet\", {})" }
```

Everyone who uses the same Labby shares its snippets. They are kept in `$LABBY_HOME` there. The [snippet guide](docs/snippets/README.md) shows how to write and test them.

### See what is wrong

```bash
labby doctor            # everything
labby doctor system     # this computer: settings, disk, programs
labby doctor auth       # sign-in: settings, files, who may read them
labby doctor proxy      # is this computer ready to share one server?
labby doctor proxy --app-url URL --mcp-url URL --route /path
                        # does a public address in front of Labby work?
labby doctor relay      # do passed-on OAuth sign-ins arrive?
labby gateway status    # the running Labby and your servers
labby logs --lines 50   # the last lines of the log files
labby logs --level error --query REQUEST_ID --json
labby logs journal --follow  # the system's log of the service, as it grows
```

An error says what failed, whether anything was changed and what to do next. It has a request ID, which finds it in the logs. Add `-v` or `-vv` to see more. `--quiet` hides the rest but never the error itself.

For scripts, `labby doctor --json` ends with an exit code for the worst thing it found. With `--json`, results go to standard output and errors to standard error.

> **Gone in this version:** `labby marketplace`, `labby stash`, `labby nodes` and `labby deploy`, the old chat, the old MCP Registry page and the device and fleet features. Today's Stash, chats and Discover are new and work differently. The old designs are in [Git history](https://github.com/dinglebear-ai/labby/tree/3fdf9b8b3/docs/archive/retired-labby), and the plugins moved to [dendrite](https://github.com/dinglebear-ai/dendrite). `scripts/check-retired-features.sh` keeps the old code from coming back.

### Use it from your own programs

Every service takes the name of an action and its details:

```bash
curl -s -X POST http://127.0.0.1:8765/v1/gateway \
  -H "Authorization: Bearer $LABBY_MCP_HTTP_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"action":"gateway.list","params":{}}'
```

`/v1/{service}/actions` lists what a service can do. Open `/v1/docs` on your Labby to read about the whole API, or take `/v1/openapi.json` for your tools. There is also a [list of all addresses](./docs/generated/api-routes.md) and an [OpenAPI file](./docs/generated/openapi.json) here.

## Ways to use Labby

| Way | How to open it | Good to know |
| --- | --- | --- |
| Web page | `labby serve`, then `http://127.0.0.1:8765/` | Chats, servers, skills, snippets, usage and settings. |
| Command line | `labby <command>` | [All commands](./docs/generated/cli-help.md). `--json` is for programs, and `--color auto\|plain\|color` sets the colors. |
| AI app on this computer | `labby mcp` | The app starts it by itself. |
| AI app elsewhere | `labby serve`, then `/mcp` | Needs a token or an OAuth sign-in. |
| Your own programs | `labby serve`, then `/v1/*` | `POST /v1/{service}` with an action. |

Labby's own MCP tools take the same form, with `help` and `schema` as extra actions on each:

```json
{
  "action": "gateway.list",
  "params": {}
}
```

**Before something that can't be undone, Labby asks you in your AI app.** If the app can't show such a question, the answer is `confirmation_required` and nothing happens. An agent can't say yes for you by sending `params.confirm`.

## Settings

| What | Where | For example |
| --- | --- | --- |
| Passwords, keys and addresses | `$LABBY_HOME/.env` | `LABBY_MCP_HTTP_TOKEN`, `LABBY_GOOGLE_CLIENT_SECRET`, the tokens of your MCP servers |
| Everything else | `$LABBY_HOME/config.toml` | how apps connect, how people sign in, which commands may run |

`LABBY_HOME` is the one folder for settings and data. It is `~/.labby` unless you change it, and has to be a full path. Labby reads no settings from the folder you happen to be in.

When a setting is in several places, the first of these counts:

1. Options on the command line
2. Environment variables. One that is already set counts before the same one in `.env`.
3. `config.toml`
4. What Labby comes with

These are useful to know:

| Setting | What it does |
| --- | --- |
| `LABBY_MCP_HTTP_TOKEN` | The token that opens Labby. |
| `LABBY_AUTH_MODE` | `bearer` for a token, or `oauth`. |
| `LABBY_PUBLIC_URL` | The address where others reach your Labby. OAuth needs it. |
| `LABBY_AUTH_PROVIDER` | Who checks people's sign-in: `google` (stable), `authelia` (open beta), `linear` or `oidc`. |
| `LABBY_GOOGLE_CLIENT_ID` / `LABBY_GOOGLE_CLIENT_SECRET` | The ID and secret that Google gives you. |
| `LABBY_AUTHELIA_ISSUER_URL` / `LABBY_AUTHELIA_CLIENT_ID` / `LABBY_AUTHELIA_CLIENT_SECRET` | The same for Authelia. The OAuth guide says how to register Labby there. |
| `LABBY_OIDC_ISSUER_URL` / `LABBY_OIDC_CLIENT_ID` | Any other OpenID Connect sign-in, without a secret. The OAuth guide says who gets in. |
| `LABBY_AUTH_ADMIN_EMAIL` | Your email as the admin, or several with commas. OAuth needs it. |
| `LABBY_OAUTH_ENCRYPTION_KEY` | Protects the saved sign-ins of your MCP servers: 32 bytes in Base64. **If you change it, you have to sign in to those servers again.** |
| `LABBY_WEB_ASSETS_DIR` | Another folder for the web page's files. |
| `LABBY_WEB_UI_AUTH_DISABLED` | Turns off the web page's sign-in. **Only for working on Labby itself.** |
| `LABBY_LOG` / `LABBY_LOG_FORMAT` / `LABBY_LOG_COLOR` | How much Labby writes to its log, as text or JSON, and in color or not. |
| `LABBY_LOG_DIR` | The folder for log files, which `labby logs` reads too. |
| `LABBY_ACTOR_KEY_SECRET` | Keeps the stand-in names for people in the logs the same over time. |
| `LABBY_ADMIN_ENABLED` | Turns on the `lab_admin` tool. |

**What the token can and can't do.** `LABBY_MCP_HTTP_TOKEN` lets everyone who has it in as an admin. Some actions, such as managing Teams, also check who the token stands for, so it doesn't open everything. Don't give it out for an address that you share with others: those use OAuth sign-ins of their own.

To open the web page from a script while OAuth is on, send the token along. Where it gets you depends on the access that is set up in Labby:

```bash
TOKEN=$(awk -F= '/^LABBY_MCP_HTTP_TOKEN=/{print $2}' ~/.labby/.env)
agent-browser open http://127.0.0.1:8765/gateways \
  --headers "{\"Authorization\":\"Bearer $TOKEN\"}"
```

Read more about [settings](./docs/runtime/CONFIG.md), [environment variables](./docs/runtime/ENV.md) and [OAuth](./docs/runtime/OAUTH.md).

## Full lists

These lists are made from the code, so they are always complete. They show what a Labby with everything in it can do. What yours shows depends on how it was built and set up, and on who asks.

| List | What is in it |
| --- | --- |
| [service-catalog.md](./docs/generated/service-catalog.md) | Labby's services, and where each can be used |
| [action-catalog.md](./docs/generated/action-catalog.md) | What each service can do, and what can't be undone |
| [env-reference.md](./docs/generated/env-reference.md) | Environment variables of the services |
| [api-routes.md](./docs/generated/api-routes.md) | Web addresses of the API |
| [openapi.json](./docs/generated/openapi.json) | The API as an OpenAPI 3.1 file |
| [feature-matrix.md](./docs/generated/feature-matrix.md) | What can be left out of a build |
| [mcp-help.md](./docs/generated/mcp-help.md) | Help for the MCP tools |
| [cli-help.md](./docs/generated/cli-help.md) | Help for every command |

Don't edit them by hand. Change the code, then make and check them again:

```bash
just docs-generate
just docs-check
```

`just docs-check` also checks the links and rules of the other docs. It doesn't tell you whether a running Labby is well. [The index](./docs/generated/README.md) says which code each list comes from.

## How it is built

Labby is written in Rust, in several parts called crates. [Cargo.toml](./Cargo.toml) lists them all and [Architecture](./docs/ARCH.md) explains how they fit together.

| Folder | What is in it |
| --- | --- |
| [crates/labby](./crates/labby) | The program itself: command line, MCP, web API, settings, logs, setup and snippets. |
| [crates/labby-gateway](./crates/labby-gateway) | Connects to your MCP servers, finds their tools, keeps their sign-ins and runs Code Mode for them. |
| [crates/labby-codemode](./crates/labby-codemode) | Runs Code Mode scripts and snippets safely, and describes tools to them in TypeScript. |
| [crates/labby-auth](./crates/labby-auth) | Sign-in: OAuth, tokens and sessions, also for the servers you connect. |
| [crates/labby-sign-in](./crates/labby-sign-in) | Signing in from the command line, in your browser, and the session that Labby keeps for it. |
| [crates/labby-access](./crates/labby-access) | Accounts, Teams and roles, and the database that keeps them. |
| [crates/labby-core](./crates/labby-core) | Settings, where Labby keeps its files, and small helpers that the other parts share. |
| [crates/labby-runtime](./crates/labby-runtime) | What the other parts share: errors, settings of the gateway, hiding secrets, and safe file paths. |
| [crates/labby-primitives](./crates/labby-primitives) | The smallest shared pieces, such as the description of an action, and the check that blocks web requests to private addresses. |
| [crates/labby-openapi](./crates/labby-openapi) | Turns an OpenAPI description into tools for Code Mode, and sends the requests safely. |
| [crates/labby-browser](./crates/labby-browser) | Lets agents use a browser that you have paired and allowed. |
| [crates/labby-web](./crates/labby-web) | Serves the web page's files. |
| [crates/labby-output](./crates/labby-output) | How the command line looks: results, colors, tables and progress. |
| [crates/labby-model](./crates/labby-model) | Checks Labby's rules with mathematical models. Never part of the program. |
| [crates/labby-winjob](./crates/labby-winjob) | Stops a program and all that it started on Windows. It is apart because it needs `unsafe` code, which the rest forbids. |
| [crates/labby-js-heap](./crates/labby-js-heap) | The memory limit of Code Mode, apart for the same reason. |
| [crates/xtask](./crates/xtask) | Helpers for working on this repository. |
| [apps/web](./apps/web/README.md) | The web page. |
| [packages/labby-mcp](./packages/labby-mcp) | What `npx -y @dinglebear/labby mcp` runs. |
| [plugins](./plugins) | Plugins and skills for Claude and Codex. |
| [docs](./docs/README.md) | All the guides. |

The command line, MCP, the web API and the web page share the same code for each thing Labby does. They only translate what goes in and what comes out. What is allowed is decided once, underneath. See [Dispatch](./docs/dev/DISPATCH.md).

## Work on Labby

Read [AGENTS.md](./AGENTS.md) and the [development guide](./docs/dev/DEVELOPMENT.md) first. `CLAUDE.md` and `GEMINI.md` are links to the same file. For docs, read [how to keep them up to date](./docs/dev/DOCUMENTATION.md).

**Building and testing never changes a Labby you have installed.** The commands for installing, services, `host-sync` and `chat-local` below do more than check, so run them only when you mean to. **`chat-local` has no sign-in, and every device on your network can open it.**

```bash
just check            # does it all compile?
just test             # the tests
just test-integration # the slow tests that the others leave out
just lint             # Clippy, format, and that copies and versions match
just docs-check       # the docs: links, lists and rules
just rustdoc-check    # the docs inside the Rust code, and their examples
just deny             # licenses and security holes of what we use
just build            # the web page and a fast build of the program
just build-release    # the web page and a release build, and installs it
just service-install  # builds Labby and installs it as a service
just service-status   # how the service is doing
labby host service install --install-self -y # installs this program and starts it as a service
labby host service restart --install-self -y # installs this program again and restarts the service
labby host service status --json # how Labby's service on this machine is doing
just host-sync        # builds and installs Labby, and restarts its service
just web-build        # only the web page
just web-watch        # builds the web page again when its files change
just run -- help      # builds the web page and runs labby with what follows
just chat-local       # the web page without a sign-in, open to your whole network
just install          # the web page and a release build, as ~/.local/bin/labby
just mcp-token        # makes a new LABBY_MCP_HTTP_TOKEN and prints only where it is
```

Check the whole workspace with all features, and each feature you touched on its own:

```bash
cargo check --workspace --all-features
cargo clippy --workspace --all-features -- -D warnings
cargo nextest run --workspace --all-features
cargo build --workspace --all-features
```

`cargo` alone doesn't build the web page, so a program built that way may come without it. Use `just build` or `just install` for a complete one. If you change the web page, also run the `pnpm` checks in `apps/web`.

### Labby on its own server

`labby setup --provision` sets up `/etc/systemd/system/labby.service`. It runs `/usr/local/bin/labby serve` as the user `labby` in the group `labby`. While you work on the code, `just host-sync` builds it again and restarts that service.

### Releases

Release Please keeps a pull request with the next version and its changelog. When that is merged, it makes the tag and a draft release. The tag starts the full build on GitHub: the Linux and Mac downloads with their checksums, the npm package, and Labby's entry (`server.json`) in the official MCP Registry. The draft becomes a real release only after all of that has worked.

### Plugins

`plugins/labby` has the skills for using Labby. `plugins/install-labby` has the skill for installing it, the MCP connection and its settings. Neither contains the `labby` program, and neither runs anything by itself when your agent starts: you run `labby setup`. Keep it that way. Don't add a `hooks/` folder, a program under `plugins/labby/bin/`, or Docker or systemd setup to a plugin.

`just validate-plugin` tests the plugin with `labby setup check` in a separate Labby home. It changes nothing.

## Other servers from us

- [soma](https://github.com/dinglebear-ai/soma): a base for building MCP servers.
- [unifi-rmcp](https://github.com/dinglebear-ai/runifi): your UniFi network.
- [tailscale-rmcp](https://github.com/dinglebear-ai/rtailscale): the devices and people on your Tailscale network.
- [unraid](https://github.com/dinglebear-ai/unraid): your Unraid server. The MCP server (`runraid`) is in `unraid-rs/`.
- [apprise-rmcp](https://github.com/dinglebear-ai/rapprise): notifications to many services through Apprise.
- [gotify-rmcp](https://github.com/dinglebear-ai/rgotify): push notifications with Gotify.
- [arcane-rmcp](https://github.com/dinglebear-ai/rarcane): Docker containers through Arcane.
- [ytdl-rmcp](https://github.com/dinglebear-ai/rytdl): downloading media and its details.
- [synapse-rmcp](https://github.com/dinglebear-ai/synapse): local workflows with Synapse's scout and flux actions.
- [cortex](https://github.com/dinglebear-ai/cortex): logs of all your machines in one place.
- [axon](https://github.com/dinglebear-ai/axon): reading websites and searching them by meaning.

## All the docs

Start at [docs/README.md](./docs/README.md). These are the ones people need most. If one of them says something else than this page, the other doc is right.

- [Set up Labby](./docs/services/SETUP.md)
- [Settings](./docs/runtime/CONFIG.md) and [environment variables](./docs/runtime/ENV.md)
- [OAuth sign-in](./docs/runtime/OAUTH.md)
- [Gateway](./docs/services/GATEWAY.md), which connects your MCP servers
- [How apps connect](./docs/surfaces/TRANSPORT.md)
- [Server logs](./docs/services/SERVER_LOGS.md)
- [Running Labby](./docs/OPERATIONS.md)
- [Architecture](./docs/ARCH.md) and [testing](./docs/dev/TESTING.md)

## License

Original Dinglebear-authored portions of this project are licensed under [AGPL-3.0-only](LICENSE). The same file records the project-specific scope, third-party treatment, contribution policy, and availability of separately negotiated commercial terms.
