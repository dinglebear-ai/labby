---
title: "Share a local MCP server"
created: "2026-08-01"
updated: "2027-01-02"
---

# Share a local MCP server

Many MCP servers are programs that run on your computer and talk only to the app that started them (stdio). `labby proxy` starts such a server and gives it a web address, so that other apps and devices can use it too. It can do the same for several servers at once from a `.mcp.json` file, including ones that are already on the web.

You choose who can reach the address:

- **Only this computer** (`--local`).
- **The devices in your tailnet**, through Tailscale Serve. This is what you get if you choose nothing.
- **The whole internet**, through Tailscale Funnel. Labby allows this only with a Google sign-in (OAuth).

It runs as long as its window stays open. With Funnel, this one program also handles the sign-in, so you don't need `labby serve` beside it. Its sign-in data has to stay in your Labby folder.

## The short version: ChatGPT with a sandbox

**You need** Node.js, Tailscale signed in with Funnel turned on, and a Mac with Apple Silicon or Linux with KVM. Check that `proxy --help` of your Labby version lists `--funnel`.

1. **See which address Google has to send people back to:**

   ```console
   npx -y @dinglebear/labby proxy --funnel --port 443
   ```

   This only shows it and opens nothing to the internet. In Google Cloud, create an OAuth client of the type **Web application**, and add the address to its authorized redirect URIs.
2. **Set up the sign-in and save your choices.** Use the address that was printed in place of the example. Setup asks for your Google client ID, its secret and the admin's email:

   ```console
   npx -y @dinglebear/labby setup --role server --auth oauth --oauth google --public-url https://YOUR-NODE.ts.net
   npx -y @dinglebear/labby config proxy set --exposure funnel --auth oauth --port 443 --yes
   ```

3. **Start it and leave it running:**

   ```console
   npx -y @dinglebear/labby proxy -- npx -y microsandbox-mcp
   ```

4. **Connect ChatGPT.** Turn on Developer mode, create an app with the printed `/mcp` address and **OAuth**, and sign in with Google.
5. **Ask ChatGPT:** "Check the Microsandbox runtime, install it if needed, then create, run, and remove a test sandbox."

