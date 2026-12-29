---
title: "Reverse Proxy Deployment"
created: "2026-07-30"
updated: "2026-12-29"
---

# Reverse Proxy Deployment

Labby can serve the web UI, OAuth server, native `/mcp`, and Gateway-managed
protected MCP routes from the same HTTP listener. Put your reverse proxy in
front of that listener and configure public MCP routes in Labby.

## Model

- `LABBY_PUBLIC_URL` is the Labby app and OAuth issuer, for example `https://lab.example.com`.
- Each protected MCP route has its own public resource identity, for example `https://mcp.example.com/tools`.
- The reverse proxy forwards public hosts to Labby without rewriting the path.
- Labby matches `Host + path`, serves route-specific OAuth metadata, validates route-audience JWTs, and proxies accepted MCP traffic to the private backend.

## Required Proxy Behavior

- Preserve the original `Host` header. A proxy that speaks cleartext HTTP/2 to
  Labby may name the host in `:authority` instead; Labby uses it when the
  request has no `Host`.
- Set `X-Forwarded-Proto` to the original scheme.
- Forward `Authorization`, `Accept`, `Content-Type`, `Mcp-Protocol-Version`,
  and every SEP-2243 `Mcp-*` routing header (`Mcp-Method`, `Mcp-Name`, and
  `Mcp-Param-*`).
- Disable request and response buffering on MCP paths.
- Disable compression on MCP paths.
- Use read/write/idle timeouts suitable for long-lived Streamable HTTP and SSE.
- Forward `/.well-known/oauth-protected-resource/<route>` to Labby.
- Forward `/.well-known/ai-catalog.json` and `<route>/server-card` to Labby
  without authentication (SEP-2127 Server Cards; see `docs/surfaces/MCP.md`).
- Forward `<route>/labby-files/*` (the files relay; see `docs/surfaces/MCP.md`)
  with `GET`, `PUT` and `POST`, keep `Authorization`, `Content-Length` and
  `Range`, and allow request bodies up to `[mcp.files].max_file_bytes` (256 MiB
  by default). The last path segment is a secret ticket: leave this path out of
  proxy access logs.
- Forward `/auth/oidc/callback` unchanged when Authelia is selected, and
  `/login` when `oidc` is. Disable
  request-target/query logging on OAuth callbacks: authorization `code`,
  `state`, and provider error parameters must not enter proxy access logs,
  traces, analytics, or error pages.

Labby intentionally uses `Host` for protected-route lookup by default. If a
proxy cannot preserve that authority, `[api].trust_forwarded_headers = true`
makes the first `X-Forwarded-Host` value authoritative for protected-route and
route-metadata selection. This is safe only when the Labby listener is not
directly reachable by clients and every trusted proxy overwrites the inbound
header. It does not enable trust for `X-Forwarded-Proto`. The public browser
WebSocket admission path also uses the first `X-Forwarded-For` address when
this option is enabled; overwrite that header with a proxy-controlled client
address rather than preserving an untrusted prefix. Other client-IP attribution
is unchanged. Prefer preserving `Host` and leaving the option at its default `false`.

The built-in authorization, registration, and token rate limits are
process-local, and Labby attributes clients by the direct peer rather than
trusting forwarded client-IP headers. A multi-process deployment therefore
multiplies those limits and must enforce an aggregate limit at the trusted
edge. Never expose Labby's listener directly when trusting forwarded host
authority; the sole trusted proxy must overwrite that header.

## nginx or SWAG

Host-level forwarding is the portable baseline. Both `lab.example.com` and
`mcp.example.com` can point at the same Labby container/listener.

```nginx
server {
    server_name mcp.example.com lab.example.com;

    # OAuth codes and state remain in the upstream request but never enter the
    # edge access log. The provider callbacks are fixed Labby routes.
    location = /auth/oidc/callback {
        access_log off;
        proxy_pass http://labby:8765;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    location = /auth/google/callback {
        access_log off;
        proxy_pass http://labby:8765;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    # The callback of the `oidc` provider.
    location = /login {
        access_log off;
        proxy_pass http://labby:8765;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    # Files relay uploads need more than nginx's 1 MiB default. Match
    # [mcp.files].max_file_bytes.
    client_max_body_size 256m;

    # The last path segment of a files relay request is a secret ticket.
    location ~ /labby-files/ {
        access_log off;
        proxy_pass http://labby:8765;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_buffering off;
        proxy_request_buffering off;
        gzip off;
        proxy_read_timeout 1h;
        proxy_send_timeout 1h;
    }

    location / {
        proxy_pass http://labby:8765;
        proxy_http_version 1.1;

        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header Authorization $http_authorization;
        proxy_set_header Accept $http_accept;
        proxy_set_header Content-Type $http_content_type;
        proxy_set_header Mcp-Protocol-Version $http_mcp_protocol_version;
        proxy_set_header Mcp-Method $http_mcp_method;
        proxy_set_header Mcp-Name $http_mcp_name;

        proxy_buffering off;
        proxy_request_buffering off;
        gzip off;
        proxy_read_timeout 1h;
        proxy_send_timeout 1h;
    }
}
```

