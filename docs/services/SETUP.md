---
title: "Setup Service"
created: "2026-08-18"
updated: "2026-12-25"
---

# Setup Service

The `setup` service owns Labby's first-run, configuration, repair, proxy-configuration, and host-provisioning workflows. It is always compiled and is exposed through CLI, MCP, HTTP API, and the web UI.

The generated [action catalog](../generated/action-catalog.md) is authoritative for exact action names, parameters, destructive flags, scopes, and surface availability.

## Responsibilities

- bootstrap a new Labby home and supported host runtime
- inspect setup state
- stage, commit, and discard configuration drafts
- expose schema-driven settings state and mutations
- configure the direct stdio MCP proxy
- repair supported setup state
- project observational access-store health into setup checks without owning access-store repair

## Connect ChatGPT to local sandboxes

Run `npx -y @dinglebear/labby setup` and choose **Connect ChatGPT to local sandboxes**. The other choices connect an existing gateway or install a managed gateway service. The direct equivalent is `labby setup --chatgpt`.

The guided path checks Node.js 22+, npx, Tailscale, and the platform's virtualization prerequisite. On macOS it offers Homebrew installation of missing Node or the Tailscale application when Homebrew is available. On Linux it offers Node installation through an existing mise installation and Tailscale installation through the official HTTPS installer with sudo. Otherwise it prints the official download link. Installation can require approval, sign-in, a PATH update, or another login; rerun setup after completing that step. `--skip-deps` disables installation offers. Starting with `npx` already requires Node/npm to be installed.

Setup reads the Tailscale node's DNS name and checks its existing Serve/Funnel mappings without publishing an endpoint. Public HTTPS **443** is the default. This is separate from the proxy's OS-selected loopback port: Labby does not need to bind local port 443 or run as root. A collision preserves the existing mapping and stops setup. Use another Tailscale node/public endpoint, or explicitly try `--port 8443` or `--port 10000`; those ports are supported by Tailscale, but 8443 failed ChatGPT discovery in our qualification and 10000 was not tested.

The callback is printed before credentials are requested. Setup attempts to open Google Cloud, with a printed URL as fallback; `--no-browser` suppresses opening it. Complete Branding and Audience, add your Google account as a test user if needed, create a **Web application** client, and paste the exact callback into **Authorized redirect URIs**. Paste the resulting credentials into setup's prompts.

OAuth configuration and token encryption keys persist in `LABBY_HOME` (normally `~/.labby`); no gateway daemon is installed. Setup saves Funnel/OAuth proxy preferences and adds `microsandbox-mcp@0.7.6` through npx to `.mcp.json`, preserving other servers and any existing customized Microsandbox entry. Keep npm optional dependencies enabled: the adapter's supported platform package supplies the native runtime. macOS uses the system hypervisor; Linux requires usable `/dev/kvm`. Labby cannot install missing CPU virtualization support.

Finally, accept **Start the proxy now**, or run:

```bash
npx -y @dinglebear/labby proxy
```

Keep the terminal open. In ChatGPT Developer mode, add an OAuth app using the printed MCP URL, sign in with Google, and ask it to run `runtime_check` before creating a sandbox. The Microsandbox server is an upstream of Labby; ChatGPT connects to Labby's protected public endpoint. A dry run does not install dependencies, open a browser, save configuration, or publish Funnel; Tailscale must already be installed and signed in to derive the callback. Run `labby setup --chatgpt --dry-run` before registering a Google client. The preview reports missing credential environment names without requesting or displaying secrets; it does not claim authentication or runtime readiness. Actual setup still requires the provider credentials and admin identity.

## Google OAuth and ChatGPT web

