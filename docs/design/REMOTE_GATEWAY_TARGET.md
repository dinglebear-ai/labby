---
title: "Remote Gateway Target Resolution"
created: "2026-08-15"
updated: "2027-01-02"
---

# Remote Gateway Target Resolution

The `labby` command can work on this machine or on a Labby somewhere else. This page explains how it picks one, and why it never quietly falls back to the local one.

## Problem

Labby can run as a local daemon or as a thin client of an existing daemon. The
Labby plugin already supplied `CLAUDE_PLUGIN_OPTION_SERVER_URL` to its MCP
transport, and setup used that value for connectivity checks. Gateway CLI and
stdio daemon discovery previously did not consume it. When their opportunistic
probe failed, they could create a local gateway view and read another
`config.toml`, contradicting the connected daemon and Code Mode catalog.

## Required behavior

- Explicit CLI `--server URL` or `--context NAME` selection takes precedence over
  environment targets on supported daemon-backed commands. The selectors are
  mutually exclusive. A saved default context is used only when neither a call selector nor an environment target is present. Contexts are
  non-secret entries in the existing host config, not another credential store.
- Treat a non-empty `CLAUDE_PLUGIN_OPTION_SERVER_URL` as an explicit remote
  Labby daemon target for plugin-launched processes.
- Add `LABBY_SERVER_URL` as the product-owned equivalent for ordinary CLI and
  stdio clients. The plugin option has precedence when both are present because
  it is the call-scoped user choice.
- Normalize explicit targets to a daemon base URL. Accept an origin/base URL or
  a URL ending in `/mcp`; strip only the terminal `/mcp` path. Reject userinfo,
  query strings, fragments, unsupported schemes, and non-loopback plaintext
  HTTP.
- Preserve `LABBY_MCP_GATEWAY_URL` and `LABBY_PUBLIC_URL` as opportunistic
  compatibility discovery candidates. They retain their existing daemon-side
  meanings and do not become aliases for the new explicit client target.
- When an explicit remote target is configured, gateway CLI and stdio startup
  must either use that daemon or return a structured, actionable error. They
  must not fall back to a local `config.toml`.
- When no explicit target is configured, preserve the existing local-bind and
  public-URL probes followed by standalone local fallback.
- Bind credentials to the target authority: the plugin target uses only
  `CLAUDE_PLUGIN_OPTION_API_TOKEN`, while `LABBY_SERVER_URL` and opportunistic
  discovery use `LABBY_MCP_HTTP_TOKEN`. When the explicit operator target has
  no token override, it may use the OAuth session created by `labby auth login` for
  that exact destination. Explicit CLI/context targets also use their saved
  destination-bound OAuth session and never borrow either environment token. For CLI
  commands, a `LABBY_MCP_HTTP_TOKEN` that only the installation's `.env` holds
  yields to a session saved for the exact address in use, whether
  `LABBY_SERVER_URL` names it or opportunistic discovery finds it there; among
  discovered addresses, one with a usable session comes first. A token exported
  by the caller still wins. Saved sessions never add a target and are not
  available to plugin-selected targets or to stdio MCP that discovered its
  daemon. Never let a call-scoped target
  inherit the ambient product token, and never send either token to a
  different origin after a redirect.
  The shared remote client must use `reqwest::redirect::Policy::none()` for
  health, identity, dispatch, and MCP initialization requests.
- Build health, action, dispatch, and MCP endpoints with `Url::join`; raw URL
  string concatenation is prohibited.
- Explicit authority survives successful detection: later authentication,
  response decoding, dispatch, MCP initialization, or Code Mode failures must
  be returned to the caller and must never trigger local execution.
- Bound the complete opportunistic discovery attempt and MCP initialization so
  stale or half-alive endpoints cannot stall one-shot commands or stdio startup
  indefinitely.
- Classify probe failures by stage using existing stable error kinds. Emit one
  sanitized terminal probe event with source name, origin, elapsed time, and
  kind; never log the raw environment value.
