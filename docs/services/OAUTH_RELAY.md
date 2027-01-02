---
title: "Pass sign-ins on to another machine"
created: "2026-12-29"
updated: "2027-01-02"
---

# Pass sign-ins on to another machine

When you sign in to something, the browser is sent back to the program that asked for it. If
that program runs on another machine, for example over SSH, the browser can't reach it. Labby
can take the browser's answer and pass it on. This is called a relay.

The `oauth_relay` service lists, checks and changes the machines that Labby passes sign-ins on to. In
the web page it is **Settings › OAuth relay**. You need admin access (`lab:admin`), because these
machines receive one-time sign-in codes. Only `help` and `schema` work without it.

You don't need it when Labby itself signs in to one of your servers.
[Sign-in with OAuth](../runtime/OAUTH.md#public-callback-relay) has the rules for what is passed on,
and the [action list](../generated/action-catalog.md) the exact fields.

| Action | What it does |
| --- | --- |
| `oauth_relay.list` | Every machine with its source, target, the address for the browser, and whether it is on |
| `oauth_relay.check` | Whether one machine's target answers |
| `oauth_relay.add` | Adds a machine. A name that is taken is refused with `conflict` |
| `oauth_relay.update` | Changes a machine's target or description and leaves it on or off |
| `oauth_relay.enable`, `oauth_relay.disable` | Turns a machine on, or off without forgetting it |
| `oauth_relay.remove` | Removes a machine. You can't undo this |

## Where a machine is set

`source` tells you:

- `registry`: the public callback relay, stored in
  `~/.labby/oauth-public-relay/registry.json`. The actions above change it, and
  the running server uses a change at once. The first machine needs no restart
  either.
- `config`: `[oauth.machines]` in `config.toml`, the named targets of
  `labby auth relay local`. They are listed and can be checked, and are changed
  in the file.

A check without `source` takes the registered machine of that name, or else the
one in `config.toml`.

`callback_url` is the redirect address to give the client. It starts with Labby's public
address (`LABBY_PUBLIC_URL` or `[public_urls].app`), with its path, followed by `/callback/`. It is left out
when no public address is set, and for a `config` machine, whose sign-in arrives on the computer with the browser. A target with a name and password in it is never shown, and
a query or fragment is cut off.

## Targets

`target` takes the machine's Tailscale IP, and Labby makes
`http://<ip>:38935/callback/<machine_id>` of it. It also takes that URL in full.
Either way the address has to be a Tailscale one, in `100.64.0.0/10`.

A change starts from the registry file, so what `labby auth relay registry`
wrote meanwhile is kept. A registry file that cannot be read is never
overwritten.

## What a check tells you

A check opens a TCP connection to the target and closes it. It sends no request,
because the program that waits there would take one for its callback.

| `status` | What it means |
| --- | --- |
| `answering` | Something accepted the connection |
| `not_listening` | The machine is up and nothing listens on the port, which is normal while no sign-in is waiting there |
| `unreachable` | The machine did not answer in time or cannot be reached |

## Where you can use it

- **MCP:** the `oauth_relay` tool.
- **Web API:** `POST /v1/oauth_relay`, only when the API has a sign-in. The older routes under `/v1/oauth/relay`
  still work.
- **Command line:** `labby auth relay registry`, whose `list` and `check` use this service.
  It changes the files on the machine where you
  run it, and says `restart_required: true` after a change.