On macOS and Linux, guided client setup connects local MCP applications such as
Codex through Labby's stdio bridge and reuses the saved CLI sign-in, including
OAuth sessions. After guided client setup has saved the gateway connection in
the installation's protected `.env`, use
`labby setup clients connect --clients codex` to register the bridge separately.
The saved connection and OAuth sign-in must use the same installation root.
`auth login` alone only creates the OAuth profile; use the explicit `--server`
MCP entry in the guide below when no saved connection exists.
Credentials stay in the protected Labby installation; the application does not
need another OAuth login. The bridge refreshes the saved grant and respects
replacement and logout. `--connection oauth` explicitly selects a direct HTTP
entry with a separate application-owned OAuth grant instead. See
[shared CLI sign-in](../design/REMOTE_GATEWAY_TARGET.md#share-the-cli-sign-in-with-a-local-mcp-client).

Direct `labby setup --role server` prepares authentication in `LABBY_HOME` by
default, without installing or starting a daemon. Use `--deployment native`
to install a managed server. Bare interactive `labby setup`
offers ChatGPT sandbox setup, an existing gateway connection, or a managed
native gateway. The one-line installer explicitly selects native deployment when
server installation is requested.

Labby's supported ChatGPT web connection requires the server to run in OAuth mode and to have a publicly reachable HTTPS origin. A bearer-only Labby server is appropriate for local or explicitly token-configured CLI clients, but it is not the supported ChatGPT web connection path.

For Google OAuth, choose the final public Labby origin before creating provider credentials. If the public origin is `https://labby.example.com`, Labby's Google callback is exactly:

```text
https://labby.example.com/auth/google/callback
```

Configure Google in this order:

1. Open the project in Google Auth Platform and complete the Branding page with the application name and support/contact information.
2. Choose the Audience appropriate for the deployment. For an External application that is still in testing, add the Google accounts that must be able to sign in as test users.
3. Under Clients, create an OAuth 2.0 client of type **Web application**.
4. Add the exact Labby callback URL above to **Authorized redirect URIs**. Do not add a wildcard, path variant, query string, or trailing slash after `callback`.
5. Copy the generated Client ID and Client secret. Treat the secret as a credential and do not put it in `config.toml`, shell history, or documentation.
6. Use the Google scopes Labby expects: `openid`, `email`, and `profile` (the defaults).
7. Start Labby setup and select Google OAuth. Interactive setup now prints the exact redirect URI before asking for the provider credentials.

Interactive setup:

```bash
labby setup
# workflow: Install a managed Labby gateway
# authentication: OAuth + bearer break-glass
# OAuth provider: Google
# public URL: https://labby.example.com
```

Unattended setup keeps provider secrets in environment variables rather than command-line arguments:

```bash
export LABBY_GOOGLE_CLIENT_ID='...apps.googleusercontent.com'
export LABBY_GOOGLE_CLIENT_SECRET='...'
export LABBY_AUTH_ADMIN_EMAIL='operator@example.com'

labby setup \
  --role server \
  --auth both \
  --oauth google \
  --public-url https://labby.example.com \
  --yes
```

The configured admin email must be the verified Google identity that should receive the initial administrative scope. Labby generates the remaining local OAuth encryption material during setup. Google access and refresh tokens remain server-side.

After the service is reachable through HTTPS, verify discovery before adding ChatGPT:

```bash
curl -fsS https://labby.example.com/.well-known/oauth-authorization-server
curl -fsS https://labby.example.com/.well-known/oauth-protected-resource
curl -i https://labby.example.com/mcp
```

An unauthenticated `/mcp` request should challenge the caller and point it at Labby's OAuth resource metadata. The reverse proxy must pass the OAuth discovery endpoints and `POST /register`, `/authorize`, `/token`, and `/mcp` to Labby. A WAF or proxy that blocks dynamic client registration can make ChatGPT discovery appear to work while authorization fails; use the DCR diagnostics in [OAuth](../runtime/OAUTH.md) when that happens.

In ChatGPT web, create a custom MCP app in the workspace's developer/app settings, use `https://labby.example.com/mcp` as the MCP endpoint, select OAuth, scan tools, and complete the Google authorization flow. Availability and exact ChatGPT UI labels are workspace/plan dependent and may change; Labby's durable requirement is OAuth plus the public HTTPS `/mcp` endpoint.

## Running update preparation

Use the local operator CLI to verify an official release without changing the
binary a running gateway or its supervisor uses:

```bash
labby host update --stage --version vMAJOR.MINOR.PATCH
labby host update --rolling --version vMAJOR.MINOR.PATCH
```

Choose the existing release channel with `--channel stable` or `--channel dev`.
The operator may specify the actual executable directory with `--install-dir`.
The standard verified installer downloads the exact release, checks its
provenance and checksum, and runs its version probe in a private staging
directory. It skips first-run setup. The current executable, receipt and channel
remain unchanged. Exactly one candidate is retained at
`<install-dir>/.labby-rolling-stage`; its recorded digest is bound to the prior
installed binary. The same candidate can be inspected again without another
download. A different release or prior installation is refused until the
operator explicitly removes the retained staging directory.

`--rolling` also requests reversible preparation over the private local
installation's authenticated operator control socket. A busy, unknown, or
unsupported observation defers activation; the CLI releases any reversible
prepare lease. It never stops the server or replays work to another process.
The existing full gateway does not yet have complete admission and quiescence
proof for every detached runtime, nor a validated ready-candidate quarantine and
durable state rollback contract. **This is update preparation, not an active-active
or zero-downtime rolling restart.** No running topology is automatically
activated by this preparation command until those proofs are implemented.
The explicit `--rolling --activate` option is capability-gated and currently
returns a deferred result without attempting stop or activation. A pending
rolling transaction blocks ordinary installer changes until the operator
resolves it; do not bypass the guard or restore after uncertain admission.
See [the single-master handoff requirements](../design/ROLLING_UPDATES.md).

Keep using explicit planned maintenance for activation: finish existing work,
stop the supervisor, and use the supported offline durable-state export and
verify commands before installing or restarting a verified release. The
installation lifecycle lock permits only one master at a time. Retain the
verified old binary and backup until the candidate is proven healthy; a binary
rollback alone does not undo database migrations. Do not restore a backup after
a candidate has accepted new work without reviewing the new writes. Existing
clients may need to reconnect. No backup, restart or restore is performed by
preparation alone.

## macOS server and automatic updates

On Apple Silicon, the persistent server can own its update schedule. This uses
one per-user LaunchAgent for both the server and its daily update check.

After installing the Labby binary, run this command from a trusted repository
checkout. You do not need to install GitHub CLI (`gh`) first:

```bash
LABBY_SERVICE_AUTO_UPDATE=1 bash scripts/install-macos-service.sh install
bash scripts/install-macos-service.sh status
```

The installer enables `labby serve --auto-update`, preserves a stable `LABBY_HOME`
(default `~/.labby`), and records the executable search path. An update looks for
GitHub CLI there and follows [Release verification](#release-verification).
After the server passes its health check, it removes `net.labby.auto-update`, the
standalone updater job. Existing user configuration and durable state remain in
`LABBY_HOME`. If startup or the scheduler handoff fails, the installer removes
the new combined service and restores the prior service state.

`install` and `restart` succeed only when the launchd job itself answers
`/health`: the process ID in the response must be the job's process or one of its
children. If another program answers on the port, for example a Labby server
started by hand, the command fails and names the address. Stop that program or
set `LABBY_SERVICE_PORT`. `LABBY_SERVICE_HOST` accepts an IPv6 address such as
`::1` with or without brackets. A wildcard bind (`0.0.0.0` or `::`) is checked
over loopback.

The server checks 60 seconds after startup and then every 24 hours. An unsuccessful
check leaves the server running until the next check. Installation has a 15-minute
deadline. Stopping the server cancels an in-flight installer before another update
can start. The next automatic check recovers any interrupted activation offline
before reading the installed version or contacting the release service. A dry run
reports required recovery without changing the installation.
The existing automatic update mode replaces the executable atomically after
verification, then stops the server for a supervised restart. Long-lived
connections must reconnect. This behavior is unchanged unless the operator
explicitly selects `serve --auto-update --stage-updates`. In that mode a newer
release is staged separately and an interrupted live activation requires
operator recovery; the running binary and server remain unchanged.

Server and updater messages use `~/.labby/serve.log` and `~/.labby/serve.error.log`
(or the configured `LABBY_STATE_DIR`). The existing verified installer retains
its rollback receipt under `<install-dir>/.labby-install/`. Manual, automatic,
and direct installer entry points share one process-level transaction lock. The
installer flushes each activation boundary before advancing the journal and
retains only the current and immediately previous verified executable artifacts.
If a write fails, for example on a full disk, or the new executable does not run
on the host, the installer exits with an error and keeps the installed version
and its rollback copy. If it is stopped by Ctrl-C,
a hangup or `SIGTERM`, it removes its temporary files and releases the lock first.
If it is killed or the machine stops, the next installer run reclaims the lock: at
once when its owner is gone, or after ten minutes when the lock names no owner. If
an installer still reports another installation and none is running, remove the lock
directory named in the message.

To disable automatic updates while keeping the server:

```bash
LABBY_SERVICE_AUTO_UPDATE=0 bash scripts/install-macos-service.sh install
```

Automatic updates are opt-in. Without `LABBY_SERVICE_AUTO_UPDATE=1`, installation
does not enable them. Run `serve --auto-update` only under a supervisor configured
to restart the process after a successful exit. It is unsupported for stdio MCP.
Add `--stage-updates` to opt into non-disruptive staging rather than installation
and restart (or set both `LABBY_SERVICE_AUTO_UPDATE=1` and
`LABBY_SERVICE_STAGE_UPDATES=1` when installing the macOS LaunchAgent); activation of a staged candidate remains a planned maintenance step.

For CLI-only installations, `labby host update auto enable` installs a separate
daily LaunchAgent instead. Use `labby host update auto disable` to remove it.
macOS can retain old labels in Login Items after their LaunchAgent files are removed;
the remaining service files determine what can start at login.

## Safety Model

Read-only discovery actions such as `check`, `help`, `schema`, and `schema.get` do not require destructive confirmation. Administrative scope and destructive classification are independent; each setup action uses its shared catalog metadata.

Local host mutations are additionally constrained by the product's local-action policy. Surface adapters must use the shared setup dispatcher rather than reimplementing setup behavior.

### Config validation

`setup check` and `setup repair` include a blocking `lab_home` check. It fails when the state root is missing, is not a directory, or lies in a directory that `labby serve` refuses for state, and names the path and the reason. `setup repair` creates a missing root, but never a refused one. See [Files and precedence](../runtime/CONFIG.md#files-and-precedence).

`setup check` and `setup repair` include a blocking `config` check. It loads `config.toml` through the same loader as `labby serve` and runs the startup validations that can stop serve or start it with a subsystem unavailable: the gateway's own validation of upstreams, Loadouts and protected routes, `[openapi]` specs, the authentication settings from `config.toml` and `.env`, the `[artifacts.private_hosts]` policy, `[[artifacts.sources]]` admission, and Skill Library import adapter construction. It starts no listeners and makes no network calls. Adapter staging uses a temporary directory, never `LABBY_HOME`. On failure, `message` lists each problem as `fatal [<code>]: <error chain>` (serve exits) or `degraded [<code>]: <error chain>` (serve starts with Artifact services unavailable, or with the named `[[artifacts.sources]]` entry disabled, for example because its `pinned_addresses` are not authorized for its host). `doctor system.checks` reports the same validation as `capability:<code>` findings, or `capability:startup_config` when it passes; see [Doctor](./DOCTOR.md#configuration-codes).

### Secrets file permissions

`setup repair` creates a missing `.env` with mode `0600`. On Unix, `setup check` and `setup repair` report the `env_file` check as an advisory failure when group or other users have any access to an existing `.env`; `message` gives its mode, and the exit status does not change. Repair creates only what is missing, so it does not change the mode of an existing file: run `chmod 600` on it. `labby serve` also restores `0600` on `.env` and its backups when it starts. `doctor system.checks` reports the same condition as `config:installation-root/.env:permissions`.

Commands that use the installation read `.env` at startup. When it cannot be read, for example because a container bind mount left a directory in its place, the command exits with status 2 and an error that names the path.

### Startup files

`setup check` and the check phase of `setup repair` include a `state_files` check: the read-only `state:<file>` findings of `doctor system.checks`. It is blocking when `labby serve` would refuse to start or never become ready, and advisory when one feature would be off.

### Access-store projection

`setup check` and the check phase of `setup repair` include an `access_store` check derived from the same read-only health inspection as `doctor access.check`:

- `ready` passes.
- `missing` and `uninitialized` are advisory while access enforcement is disabled; the operator must use the explicit owner-bootstrap workflow before enabling enforcement.
- `migration_required` (a valid store of an older schema) is advisory too. The message names `labby state access migrate` and both schema versions; owner bootstrap does not apply.
- `insecure`, `corrupt`, `newer_schema`, `locked`, `read_only`, and `unavailable` are blocking failures.

`setup repair` never creates, migrates, bootstraps, chmods, checkpoints, or repairs `access.db` or its SQLite sidecars. Access-store recovery requires an explicit access-control workflow so setup repair cannot silently change authorization state or ownership.

Access-bootstrap proof, credential, identity, and journal files are bounded to
1 MiB each. Reads verify private ownership, file type, and hard-link count before
loading content. Windows publication applies the owner-only policy before writing
bytes and publishes the completed file without overwriting an existing artifact.
Recovery verifies the content digest plus the full file and parent-directory
identities before deleting through the verified Windows handle. Junctions,
alternate data streams, replaced files/parents, and inherited or foreign access
rules on files are refused; no pathname-delete fallback is used. New bootstrap
directories are made private. Existing parent directories may inherit rules,
but their owner and all write/delete-child/ACL-change authority must be limited
to the current user, Windows SYSTEM, or local Administrators. Unsafe existing
parents are refused without rewriting their permissions. Windows files are flushed
before atomic publication, but the platform does not provide the Unix parent
directory synchronization guarantee through the portable filesystem API.

## Main Action Families

| Family | Examples |
| --- | --- |
| Bootstrap and repair | `bootstrap`, `check`, `repair`, `finalize` |
| Draft configuration | `draft.get`, `draft.set`, `draft.commit`, `draft.discard` |
| Settings | `settings.state`, `settings.schema`, `settings.env_schema`, `settings.update`, `settings.env.update`, `settings.config.update` |
| Proxy | `proxy.configure` |
| Setup state | `state` |

Claude Code plugin lifecycle and plugin-hook compatibility actions are retired.
The checked-in Claude plugin is a client connection package only; it does not
configure or repair the Labby server host. Capability-affecting configuration
problems are surfaced through `doctor capabilities.status`, Doctor, and the
global admin warning surface.

### First-use checks

`readiness.state` reports five required checks for the signed-in owner:
`gateway_authenticated`, `agent_provider`, `agent_run`, `selected_clients`, and
`mcp_tool_call`. Each verified result is bound to the configuration it was
earned under, so a relevant change asks for a new check. `selected_clients` can
be deferred when no external client is selected.

`mcp_tool_call` is earned on a server's **Catalog** tab in Gateway, under **Verify a
tool call**. The page uses two administrator-only HTTP actions:

1. `mcp.verification.tools` lists the exposed tools of one named upstream that
   declare read-only, non-destructive behavior and take supported scalar
   inputs. The caller sends the upstream name and the endpoint it reviewed.
   Each tool carries a review fingerprint covering its schema, description,
   annotations, and catalog publication.
2. `mcp.verification.call` makes one approved call with that same fingerprint.
   Labby rechecks the endpoint, exposure, schema, caller authorization, and
   catalog publication before dispatch, and rejects configuration or runtime
   changes during the call.

A call has a 10-second deadline, an 8 KiB input limit, and a 16 KiB response
limit. Only a completed, non-error result counts. The response names the
tool and its response size; tool output is neither returned nor stored. Server annotations
are hints, not trust decisions, so the caller approves the named tool, its
inputs, and its destination.

## CLI

`labby setup` is the supported operator entrypoint. Use `labby setup --help` and the generated [CLI help](../generated/cli-help.md) for the exact current command grammar.

Bare interactive `labby setup` offers three workflows: connect ChatGPT to local
sandboxes, connect to an existing Labby gateway, or install a managed Labby gateway. The managed choice selects native
deployment. Explicit `--role server` without `--deployment` saves authentication
and configuration only; it does not install or start a service. Select
`--deployment native` for managed native installation. Native loopback setup
prefers `127.0.0.1:8765`; a fresh configuration automatically selects an
OS-assigned port if that port is occupied. Setup persists and reports the
selected port. Existing configuration keeps its recorded port, and explicit
port choices remain authoritative.
Server authentication topology is selected independently from the OAuth provider: `--auth bearer` uses only the generated static credential, `--auth oauth` uses OAuth without a static bearer, and `--auth both` uses OAuth plus a generated static bearer break-glass credential. OAuth then selects exactly one inbound provider with `--oauth google|authelia`; Google and Authelia are alternatives, not simultaneous providers. Provider configuration requires credentials, a bootstrap admin email, and a public URL. Existing invocations that pass `--oauth google|authelia` without `--auth` retain the historical OAuth + bearer behavior for compatibility. Switching a server back to bearer-only setup clears the inactive OAuth provider, bootstrap-admin, and provider client credential entries from the protected `.env`.

Choosing another sign-in clears every setting of the providers it does not use,
not only their credentials. That covers Google, Authelia, Linear and generic
OpenID Connect (`oidc`), so setup can also move a server away from a provider it
does not configure itself. Cleared variables stay in `.env` as blank entries,
which also override a value in `config.toml`. Setup keeps the settings of the
chosen provider, `LABBY_PUBLIC_URL` and the variables of other features. It also
keeps a provider variable that `config.toml` names, for example in an upstream
with `client_secret_env = "LABBY_GOOGLE_CLIENT_SECRET"`.

The previous file, with the old values, stays beside `.env` as an owner-only
`.env.bak.*` backup; Labby keeps at most the 10 newest. Delete those if the old
credentials must not stay on the host. `--dry-run` prints the chosen setup and
clears nothing.

Client setup saves the selected gateway URL and uses browser OAuth or a bearer
token. It saves the connection only after the browser sign-in succeeds, so a
failed attempt leaves the previous settings unchanged.

A saved `LABBY_MCP_HTTP_TOKEN` belongs to one server. Client setup takes a bearer
token from the caller's environment or the prompt, and reuses the one saved in
`.env` only for the server it was saved for. One `.env` cannot hold both a local
server's token and a different token for another gateway: client setup refuses to
replace a local server's token, configuration-only server setup refuses a file
that connects to another server, and `labby serve` does not save a generated
token there. Use a separate `LABBY_HOME` for each. A managed native installation
instead moves the local connection to the installed server.

`--public-url` must be a full `https://` or `http://` URL. OAuth additionally
requires HTTPS except for a loopback address. Setup checks it before it writes
anything, and names the key and file when a saved URL is invalid.

For a fresh bearer-only server, explicit setup creates the durable first owner
for its static credential, with or without `--deployment`. A Labby that is already
running sees its owner after a restart. Setup preserves an existing owner and refuses a blocked
access store. OAuth deployments retain their authenticated owner-bootstrap flow.
Bearer-only setup refuses when `LABBY_AUTH_MODE=oauth` is in its own environment.
It cannot see a value that only the server's service or container sets, so do not
run it on such a server: the token would become the owner instead of the person
who signs in.
Browser token sign-in exchanges the configured bearer for an HttpOnly session
cookie; the bearer is not retained by the browser, and restarting Labby invalidates
those derived sessions. Mixed browser identities must be signed out before
switching authentication methods. Browser token sign-in is offered only over
HTTPS or a direct loopback connection: a bearer-only server reached over plain
HTTP from another host, or through a reverse proxy that does not terminate TLS,
does not show the token form and refuses the exchange with `forbidden`. When a
TLS-terminating proxy fronts Labby, set `LABBY_PUBLIC_URL=https://labby.example.com`
so the exchange is accepted behind it. Bearer tokens presented directly in the
`Authorization` header by CLI and MCP clients are unaffected.

When local setup opens the browser, its link signs in without the bearer. The
link lasts 60 seconds and works once. It also works in a tab that already shows
the sign-in screen. That screen removes the link's secret from the address bar
before it redeems the link. A refused link shows an error; run setup again for a
new one. A tab that is already signed in removes the secret as well, does not
redeem the link, and stays signed in as it was.

`labby setup --role server --advanced` asks for the listen address and port. The
answers it offers are the ones saved in `LABBY_HOME`. With `--deployment native`
on Linux they are the defaults, because an ordinary user cannot read the
service's files. An address that is neither an IP address nor a host name is
refused before anything is saved.

Run setup as your ordinary user. Native Linux setup requests elevation for the
service portion.
OAuth client setup requires a browser; `--no-browser` rejects that combination
before changing configuration. A bearer client can be configured without a browser.
`--server-url` takes an https address, or plain http for a Labby on this
computer, such as `http://127.0.0.1:8765`. Browser sign-in needs https, so setup
uses the bearer token there.

```bash
# Inspect a native bearer-only server setup without changing host state.
labby setup --role server --deployment native --auth bearer --oauth none --yes --dry-run

# Inspect OAuth-only Google setup. Provider credentials remain in protected env vars.
labby setup --role server --auth oauth --oauth google --public-url https://labby.example.com --yes --dry-run

# Preserve OAuth plus the generated static bearer break-glass credential.
labby setup --role server --auth both --oauth authelia --public-url https://labby.example.com --yes --dry-run

# Connect this machine to an existing OAuth gateway.
labby setup --role client --server-url https://labby.example.com --oauth google --yes

# Connect to a Labby on this computer. LABBY_MCP_HTTP_TOKEN holds its token.
labby setup --role client --server-url http://127.0.0.1:8765 --oauth none --yes

# Inspect first-run and draft state without running onboarding.
labby setup state --json
```

The legacy `labby setup wizard` command, `--mode` and `--smoke` flags, and
`/setup` web page have been removed. Use `labby setup` for guided onboarding,
`labby setup state --json` for its read-only snapshot, and the operator UI's
Settings pages for ongoing configuration. `--no-setup` and `LABBY_SKIP_SETUP=1`
still skip onboarding; `--no-browser` remains supported for bearer clients.

Edits on the Core, Surfaces, Features, Authentication and Advanced Settings
pages that are not saved yet stay in the browser tab when you open another page,
and are marked **Unsaved changes** when you come back. A setting that changed on
the server meanwhile names its new value beside your edit. Unsaved edits are
kept only in the tab's memory, for the signed-in person, and never in browser
storage, so closing or reloading the tab loses them. The browser asks first
while the page with the edits is open, not when you are on another page. A typed
secret is not kept when you leave the page.

The desktop app has been removed, along with `--desktop` and the
`/auth/desktop/*` sign-in routes that only it used. Setup still accepts
`--no-desktop` and ignores it, so older installers keep working. A copy that is
already installed can no longer sign in; delete it by hand:

- Linux: `~/.local/bin/labby-desktop`,
  `~/.local/share/applications/labby.desktop` and
  `~/.config/tv.tootie.labby.desktop`
- macOS: `~/Applications/Labby.app` and
  `~/Library/Application Support/tv.tootie.labby.desktop`

The Linux/macOS release installer invokes this same setup flow after verifying
and installing the binary. This contract requires an installer-bearing release that includes the first-run role interface; public `v1.13.3` predates it and rejects `labby setup --role ...`. Unattended callers must select `LABBY_SETUP_ROLE`;
other shell options include `LABBY_SETUP_DEPLOYMENT`, `LABBY_SETUP_HOST`,
`LABBY_SETUP_PORT`, `LABBY_SETUP_SERVER_URL`, `LABBY_SETUP_PUBLIC_URL`,
`LABBY_SETUP_AUTH`, `LABBY_SETUP_OAUTH`, and
`LABBY_SETUP_NO_BROWSER`.
Provider/client secrets use the normal credential environment variables, not
command-line arguments. Set `LABBY_INSTALL_NO_SETUP=1` to install only the binary.
Updates set this flag automatically so they cannot restart onboarding.

### Release verification

The Linux/macOS release installer, `labby host update`, and both macOS automatic
update jobs verify a release in the same way:

- GitHub CLI does not have to be installed. The installer uses an installed `gh`
  2.102.0 or newer. If `gh` is missing or older, such as the `gh 2.46.0` that
  Ubuntu 26.04 packages, it downloads pinned 2.102.0, checks its SHA-256, and
  runs it from a private temporary directory. On macOS this also uses `unzip`,
  which is part of the system.
- A release that publishes an `<archive>.sigstore.jsonl` bundle needs no GitHub
  account.
- An older release without that bundle needs an authenticated GitHub CLI. Without
  a login the installer stops before it downloads the archive and keeps the
  installed version. Automatic updates do not receive `GH_TOKEN` from your shell,
  so sign in with `gh auth login` as the user that runs the job.

## Related Docs

- [Configuration](../runtime/CONFIG.md)
- [Environment](../runtime/ENV.md)
- [Host gateway runtime](../runtime/HOST_GATEWAY.md)
- [Gateway host runtime](../runtime/HOST_GATEWAY.md)
- [Plugins](../PLUGINS.md)
- [Service model](../dev/SERVICES.md)