- Human and JSON errors must identify the configured endpoint without revealing
  credentials or tokens and must explain that local fallback was intentionally
  suppressed.
- The same resolver must be used by gateway CLI commands and stdio thin-client
  startup so those surfaces cannot drift again.

## Non-goals

- Do not merge daemon bind configuration (`mcp.host` / `mcp.port`) with client
  target configuration.
- Do not change the persisted upstream schema or migrate either existing
  `config.toml` automatically.
- Do not make `LABBY_PUBLIC_URL` fail closed; it remains both daemon metadata
  and an opportunistic compatibility candidate.
- CLI selectors apply only to supported daemon-backed adapters. They must not
  turn local host administration into implicit remote operations; unsupported
  explicit selectors fail before dispatch.
- Do not add response-source metadata to every gateway action envelope; clear
  routing failures and regression coverage are sufficient for this repair.
- Do not add concurrent public probing, global client caching, metrics,
  certificate pinning, persisted target-scoped token storage, or private-network
  allowlists in this repair.

## Acceptance criteria

1. A plugin-launched `labby server get tidewave` reaches the configured remote
   daemon even if the calling user's XDG config omits Tidewave.
2. An unreachable explicit target produces a structured error and does not
   instantiate or read the local gateway manager.
3. With no explicit target, bootstrap/offline local fallback behaves exactly as
   it does today.
4. `LABBY_SERVER_URL` and `CLAUDE_PLUGIN_OPTION_SERVER_URL` share validation,
   normalization, redaction, probing, and dispatch behavior.
5. Targeted tests, all-features checks, lint, and generated-doc checks pass.
6. Redirects are not followed, post-detection explicit failures never run
   locally, overall discovery is bounded, and stalled MCP initialization fails
   within its configured startup timeout.

## Share the CLI sign-in with a local MCP client

A client running on the same host and account can launch Labby's stdio bridge
and reuse the encrypted session from `labby auth login --server https://lab.example`.
For example, configure Codex with:

```toml
[mcp_servers.lab]
command = "labby"
args = ["--server", "https://lab.example", "--no-input", "--quiet", "mcp"]
```

On macOS and Linux, setup uses the same shared sign-in by default. Once guided
client setup has saved the gateway connection in the installation's protected
`.env`, run `labby setup clients connect --clients codex` to register the installed
Labby bridge. Use the same installation root as the CLI sign-in. `auth login`
alone does not create that saved connection; the explicit `--server` MCP entry
above also works without it. The setup configuration binds the gateway and root without
copying credentials into Codex. Guided client setup selects this bridge too.

The explicit destination binds the connection to that server's saved session.
When the server advertises native callback polling and dynamic registration,
initial CLI sign-in uses a server-hosted callback. Open its authorization URL in
your browser and leave the CLI running; it retrieves the authorization code over
HTTPS and completes the PKCE exchange without an SSH tunnel or pasted callback.
Tokens remain in the CLI's encrypted store. Explicit client registrations retain
their registered callback behavior.

The bridge reads and refreshes that grant during the MCP session, using the
same profile lock as CLI sign-in, refresh, and logout. It never opens a browser
implicitly. Run the explicit login command again if the grant is revoked.
Each connection stays bound to its original sign-in. Replacing that sign-in or
logging out stops the connection from using the old grant, even when encrypted
credential cleanup is deferred; a new connection reads the active profile.
Both processes must use the same Labby installation root (`LABBY_HOME` when
set). Credentials remain in Labby's encrypted store; no bearer is placed in the
MCP client configuration.

A direct HTTP MCP entry using `url = "https://lab.example/mcp"` instead makes
the MCP client own a separate OAuth grant and callback flow. A browser's
existing provider session can shorten consent, but does not share that grant
with the CLI. Select `--connection oauth` explicitly in client setup to use that
separate client-owned flow. The stdio entry needs no `codex mcp login lab` step.