Use the same upstream for `lab.example.com`; the app host can keep normal
buffering for static assets if your proxy lets you scope MCP streaming behavior
to `mcp.example.com`.

## Caddy

```caddyfile
mcp.example.com {
    reverse_proxy labby:8765 {
        header_up Host {host}
        header_up X-Forwarded-Proto {scheme}
        flush_interval -1
    }
}

lab.example.com {
    reverse_proxy labby:8765 {
        header_up Host {host}
        header_up X-Forwarded-Proto {scheme}
    }
}
```

## Traefik

```yaml
http:
  routers:
    lab-app:
      rule: Host(`lab.example.com`)
      entryPoints: [websecure]
      service: labby
      tls: {}
    lab-mcp:
      rule: Host(`mcp.example.com`)
      entryPoints: [websecure]
      service: labby
      tls: {}
  services:
    labby:
      loadBalancer:
        passHostHeader: true
        servers:
          - url: http://labby:8765
```

Avoid compression and buffering middleware on the MCP router.

## Cloudflare Tunnel

Create public hostnames for the app and MCP gateway that both target Labby:

```yaml
ingress:
  - hostname: lab.example.com
    service: http://labby:8765
  - hostname: mcp.example.com
    service: http://labby:8765
  - service: http_status:404
```

Do not place an Access policy in front of the MCP route unless it is compatible
with MCP OAuth clients. Labby needs to return its own OAuth metadata and bearer
challenge.

## Tailscale Serve

On a computer that runs Tailscale, setup can give Labby an https address that
only devices on your tailnet can open:

```bash
labby setup tailscale            # shows what changes, then asks once
labby setup tailscale --dry-run  # only shows it
labby setup tailscale --off      # takes the address down again
```

It runs `tailscale serve` for `http://127.0.0.1:<port>` on port 8443, or the
next free one of a short list, and sets `LABBY_PUBLIC_URL`. `LABBY_SERVER_URL`
follows when it named the same Labby by its local address. Choose the port with
`--port`, and pass `--yes` where nobody can answer the question. The address
stays after a restart of the computer. The first interactive server setup makes
the same offer when Tailscale is ready.

Afterwards, restart Labby. With a login that keeps a list of allowed addresses,
such as Google or Authelia, first allow the callback that the command prints.
The OAuth issuer changes with the address, so clients may have to sign in again.

Setup never uses Funnel here and never takes a port that is in use. It records
its one mapping in `$LABBY_HOME/tailscale-serve.json`; `--off` removes that
mapping only while it is still exactly what setup made, and restores the earlier
address unless you have set another one since. Setup refuses, and changes
nothing, when:

- Labby already has an address of its own, or `LABBY_PUBLIC_URL` is set outside
  Labby's `.env`
- neither a token nor a sign-in protects this Labby
- no Labby answers at the local address, or it listens on another one only
- HTTPS certificates are off for the tailnet

For the Linux system service, run it with `sudo`. If Tailscale denies an
ordinary user, either use `sudo` or make that user its operator with
`sudo tailscale set --operator=$USER`.

## Tailscale Funnel

Expose Labby's HTTP listener through Funnel for each public hostname you use, or
put Funnel in front of a local reverse proxy that preserves `Host` and forwards
to Labby. Keep the public route path intact.

## Verification

Run the built-in proxy doctor from any environment that resolves the public
hosts:

```bash
labby doctor proxy \
  --app-url https://lab.example.com \
  --mcp-url https://mcp.example.com \
  --route /tools
```

The repository also ships `plugins/scripts/protected-mcp-smoke` as a thin
compatibility wrapper around the same command. Use `LABBY_BIN=/path/to/labby`
or `--labby-bin /path/to/labby` with that wrapper when testing a specific
binary. Run the wrapper by that path: it has no Justfile recipe and no copy
under `scripts/`.

The check verifies app health, route-specific protected-resource metadata, and
the expected unauthenticated OAuth bearer challenge on the protected route.
