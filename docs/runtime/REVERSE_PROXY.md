---
title: "Put Labby behind a reverse proxy"
created: "2026-07-30"
updated: "2027-01-02"
---

# Put Labby behind a reverse proxy

A reverse proxy such as nginx, Caddy or Traefik gives Labby a public HTTPS address. Labby serves the web console, sign-in, its own `/mcp` and your protected MCP addresses all from one port. Point the proxy at that port, and set up the public MCP addresses in Labby.

## How it fits together

- `LABBY_PUBLIC_URL` is the address of the Labby web console and of sign-in, for example `https://lab.example.com`.
- Each protected MCP route has its own public address, for example `https://mcp.example.com/tools`.
- The proxy sends requests for these hosts to Labby and leaves the path as it is.
- Labby looks at the host and path and tells the app where to sign in for that address. It checks that the sign-in was made for that address, and then passes the request to the private MCP server behind it.

## What the proxy must do

For everything:

- Keep the original `Host` header. A proxy that speaks unencrypted HTTP/2 to Labby may name the host in `:authority` instead. Labby uses that when there is no `Host`.
- Set `X-Forwarded-Proto` to the original scheme, `http` or `https`.

For MCP addresses:

- Pass on `Authorization`, `Accept`, `Content-Type`, `Mcp-Protocol-Version` and every `Mcp-*` routing header from SEP-2243 (`Mcp-Method`, `Mcp-Name` and `Mcp-Param-*`).
- Turn off buffering of requests and responses.
- Turn off compression.
- Allow long read, write and idle times. Streamable HTTP and SSE connections stay open for a long time.

For these paths:

- Pass `/.well-known/oauth-protected-resource/<route>` to Labby.
- Pass `/.well-known/ai-catalog.json` and `<route>/server-card` to Labby without asking for a sign-in. Apps read them to learn what the server is (SEP-2127 Server Cards, see `docs/surfaces/MCP.md`).
- Pass `<route>/labby-files/*` to Labby with `GET`, `PUT` and `POST`. Apps send and fetch files there (see `docs/surfaces/MCP.md`). Keep `Authorization`, `Content-Length` and `Range`, and allow uploads up to `[mcp.files].max_file_bytes` (256 MiB unless you change it). **The last part of the path is a secret ticket, so keep this path out of the proxy's access logs.**
- Pass `/auth/oidc/callback` on unchanged if you sign in with Authelia, and `/login` if you use `oidc`. **Turn off logging of the address and its query for sign-in callbacks.** The `code`, the `state` and the provider's error details must not end up in access logs, traces, analytics or error pages.

## nginx or SWAG

Passing whole hosts to Labby works with every proxy. `lab.example.com` and `mcp.example.com` can both point at the same Labby.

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

`lab.example.com` can use the same settings. If your proxy lets you limit the streaming settings to `mcp.example.com`, the web console's files can keep normal buffering.

## If your proxy can't keep `Host`

Labby uses `Host` to find the protected address that a request is for. If your proxy can't keep it, set `[api].trust_forwarded_headers = true`. Labby then goes by the first `X-Forwarded-Host` value for protected addresses and their sign-in details.

**Only do this if nobody can reach Labby's port directly, and your proxy is the only one you trust and always overwrites that header.** Otherwise anyone could send a header of their own.

The setting also makes Labby use the first `X-Forwarded-For` address when a browser connects to the public WebSocket. Overwrite that header with the address your proxy sees, and don't keep what came in. Nothing else about how Labby recognizes callers changes, and it doesn't make Labby trust `X-Forwarded-Proto`.

If you can, keep `Host` and leave this setting at `false`.

## Limits on sign-in attempts

Labby limits how often a caller can sign in, register an app or ask for a token. It counts inside 1 process, and it goes by the address that connects to it, not by a forwarded header. If you run several Labby processes, each has its own count, so set a limit for all of them together in your proxy.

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

Don't add compression or buffering middleware to the MCP router.

## Cloudflare Tunnel

Make a public hostname for the web console and one for MCP, and point both at Labby:

```yaml
ingress:
  - hostname: lab.example.com
    service: http://labby:8765
  - hostname: mcp.example.com
    service: http://labby:8765
  - service: http_status:404
```

Don't put a Cloudflare Access policy in front of the MCP address unless it works with MCP apps that sign in with OAuth. Labby has to send its own sign-in details to the app.

## Tailscale Funnel

Open Labby's port through Funnel for each public hostname you use. Or put Funnel in front of a local reverse proxy that keeps `Host` and passes requests on to Labby. Keep the path as it is.

## Check that it works

Run this on any machine that can reach the public addresses:

```bash
labby doctor proxy \
  --app-url https://lab.example.com \
  --mcp-url https://mcp.example.com \
  --route /tools
```

It checks that the web console answers, that the protected address says where to sign in, and that it turns away a request without a sign-in in the right way.

The repository also has `plugins/scripts/protected-mcp-smoke`, a small script around the same command. Run it by that path: there is no `just` recipe for it and no copy under `scripts/`. To test a certain Labby program, use `LABBY_BIN=/path/to/labby` or `--labby-bin /path/to/labby`.