Keep the folder `~/.labby` between runs. A ChatGPT subscription is enough, and you don't need OpenAI's API. The same steps with more detail come next. To keep the address off the internet, use [OpenAI's tunnel](#keep-it-private-with-openais-tunnel).

## ChatGPT with Google sign-in, step by step

Guided setup uses port 443. If 443 is already in use on this computer, keep what is there and use another computer, or choose another port that Funnel allows. Labby itself listens on a different port, which only this computer can reach.

To see Google's address before you create the client, you can also run `npx -y @dinglebear/labby setup --chatgpt --dry-run`. It names the settings that are missing, and neither asks for secrets nor saves anything.

Labby and the Microsandbox server both run through `npx`, so you don't have to install Labby first. You need Node.js 22 or newer and Tailscale. Microsandbox itself can be installed from ChatGPT once it is connected.

What to know about `npx -y @dinglebear/labby`:

- The first run downloads the Labby program for your computer and compares its checksum with the release.
- If the download breaks off, gets nothing for 30 seconds or is sent from HTTPS to HTTP, it ends with an error. Run the command again.
- It doesn't check the signed proof of where the program was built. If you need that, use the [installer that does](../../README.md).
- It works on Macs with Apple Silicon and on Linux x86-64.
- Keep npm's cache and `$LABBY_HOME` between runs.

The commands below need a Labby version whose `proxy --help` lists `--funnel` and `--mcp-json`. If yours doesn't, build Labby from its code and use that program in place of `npx -y @dinglebear/labby`. Leave `npx -y microsandbox-mcp` as it is.

1. Install Tailscale on the computer that will run Labby and the sandboxes. On a Mac, Funnel needs one of the open source versions of Tailscale. Sign in, turn on Funnel for this computer in the admin console, and make sure it has its HTTPS certificate. Do this **before** you create the Google client:

   ```console
   npx -y @dinglebear/labby proxy --funnel --port 443
   ```

   Labby gets this computer's public name from `tailscale status --json`. As long as the Google settings are missing, it prints Google's redirect address and the MCP address, and starts nothing. Note the port, and use the same one every time. Otherwise both addresses change. Funnel allows the HTTPS ports 443, 8443 and 10000.
2. In Google Cloud, set up the OAuth consent screen. Then create an OAuth client of the type **Web application**, and add the printed address to its authorized redirect URIs. Save the client ID and the secret. Now set up [Google sign-in in Labby](../services/SETUP.md#google-oauth-and-chatgpt-web), with the printed name as `--public-url`:

   ```console
   npx -y @dinglebear/labby setup --role server --auth oauth --oauth google \
     --public-url https://node.example.ts.net
   ```

   Setup asks for `LABBY_GOOGLE_CLIENT_ID`, `LABBY_GOOGLE_CLIENT_SECRET` and `LABBY_AUTH_ADMIN_EMAIL`. Without `--deployment` it only prepares the sign-in, and installs or starts nothing in the background. The first start of the proxy creates the rest. Keep `$LABBY_HOME` with its `.env`, its sign-in database and its signing key. The public address in the settings must be exactly Funnel's, with its port.

   Save your choices once, with the same port:

   ```console
   npx -y @dinglebear/labby config proxy set \
     --exposure funnel --auth oauth --port 443 --yes
   ```
3. Make sure that the computer can run small virtual machines. Linux needs KVM, and a Mac needs Apple Silicon. The official [microsandbox-mcp](https://github.com/superradcompany/microsandbox-mcp) server starts before Microsandbox is installed. It doesn't install it by itself, but offers `runtime_check` and `runtime_install` for that.
4. Start the proxy. It uses the choices you saved:

   ```console
   npx -y @dinglebear/labby proxy -- npx -y microsandbox-mcp
   ```

   It prints its public `/mcp` address and keeps running. If you keep this for long, name a fixed version of the MCP package. `--funnel` always uses the Google sign-in: with `--auth none`, `bearer` or `tailnet` it stops before anything is public. To see Google's address again later without starting the proxy, add `--print-google-callback`.
5. Turn on [ChatGPT's developer mode](https://developers.openai.com/api/docs/guides/developer-mode) in **Settings**, then **Security and login**. Open **ChatGPT Plugins**, select the plus button, and create an app with the printed address and OAuth. Then sign in with Google. On Business, a workspace admin or owner turns on developer mode and creates the app. On Enterprise and Edu, an admin gives you access to it.

   Ask ChatGPT to call `runtime_check`, to use `runtime_install` if needed, and to check again. Then let it create, run and remove one test sandbox. If the installation fails, use Microsandbox's own [installer](https://docs.microsandbox.dev/getting-started/quickstart) on the computer, and repeat `runtime_check`:

   ```bash
   curl -fsSL https://install.microsandbox.dev | sh
   ```

   Developer mode can read and change things on Plus, Pro, Business, Enterprise and Education accounts on the web. What it asks first depends on your settings and your workspace. Choose Developer mode and the app in the message box before you ask for a sandbox.

ChatGPT gets Microsandbox's tools as they are. Labby doesn't put a coding agent into the sandbox, doesn't keep folders for your tasks, and doesn't make a sandbox last. For each task, say how the files get in, which agent runs there, how much it may use and who cleans up.

### Keep it private with OpenAI's tunnel

[Secure MCP Tunnel](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels) connects ChatGPT to an address that isn't on the internet. Who may use it is decided by the permissions in your OpenAI organization and workspace. If you want the Google sign-in, use Funnel as above.

1. In the [tunnel settings](https://platform.openai.com/settings/organization/tunnels), create a tunnel, and choose the Platform organization that owns it and the ChatGPT workspace. A personal account uses its own organization. You need **Tunnels Read + Manage** to create one, and **Tunnels Read + Use** to run or choose one.
2. Download `tunnel-client` there or from its [releases](https://github.com/openai/tunnel-client/releases/latest). Start a proxy that only this computer can reach, and note its address:

   ```console
   npx -y @dinglebear/labby proxy --local --auth none --port 18765 -- npx -y microsandbox-mcp
   ```

3. Put the runtime API key in `CONTROL_PLANE_API_KEY`. Then set up the tunnel and run it:

   ```console
   tunnel-client init --sample sample_mcp_stdio_local --profile labby \
     --tunnel-id tunnel_YOUR_ID --mcp-server-url http://127.0.0.1:18765/mcp
   tunnel-client doctor --profile labby --explain
   tunnel-client run --profile labby
   ```

4. Create the app in ChatGPT with **Connection**, then **Tunnel**. Choose your tunnel and **No Authentication**. Leave both programs running. **Never put this address on the internet: it has no sign-in.**

The tunnel doesn't make a sign-in page reachable. If you choose OAuth, the browser still has to reach the sign-in and Google's redirect address. OpenAI's page above helps with permissions and workspaces.

## Share one server in your tailnet

Set it up once, check the computer, and start the server:

```console
labby config proxy set
labby doctor proxy
labby proxy /path/to/dist.js
```

If you change nothing, the devices in your tailnet can reach it through Tailscale Serve, without another sign-in, at `/mcp` on a random port from 49152 to 65535. Labby prints what it started and where, and waits for Ctrl+C:

```text
MCP proxy ready

  Server   node /path/to/dist.js
  URL      https://node.example.ts.net:53147/mcp
  Exposure Tailscale Serve
  Auth     Tailnet

Press Ctrl+C to stop.
```

For a script, `--json` prints one object with `url`, `exposure`, `auth`, `external_port`, `local_addr`, `command`, `child_pid` and `protocol_version`. It never holds a token, a lease ID, a sign-in header or a value from the server's environment.

## Say which server to start

Labby's own options come before the server. Everything after the server's name belongs to the server, even if it starts with `-`:

```console
labby proxy /path/to/dist.js --workspace /srv/data --read-only
labby proxy --port 52177 /path/to/dist.js --child-flag
```

You can put `--` between them, but rarely need to:

```console
labby proxy -- npx -y @modelcontextprotocol/server-filesystem /srv/data
```

Labby works out how to start it in this order:

1. A program file is run as it is.
2. A file whose first line names its interpreter (a shebang) is run that way. On Unix this also works if the file isn't marked as a program, with the usual interpreters and one argument.
3. `.js`, `.mjs` and `.cjs` files run with `node` from your `PATH`.
4. `.py` files run with `python3` from your `PATH`.
5. A plain name is looked up in your `PATH`.
6. For any other file, Labby stops and suggests naming the command.

Labby never uses a shell for this. It doesn't guess how to run TypeScript either: add a shebang, or name the command, such as `labby proxy -- npx tsx server.ts`. Arguments reach the server unchanged, even if they aren't valid UTF-8 (`OsString`). The server starts in the folder you are in, or in the one you name with `--cwd`.

## Choose who can reach it, and how they sign in

| Setting | What it does |
| --- | --- |
| exposure `tailscale` | The devices in your tailnet can reach it, at one HTTPS port through Tailscale Serve. This is the default. Labby itself listens only on this computer. |
| exposure `funnel` | Anyone on the internet can reach it, at one HTTPS port through Tailscale Funnel. Needs OAuth and port 443, 8443 or 10000. With `random` it tries 443, 8443 and 10000, in that order. |
| exposure `local` | Only this computer can reach it, over HTTP. Use `--local`. It never listens for other computers in your network. |
| sign-in `tailnet` | No extra sign-in: Tailscale decides who gets through. Only with Tailscale. This is the default. |
| sign-in `bearer` | Each request and stream needs the proxy's own token. Without it, the answer is `401` with a plain `WWW-Authenticate: Bearer`, because there is no sign-in page to point to. |
| sign-in `oauth` | Each request needs a token that Labby gave out for exactly this address and the scopes you set. With Funnel, the proxy handles the sign-in itself. With Serve, a running `labby serve` does. |
| sign-in `none` | No sign-in. Meant for this computer only, as in `--local --auth none`. |
| port `random` | A free port from your range. If it is taken, Labby tries another. |
| a fixed port | The number in `proxy.port`, or `--port` for one run. If something is there already, Labby stops and leaves it alone. |
| the port with `local` | A fixed port is the one on this computer. With `random`, the system chooses. `--local` ignores a `proxy.port` you saved for `tailscale` or `funnel`. |

For one run:

```console
labby proxy --port 52177 /path/to/dist.js
labby proxy --auth oauth /path/to/dist.js
labby proxy --funnel --port 443 -- npx -y microsandbox-mcp
printf '%s\n' "$TOKEN" | labby proxy --auth bearer --bearer-token-stdin /path/to/dist.js
labby proxy --local --auth none /path/to/dist.js
```

`--bearer-token` works too, but a secret in a command can be seen in your shell's history and in the list of running programs. Better let setup store it, or use the environment or `--bearer-token-stdin`.

Labby never switches to something weaker by itself. If Tailscale, the sign-in, the port or the server fails at the start, nothing starts. If something fails later, Labby stops and cleans up what it opened.

## Settings

What counts first:

1. the options of this run
2. your environment, and then `$LABBY_HOME/.env` (normally `~/.labby/.env`) for names that aren't set
3. `$LABBY_HOME/config.toml` if you set `LABBY_HOME`, otherwise `~/.labby/config.toml`
4. the defaults

Only secrets, paths to programs and logging can be set in the environment. The choices in the table below can't. Labby doesn't look for settings in the folder you are in. [Settings](../runtime/CONFIG.md) has the exact rules for these paths.

All of `[proxy]`, with the defaults:

```toml
[proxy]
exposure = "tailscale"
auth = "tailnet"
path = "/mcp"
port = "random"
port_range_start = 49152
port_range_end = 65535
bearer_token_env = "LABBY_PROXY_BEARER_TOKEN"
oauth_scopes = ["mcp:read", "mcp:write"]
inherit_env = []
shutdown_grace_ms = 3000
```

| Setting | What you can use |
| --- | --- |
| `proxy.exposure` | `tailscale`, `funnel` or `local`. |
| `proxy.auth` | `tailnet`, `bearer`, `oauth` or `none`. `local` with `tailnet` is refused. |
| `proxy.path` | A path that starts with `/` and is more than that, without `?`, `#`, `.` or `..` parts. |
| `proxy.port` | `"random"` or a number other than 0. It is the public HTTPS port, or this computer's port with `local`. |
| `proxy.port_range_start` | The first random port. Default `49152`, at least `1024`. |
| `proxy.port_range_end` | The last random port. Default `65535`, not below the first. |
| `proxy.bearer_token_env` | The name of the variable that holds the token. Default `LABBY_PROXY_BEARER_TOKEN`. |
| `proxy.oauth_scopes` | At least one scope, without spaces. Default `mcp:read` and `mcp:write`. |
| `proxy.inherit_env` | Names of more variables to hand to the server. |
| `proxy.shutdown_grace_ms` | How long the server gets to stop, in milliseconds, in the range `1..=60000`. Default `3000`. |

The lists made from the code are the [`proxy-config-reference`](../generated/proxy-config-reference.md) and the [`environment reference`](../generated/env-reference.md).

Variables that matter here:

| Variable | What it is for |
| --- | --- |
| `LABBY_PROXY_BEARER_TOKEN` | The token, unless `bearer_token_env` names another variable. |
| `LABBY_TAILSCALE_BIN` | Which `tailscale` program to use. |
| `LABBY_GW_UPSTREAM_STDERR` | At which log level the server's error output is logged, without secrets. Default `debug`. `off` throws it away. |
| `LABBY_HOME` | The folder for everything Labby keeps, as a full path. Settings, secrets and `$LABBY_HOME/access.db` are there. Labby refuses a relative path. |
| `LABBY_MCP_HTTP_HOST`, `LABBY_MCP_HTTP_PORT` | Where to look first for a running Labby, for OAuth over Serve. |
| `LABBY_MCP_HTTP_TOKEN` | Lets the proxy command talk to that Labby as an admin. It is no key to the shared server. |
| `LABBY_PUBLIC_URL`, `LABBY_MCP_GATEWAY_URL` | Where to look next, and the address that gives out sign-ins. See the OAuth guide. |
| `LABBY_PROXY_TEST_RENEW_MS` | Only for tests, in builds with `proxy-testkit`. Never use it for real. |

The server doesn't get your whole environment. It gets what programs need to run. Hand it more with `proxy.inherit_env` or `--inherit-env NAME`, or set a value with `--env NAME=VALUE`. The last two count for this run and aren't saved.

## Save your choices, and check them

`labby config proxy set` asks you in the terminal. In a script, use `--yes` and the options. `--dry-run` shows what would change. Your other settings, comments and `.env` entries stay as they are, and running it twice changes nothing more.

For a token:

```console
# Make a new one of 64 random characters, if there is none.
labby config proxy set --yes --auth bearer

# Or store your own. It is never written to config.toml.
printf '%s\n' "$TOKEN" | labby config proxy set --yes --bearer-token-stdin
```

Your choices go to `$LABBY_HOME/config.toml`. The token goes to `$LABBY_HOME/.env`, under the name in `proxy.bearer_token_env`. A token that is there stays, unless you hand in a new one. On Unix, setup makes sure that only you can open the folder (`0700`) and `.env` (`0600`). It tells you that a secret changed, and never shows it.

`labby doctor proxy` checks this computer: your settings, Node and Python, what the sign-in needs, and Tailscale's version, connection, name and Serve. With OAuth it also checks the sign-in and the running Labby.

With these options it does something else, and checks a public Labby address and its routes instead:

```console
labby doctor proxy \
  --app-url https://lab.example.com \
  --mcp-url https://mcp.example.com \
  --route /telemetry
```

## Share several servers

Put a `.mcp.json` in `~/.labby` (or your `LABBY_HOME`), and run `npx -y @dinglebear/labby proxy` with your saved choices. If there is none, Labby looks beside its own program. With npx, that is the folder of the downloaded program. If there are two, the one in the Labby folder counts.

If you name a server in the command, the file isn't used. To use another file, name it with `--mcp-json PATH`. If that file can't be read or isn't right, Labby stops, and doesn't try another.

```json
{
  "mcpServers": {
    "sandbox": { "command": "npx", "args": ["-y", "microsandbox-mcp"] },
    "files": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/workspace"] }
  }
}
```

```console
npx -y @dinglebear/labby proxy --funnel --port 443 --mcp-json /path/to/.mcp.json
```

- **Up to 16 servers**, on this computer or on the web (Streamable HTTP). The older SSE way isn't supported.
- **A server on this computer** has `command`, `args` and an `env` object.
- **A server on the web** has `url` and `headers`, and if you like `type: "http"` or `type: "streamable-http"`.
- Labby's own settings for servers, such as `transport` and `socket_path`, work here too and are checked the same way.
- Paths start from the file's folder, unless you use `--cwd`.
- Variables you hand over with `--inherit-env` reach every server. A server's own `env` counts before them, and `--env` before both. The servers get no other secrets of yours.
- Labby connects to every server before it opens the address. Each tool has its server's name in front, such as `sandbox::runtime_check`, so two servers can have a tool of the same name. A tool whose own name has `::` in it stops the start.
- Labby's own control tools aren't offered here.
- Make sure that only you can read the file and the secrets it uses.

A server on the web that needs a key:

```json
{
  "mcpServers": {
    "sandbox": { "command": "npx", "args": ["-y", "microsandbox-mcp"] },
    "remote": { "type": "http", "url": "https://mcp.example.com/mcp", "bearer_token_env": "REMOTE_MCP_TOKEN" }
  }
}
```

`bearer_token_env` names the variable with the key. Labby looks in the server's `env`, in this run's options and in your Labby settings. `headers: {"Authorization": "Bearer ..."}` works too, and is kept as a private key. Labby doesn't hand these keys to your other servers, but what you name with `--env` and `--inherit-env` does reach the programs it starts. If a key is missing, Labby stops, and doesn't try without it. Other headers follow the same rules as for servers in Labby.

## How the OAuth sign-in works

Labby's sign-in has one lasting address, such as `https://lab.example.com`. Each shared server is a separate thing to sign in to. Its name is its exact public address, with port and path:

```text
issuer:   https://lab.example.com
resource: https://node.example.ts.net:53147/mcp
```

A token is good for one such address only. So with a random port, each run is a new address to apps. **For an app that you keep connected, use a fixed `proxy.port`.** Otherwise, give it the new address each time.

**With Funnel** you need `LABBY_AUTH_MODE=oauth`, the Google client, and the keys and sign-ins that Labby keeps in `$LABBY_HOME`. The proxy handles the sign-in at the Funnel address itself.

**With Serve** you need a lasting `LABBY_PUBLIC_URL` (or the same in `[auth]` or `[public_urls]`), the signing keys on the same computer, and a running `labby serve`. The proxy checks that Labby's sign-in information and keys can be reached, and then borrows a place there, called a lease, through `POST /v1/gateway`:

- `gateway.oauth.resource_lease.create`
- `gateway.oauth.resource_lease.renew`
- `gateway.oauth.resource_lease.release`

These need `lab:admin`. There are no `/v1/internal/*` routes for it. Lease IDs are secret and left out of logs.

A lease lasts 120 seconds. The proxy renews it every 40 seconds, plus up to 4 seconds at random. If that fails, the proxy stops. When you stop it, it gives the lease back. If it is killed, it can't, so Labby ignores the lease once it is too old and clears old ones every 30 seconds. Leases are kept apart from the addresses in your settings, so changing those doesn't end a running proxy.

Apps find the sign-in through a file at the top of the public address (RFC 9728):

```text
GET https://node.example.ts.net:53147/.well-known/oauth-protected-resource
```

It names the exact address, with port and `/mcp`, and the `WWW-Authenticate` header points to it. The addresses you set up in Labby's gateway put their path into this file's address. This proxy doesn't. OAuth with `--local` is refused, because a lease needs HTTPS. Labby doesn't switch to a token or to no sign-in instead.

## What Labby does with Tailscale

First it checks `tailscale version`, the connection, this computer's name and `tailscale serve status --json`. A port that Serve uses for anything counts as taken. A fixed port that is taken stops the start. With `random`, Labby tries up to 32 ports.

Then it runs exactly this, or the same with `funnel` in place of `serve`:

```console
tailscale serve --yes --https=<external-port> http://127.0.0.1:<local-port>
```

It is ready when Tailscale shows this name, port and target. For Funnel, `AllowFunnel=true` has to be there for the exact address too. Labby keeps watching that and the `tailscale` program. If the entry disappears or changes, also from Serve to Funnel or back, Labby stops.

It cleans up when you press Ctrl+C, when it is told to stop (SIGTERM), when its terminal closes (SIGHUP, unless you started it with `nohup`), or when one of its parts fails. It stops listening, ends the `tailscale` program, waits until the entry is gone, ends the server and gives back the lease. If you stop it while it starts, it stops what has started, and a lease it already had runs out by itself. If the entry is still there, Labby looks again and runs only this:

```console
tailscale serve --yes --https=<external-port> off
```

It does so only while the entry still points to its own port. If someone changed it, Labby leaves it. It never uses `tailscale serve reset`, and never touches your other entries.

**After a crash or a power cut**, look at the status before you clean up by hand. Remove only the port that was printed, and only if it still points to the dead proxy's `127.0.0.1:<local-port>`. Don't use `serve reset` for it, because that removes everything. The lease runs out by itself. Start the proxy again once the old entry is gone.

## What keeps it safe

- The proxy listens only on `127.0.0.1`. Only Tailscale makes it reachable from elsewhere. It never opens itself to your network, and never uses Funnel unless you choose it.
- It answers only requests for this computer's own address or the exact public address, with port, and refuses web pages from anywhere else. That protects against websites that try to reach it through your browser.
- The server is started without a shell, and with an almost empty environment (`env_clear`): what programs need to run, and what you hand over. Your secrets for Labby, OAuth and other servers aren't in it.
- The server's error output is always read, so a full pipe can't block it, and secrets are taken out before it is logged.
- Tokens are compared in constant time, and the proxy's token isn't `LABBY_MCP_HTTP_TOKEN`. With OAuth, the admin token doesn't work as a way in.
- When Labby stops, it ends everything the server started, and not only the first program.

## When something goes wrong

`proxy command resolution failed`
: Labby doesn't know how to start the server. Install `node` or `python3`, add the program to your `PATH`, give the file a shebang, or name the command after `--`. Labby never guesses for `.ts`.

`tailnet auth requires Tailscale exposure`
: You used `--local` with the Tailscale sign-in. Choose `--auth bearer` or `--auth none`.

`Tailscale publication port ... is already configured`
: Choose another port, or go back to `port = "random"`. `tailscale serve status --json` shows what is there. Don't reset your other entries.

`Tailscale ... offline`, no name, or Serve doesn't work
: Run `labby doctor proxy`. Then fix Tailscale's connection or turn on HTTPS and Serve. Labby doesn't switch to this computer only.

`bearer auth requires ...`
: There is no token. Run `labby config proxy set --yes --auth bearer`, set the variable, or hand it in with `--bearer-token-stdin`. Check that `bearer_token_env` in `$LABBY_HOME/config.toml` names the variable you mean.

`proxy OAuth requires a stable Labby public issuer`
: With Serve, set up OAuth and `LABBY_PUBLIC_URL`, start `labby serve`, and check that its sign-in information opens. With Funnel, look up Google's address, set up Google sign-in in the same Labby folder, and use the same port again.

`live Labby daemon does not support proxy OAuth leases`
: The running Labby is too old. Update and restart it. `GET /v1/gateway/actions` should then list the three lease actions.

`401` with a token that works elsewhere
: The token is for another address. Get one for exactly the printed address, with port and `/mcp`, and with the scopes in `proxy.oauth_scopes`. One for another port on the same computer is refused on purpose.

Host or Origin refused
: Use exactly the printed address. If another proxy is in between, it has to pass the address and origin on unchanged.

The proxy stops after it started
: Look in the log: the server ended, the web part ended, someone changed the Tailscale entry, or (OAuth with Serve) the lease couldn't be renewed. If cleaning up failed too, that is listed beside the first error.

## Read more

- [The exact rules](../contracts/stdio-mcp-proxy.md)
- [Sign-in with OAuth](../runtime/OAUTH.md)
- [How connections are protected](../surfaces/TRANSPORT.md)
- [All commands and options](../generated/cli-help.md)
