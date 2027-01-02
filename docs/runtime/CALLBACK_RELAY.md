---
title: "The public relay for sign-in callbacks"
created: "2026-07-30"
updated: "2027-01-02"
status: "deployment-observation"
---

# The public relay for sign-in callbacks

When you sign in to a service, the service sends your browser back to the app that asked, often to an address on the app's own machine. That doesn't work when the app runs on another machine than your browser. Labby's relay solves this: it takes the answer at a public address and passes it to the right machine.

The relay only passes the last request on. Codex, or whichever MCP app started the sign-in, still checks it (PKCE and `state`) and fetches the token.

This page describes one real setup, with its own machine names and addresses. It is a record of how things were on a date, not a promise that they still are. Before you use the commands, check the machines, the routing and whether the old relay is still there.

On SQUIRTS, the SWAG reverse proxy sent `https://callback.tootie.tv` to the Labby on Dookie at `10.1.0.6:40100`. The older Python container `callback-relay` still ran on SQUIRTS, so that it was possible to switch back.

> **Checked on 2026-09-16:** SWAG still pointed at Labby, but SQUIRTS could not connect to `10.1.0.6:40100`, and the public `/healthz` address answered with HTTP 502. That was a fault on that day, not how the relay should behave. Run the checks below again once Labby on Dookie is back. The older `callback-relay` container was still running at that time.

## The setup on 2026-09-16

- Public address: `callback.tootie.tv`
- Reverse proxy: SWAG on SQUIRTS
- Where it goes now: Labby on Dookie, `http://10.1.0.6:40100`
- Where it goes if you switch back: `callback-relay:39001`
- Address for a quick check: `/healthz`
- Full check of the machine list and the machines: `labby doctor relay --probe-targets`

Labby keeps the list of machines, decides what may be passed on, and has the pages and checks for it. SWAG only makes it reachable from outside.

## Which apps need it

An app on a computer with a screen should keep using its own local address. Apps on a remote machine, without a screen, or in another network namespace may use the relay:

```toml
mcp_oauth_callback_url = "https://callback.tootie.tv/callback/<machine>"
```

Each machine on the list needs its own Tailscale address in `100.64.0.0/10`, for example:

```text
http://100.99.0.1:38935/callback/<machine>
```

The range itself isn't an address you can use. The relay refuses HTTPS, ports other than 38935, user names, query strings, fragments, loopback and link-local addresses, and addresses that aren't Tailscale's.

## Check that it works

First check Labby from the network that SWAG uses. Send the public host name along, so that Labby treats the request like one from outside:

```bash
ssh squirts 'docker exec swag curl -fsS --max-time 5 -H "Host: callback.tootie.tv" http://10.1.0.6:40100/healthz'
```

Then check the public address:

```bash
curl -fsS --max-time 5 https://callback.tootie.tv/healthz
```

A healthy answer looks like this. The number of machines depends on your list:

```json
{"status":"ok","relay":"enabled","registry":"loaded","machines":7}
```

To check the list and whether the machines can be reached, run this while signed in to Labby as an admin:

```bash
labby doctor relay --probe-targets --json
```

What the results mean:

- **Both checks fail:** Labby or Dookie can't be reached.
- **The direct check works, the public one doesn't:** look at SWAG, DNS or TLS.
- **Both work, but the check of the machines fails:** look at the list, or at the app on that machine that waits for the answer.

## Change the list of machines

Look at the list before you change it:

```bash
labby auth relay registry list --json
```

The command line can also check, add, change, turn on, turn off and remove machines, and import a whole list. **Settings › OAuth relay** in the web console does all of that except the import.

**An import replaces the whole list.** Only an admin should do it, and don't use the old container as the source for everyday changes.

This is how the list was moved over once:

```bash
ssh squirts 'docker exec callback-relay cat /app/.cache/callback-relay/registry.json' > /tmp/callback-relay-registry.json
labby auth relay registry import --file /tmp/callback-relay-registry.json --json
```

Use it only when you rebuild the list on purpose and know that the old one is right. If the import fails, nothing changes.

## SWAG settings

On 2026-09-16, SWAG sent the public callback address to:

```text
10.1.0.6:40100
```

After you change the proxy, check its settings and load them:

```bash
ssh squirts 'docker exec swag nginx -t'
ssh squirts 'docker exec swag nginx -s reload'
```

Don't repeat the move just because the old `callback-relay` container still runs. It is there so that you can switch back.

## Switch back to the old relay

Switch back when Labby can't run the relay and you know that the old container works. Point SWAG at:

```text
callback-relay:39001
```

Then check and load SWAG's settings, and run the public check again. Until you switch to Labby again, the old relay's own health check is the one to go by.

Once Labby works again, run the direct check, the public `/healthz` check and `labby doctor relay --probe-targets --json` before you point the proxy back at it.
