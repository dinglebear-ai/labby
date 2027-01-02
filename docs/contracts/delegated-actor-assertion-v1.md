---
title: "Delegated actor assertion"
created: "2026-09-04"
updated: "2027-01-02"
status: implemented-unbundled
version: 1
---

# Delegated actor assertion, version 1

A trusted host such as Unraid Core signs this assertion to tell Labby who a
request is for.

## Mandatory trust boundary

Labby accepts the assertion only over the integrated Unix socket and verifies
the Core-issued delegated assertion only after `SO_PEERCRED` accepts the local
peer. It rejects TCP, proxy/forwarded identity headers, assertion-controlled
key URLs, non-EdDSA signatures, unknown critical headers, wrong fixed `typ`,
issuer, audience, authority generation, expiry, or replayed `jti`.

The actor assertion is profile `1.0`: issuer `unraid-core`, audience
`labby-trusted-host`, type `unraid+delegated-actor+jwt`, TTL at most 60 seconds,
skew at most five seconds, and only the current plus previous Core signing key.
Its bounded claims preserve the original subject and Core actor, client,
request/correlation ID, authority generation and nonce. It cannot authenticate
an external MCP, browser, public HTTP, or upstream provider request.

`scopes` is an authority-narrowing claim, never an authority grant. It contains
at most 64 identifiers, each at most 256 bytes and free of control characters;
Labby replaces the Unix-peer bootstrap scopes with this exact bounded set.
