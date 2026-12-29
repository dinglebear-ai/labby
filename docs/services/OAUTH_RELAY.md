---
title: "OAuth Relay Service"
created: "2026-12-29"
updated: "2026-12-29"
---

# OAuth Relay Service

The `oauth_relay` service lists, checks, and changes the machines Labby can
pass an OAuth sign-in callback on to. It backs **Settings › OAuth relay** in the
web UI. Every action except `help` and `schema` requires `lab:admin`: a relay
machine receives one-time sign-in codes.

A relay is needed when the browser and the program that signs in run on
different machines and the program waits for its callback on its own loopback
address, as over SSH. Sign-ins to upstream servers from Labby itself need none.
[OAuth and authentication](../runtime/OAUTH.md#public-callback-relay) owns the
relay's transport rules, and the generated
[action catalog](../generated/action-catalog.md) the exact action schema.

| Action | Effect |
| --- | --- |
| `oauth_relay.list` | Every machine with its source, target, callback address, and whether it is on |
| `oauth_relay.check` | Whether one machine's target answers |
| `oauth_relay.add` | Registers a machine; a name that is taken is refused with `conflict` |
| `oauth_relay.update` | Changes a machine's target or description and leaves it on or off |
| `oauth_relay.enable`, `oauth_relay.disable` | Turns a machine on, or off without forgetting it |
| `oauth_relay.remove` | Removes a machine (destructive) |

## Two sources

`source` says where a machine is set:

- `registry`: the public callback relay, stored in
  `~/.labby/oauth-public-relay/registry.json`. The actions above change it, and
  the running server uses a change at once. The first machine needs no restart
  either.
- `config`: `[oauth.machines]` in `config.toml`, the named targets of
  `labby auth relay local`. They are listed and can be checked, and are changed
  in the file.

A check without `source` takes the registered machine of that name, or else the
one in `config.toml`.

`callback_url` is the redirect address to give the client. It is built on
Labby's public URL (`LABBY_PUBLIC_URL` or `[public_urls].app`) and left out when
that is not set, and for a `config` machine, whose callback arrives on the
browser's own machine. A target that carries credentials is never returned, and
a query or fragment is cut off.

## Targets

Select a machine under **Settings › OAuth relay** to fill in its name and
Tailscale address. Review the name before saving because it becomes part of
the callback path. The picker uses the `setup` action `settings.suggest` with
key `oauth_relay.target`. Use `labby config choices oauth_relay.target` for
the same list. Public relay targets require port 38935.

`target` takes the machine's Tailscale IP, and Labby makes
`http://<ip>:38935/callback/<machine_id>` of it. It also takes that URL in full.
Both pass the registry's validation, which accepts nothing outside
`100.64.0.0/10`.

A change starts from the registry file, so what `labby auth relay registry`
wrote meanwhile is kept. A registry file that cannot be read is never
overwritten.

## What a check tells

A check opens a TCP connection to the target and closes it. It sends no request,
because the program that waits there would take one for its callback.

| `status` | Meaning |
| --- | --- |
| `answering` | Something accepted the connection |
| `not_listening` | The machine is up and nothing listens on the port, which is normal while no sign-in is waiting there |
| `unreachable` | The machine did not answer in time or cannot be reached |

## Surfaces

- MCP: the `oauth_relay` tool.
- HTTP: `POST /v1/oauth_relay`, mounted only when API authentication is
  configured. The older REST routes under `/v1/oauth/relay` remain.
- CLI: `labby auth relay registry`, whose `list` and `check` use this service.
  The CLI works on the files of the machine it runs on, and its changes report
  `restart_required: true`.
