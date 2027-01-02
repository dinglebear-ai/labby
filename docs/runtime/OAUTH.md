---
title: "HTTP Auth Modes"
created: "2026-07-30"
updated: "2026-12-29"
---

# HTTP Auth Modes

Labby supports two HTTP auth modes:

- `LABBY_AUTH_MODE=bearer`
  Preserve the existing static bearer-token flow with `LABBY_MCP_HTTP_TOKEN`.
- `LABBY_AUTH_MODE=oauth`
  Run Labby's authorization server with exactly one inbound human identity
  provider: Google (stable), Authelia OpenID Connect (open beta), Linear (explicit configuration),
  [Verified team MCP](#verified-team-mcp-login) (explicit configuration), or any other
  [OpenID Connect login](#openid-connect-login) (explicit configuration). Labby
  issues its own JWT access tokens and exposes JWKS plus RFC 9728 metadata.

The first-run setup layer exposes three operator-facing topologies on top of those two runtime modes:

| Setup topology | CLI | Runtime representation |
|---|---|---|
| Bearer only | `--auth bearer --oauth none` | `LABBY_AUTH_MODE=bearer` with a generated `LABBY_MCP_HTTP_TOKEN` |
| OAuth only | `--auth oauth --oauth google|authelia` | `LABBY_AUTH_MODE=oauth` with no static bearer |
| OAuth + bearer | `--auth both --oauth google|authelia` | `LABBY_AUTH_MODE=oauth` plus a generated static bearer break-glass credential |

Existing setup calls that specify `--oauth google|authelia` but omit `--auth` resolve to OAuth + bearer for backwards compatibility. OAuth selects exactly one inbound provider; no two providers can be active together on one instance.

This document covers mode selection, startup behavior, registration and token flow, JWT validation, and operator-facing constraints.
For the complete generated route/auth matrix, see
[generated/api-routes.md](../generated/api-routes.md).

## Configuration

OAuth mode is configured through env vars and/or `config.toml`. Env vars take precedence over config file values.

### Environment Variables

| Variable | Required | Description |
|----------|----------|-------------|
| `LABBY_AUTH_MODE` | no | `bearer` or `oauth`. Defaults to `bearer`. |
| `LABBY_MCP_HTTP_TOKEN` | bearer mode or OAuth + bearer | Static bearer token for protected HTTP routes. Leave unset/empty for an OAuth-only deployment. |
| `LABBY_TOKEN_ENCRYPTION_KEY` | oauth mode | 32-byte key encoded as 64 hex digits or 43 base64url characters; encrypts reusable Google provider credentials and local refresh replay responses in `auth.db`. |
| `LABBY_PUBLIC_URL` | oauth mode | Public base URL for metadata and JWT issuer/audience. It also supplies the Google callback base unless `LABBY_GOOGLE_CALLBACK_URL` is set. Path-prefixed deployments are supported. |
| `LABBY_GOOGLE_CLIENT_ID` | Google provider | Google OAuth client ID. |
| `LABBY_GOOGLE_CLIENT_SECRET` | Google provider | Google OAuth client secret. |
| `LABBY_AUTH_PROVIDER` | no | Select exactly one inbound provider: `google`, `authelia`, `linear`, `oidc`, or `mcp_team`. Legacy Google-only configuration remains valid. |
| `LABBY_LINEAR_CLIENT_ID` | Linear, unless `LABBY_LINEAR_MCP_UPSTREAM` is set | Client ID of the Linear OAuth app configured for PKCE. `labby doctor` does not ask for it when sign-in goes through an MCP upstream. |
| `LABBY_LINEAR_WORKSPACE_ID` | Linear | Exact UUID of the Linear workspace allowed to sign in. |
| `LABBY_LINEAR_MCP_UPSTREAM` | Linear | Name of a gateway upstream to sign in through instead of a Linear OAuth app. |
| `LABBY_MCP_TEAM_UPSTREAM` | Verified team MCP | Name of a configured HTTP OAuth upstream implementing the verified team identity contract. The MCP URL comes only from the named upstream. |
| `LABBY_MCP_TEAM_ISSUER_URL` | Verified team MCP | Exact trusted HTTPS worker OAuth issuer URL. |
| `LABBY_OIDC_ISSUER_URL` | `oidc` | Exact HTTPS issuer URL of an [OpenID Connect login](#openid-connect-login), as its discovery document states it. |
| `LABBY_OIDC_CLIENT_ID` | `oidc` | Public client ID at that login. There is no client secret. |
| `LABBY_AUTHELIA_ISSUER_URL` | Authelia | Exact OIDC issuer URL. Discovery, token, and JWKS endpoints must remain on this origin. |
| `LABBY_AUTHELIA_CLIENT_ID` | Authelia | Confidential OIDC client ID. |
| `LABBY_AUTHELIA_CLIENT_SECRET` | Authelia | Confidential OIDC client secret; Labby uses `client_secret_basic`. |
| `LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN` | no | Explicitly trusts one exact HTTPS private issuer origin. It does not disable SSRF protection for any other origin. |
| `LABBY_AUTHELIA_CA_CERT_PATH` | no | Optional PEM CA certificate for the exact Authelia origin. Mount it read-only; this does not extend trust to other outbound requests. |
| `LABBY_AUTH_SQLITE_PATH` | no | Override path for the SQLite auth database. |
| `LABBY_AUTH_KEY_PATH` | no | Override path for the persisted JWT signing key. |
| `LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION` | no | Enable public RFC 7591 registration. Defaults to `true`; set `false` (or `auth.enable_dynamic_registration = false`) to require CIMD or preregistered clients. Registration grants no user authority; redirect checks, rate limits, PKCE, and access policy still apply. Labby keeps every client somebody signed in with, and the newest 4096 that nobody has; the redirect URIs of one registration may take 8 KiB together. |
| `LABBY_AUTH_ALLOWED_REDIRECT_URIS` | no | Comma-separated redirect URI patterns allowed for dynamic client registration. When unset, Labby seeds common ChatGPT/Claude callback patterns. Set it explicitly to replace those defaults; use `https://*` only when the operator intentionally trusts any HTTPS DCR callback. Loopback/native-app callbacks are accepted by the auth layer. |
| `LABBY_AUTH_ADMIN_EMAIL` | oauth mode | Verified email address of an administrator, or a comma-separated list of them. Entries are trimmed, lowercased, and deduplicated at startup; startup fails closed if the list is empty or an entry is not a single address. Only these identities' browser sessions receive the configured static-token scopes (default `lab:read lab:admin`). Additional users come from the SQLite-backed allowlist and are admitted without admin scope; see [Browser session scopes](#browser-session-scopes-and-domain-admission). |
| `LABBY_AUTH_ALLOWED_EMAIL_DOMAINS` | no | Comma-separated domains admitted in addition to `LABBY_AUTH_ADMIN_EMAIL` and the SQLite-backed allowlist. Entries are trimmed, stripped of a leading `@`, and lowercased. `email_verified` is enforced first. At the login callback, Google matches the provider-asserted `hd` claim; Authelia and `oidc` match the exact domain of the verified email claim. With `oidc`, each entry must be one exact domain or startup fails. Later checks differ by provider and surface; see [Domain allowlist behavior](#domain-allowlist-behavior-by-provider-and-surface). Empty (the default) disables domain-based access. |
| `LABBY_AUTH_VIEWER_EMAIL_DOMAINS` | no | Separate, default-off browser Viewer admission policy. Matches the exact domain of a provider-verified email address, not a hosted-domain claim. Overrides `auth.viewer_email_domains`; requires an explicit host-configured `auth.viewer_project_id`. Does not grant admin or execution scope. See [automatic Viewer membership](../services/ACCESS.md#automatic-viewer-membership). |
| `LABBY_GOOGLE_CALLBACK_URL` | no | Absolute Google OAuth callback URL. Use this when the browser webapp host differs from the OAuth issuer; when unset, Labby derives the callback from `LABBY_PUBLIC_URL` and `LABBY_GOOGLE_CALLBACK_PATH`. |
| `LABBY_GOOGLE_CALLBACK_PATH` | no | Callback path appended to `LABBY_PUBLIC_URL`. Defaults to `/auth/google/callback`. |
| `LABBY_GOOGLE_SCOPES` | no | Comma-separated Google scopes. Defaults to `openid,email,profile`. |
| `LABBY_AUTH_REGISTER_REQUESTS_PER_MINUTE` | no | Process-local rate limit for `POST /register`. Defaults to `20`. |
| `LABBY_AUTH_AUTHORIZE_REQUESTS_PER_MINUTE` | no | Process-local rate limit for `/authorize` and browser login initiation. Defaults to `60`. |
| `LABBY_AUTH_TOKEN_REQUESTS_PER_MINUTE` | no | Per-IP rate limit for credential-bearing `/token` and `/revoke` requests. Defaults to `120`. |
| `LABBY_AUTH_MACHINE_CLIENTS_JSON` | client credentials | JSON array of preregistered machine clients. Each entry selects exactly one of `client_secret` or `jwks` and lists allowed `resources` and `scopes`. |
| `LABBY_AUTH_ENTERPRISE_ISSUERS_JSON` | enterprise authorization | JSON array of trusted ID-JAG issuers with inline `jwks` or HTTPS `jwks_uri` and optional `allowed_client_ids`. |
| `LABBY_AUTH_MAX_PENDING_OAUTH_STATES` | no | Maximum non-expired pending authorization + browser-login states stored at once. Defaults to `1024`. At the limit the caller (peer IPv4 address or IPv6 /64) with the most pending sign-ins loses its oldest one to a caller with fewer; a caller that already has the most gets `429`. Behind a reverse proxy all callers share the proxy's address, so limit sign-in starts per client at the proxy. |
| `LABBY_AUTH_CODEX_ISSUER_COMPATIBILITY` | no | Explicit temporary workaround for [openai/codex#34684](https://github.com/openai/codex/issues/34684). When `true`, Labby neither advertises nor emits the RFC 9207 authorization-response `iss` parameter. Defaults to `false`; remove the override after the affected Codex callback handling is fixed. |

### Linear

Register an OAuth application in Linear with the exact HTTPS callback
`https://<labby-host>/auth/linear/callback`. Set `LABBY_AUTH_MODE=oauth`,
`LABBY_AUTH_PROVIDER=linear`, `LABBY_LINEAR_CLIENT_ID` and
`LABBY_LINEAR_WORKSPACE_ID`, alongside the normal Labby admin email and
encryption-key settings. The corresponding `[auth]` keys are `provider`,
`linear_client_id` and `linear_workspace_id`. The interactive setup CLI does not
provision a Linear OAuth application.

Labby requests only Linear's `read` scope with a user actor and S256 PKCE.
It uses Linear's authenticated `viewer` to verify membership in the configured
workspace, and rejects inactive accounts, guests and apps. The workspace UUID
and viewer UUID form the stable external subject. Workspace membership does
not grant Labby access by itself: explicitly allow each user in Labby. Admins
remain explicitly configured; ordinary allowlisted users cannot request an
[administrative scope](#admin-scope-of-oauth-clients).
Linear roles and email domains do not grant Labby roles.

#### Linear through an MCP upstream

A Linear MCP upstream that is its own OAuth server, such as a notification
worker that wraps Linear, can stand in for the Linear OAuth app. Set
`linear_mcp_upstream` (`LABBY_LINEAR_MCP_UPSTREAM`) to the name of an HTTP
`[[upstream]]` with an `oauth` block that uses dynamic registration, and drop
`linear_client_id`. Labby takes the URL from that upstream, so a browser can
never choose the server. `LABBY_OAUTH_ENCRYPTION_KEY` is required.

Labby registers itself with that server, sends the user through its consent
with S256 PKCE, then calls Linear's `get_user` tool with `me` through the same
upstream to learn the user ID and email. The upstream must admit only the
configured workspace: Labby cannot check workspace or account status on this
path and uses `linear_workspace_id` as the operator's statement of it. After
Labby's own admission passes, the upstream grant is stored encrypted for the
gateway. Grants from `lab:admin` sign-ins become the shared gateway credential.
Other users get their own grant. A rejected sign-in stores nothing.

If the upstream consent succeeds but the callback reports that Linear MCP
did not verify the identity, the identity call did not prove a valid Linear
account. An upstream that has switched to a different tracker or identity
contract may still authorize its own tools but cannot serve as Linear inbound
login. Do not substitute a workspace identifier or accept a different profile
as a Linear identity. For a tracker that uses a different login
independently, keep the tracker connection as an upstream and choose an
appropriate configured Labby login. Labby’s generic OIDC login has its own
[endpoint and issuer requirements](#openid-connect-login); a separately hosted
authorization endpoint on a different origin is not compatible with that
contract as-is.

For a new, token-only local server, normal Labby setup creates a durable owner
from its configured static credential only while no owner exists. For an
existing OAuth server, changing its authentication setting is not an owner
migration. First identify the intended endpoint and use
`labby auth status --server <server-origin>` to inspect whether a CLI OAuth
session is saved; this is an offline check, not proof of current authority.
Use the existing authorized platform administrator, or the documented
[owner recovery](../services/ACCESS.md#owner-recovery) and
[login migration](#changing-the-login) workflow for a compatible new provider.
Stop and back up the installation before an approved change. Never delete the
access store, recreate ownership, or switch a shared gateway to token-only
mode to get around an authentication failure.

The command `labby server auth login <upstream>` authorizes a shared upstream
credential; it does not sign the caller into Labby. Its caller needs current
platform administrator authority. Local OS ownership and an upstream OAuth
grant do not establish that authority.

A direct Linear application's access token is transient, and Labby stores no
refresh token for it.
Labby rechecks its local email policy at browser admission and refresh; removing
a user locally revokes their browser and refresh access, while an already
issued access token may remain usable for its configured lifetime. Changes in
Linear membership are not pushed to Labby, so a sign-in counts for at most 24
hours (or the Labby refresh TTL, if that is shorter) from the last time Linear
vouched for the user:

- Through an MCP upstream, a client's refresh asks again once half that time has
  passed. Labby calls `get_user` with a grant the user's own sign-in left, and
  extends the sign-in only when the answer names the same user and their email
  still passes admission. An access token that the upstream rejects with a 401
  before it expires is renewed once through the same grant, and
  Labby asks again. If the upstream has ended the grant, or no longer
  answers for that user, the 24-hour limit applies and the user signs in again.
  If it does not answer at all, refreshes past the limit issue nothing and fail
  with a retryable `temporarily_unavailable` (HTTP 429). After an hour of trying
  the user is asked to sign in; a gap of four hours or a gateway restart starts
  that hour again. An upstream can also end a grant on its own schedule, and the
  user then signs in again. The shared gateway credential belongs to the last
  admin who signed in, so with several admins on one gateway the others still
  sign in again after 24 hours.
- A direct Linear application leaves no grant to ask with, so another
  interactive sign-in is required after at most 24 hours.
- Browser sessions always end after at most 24 hours.

An access token minted just before that deadline may remain usable until it
expires. To promptly offboard a user, also remove their Labby admission.

This feature does not provision a gateway or authorize Linear tools. Add and
authorize the Linear MCP upstream separately using the desired user scope.

### Verified team MCP login

Use this opt-in provider only with an operator-approved MCP identity provider implementing
its verified team OAuth contract. It is separate from the legacy Linear
provider. It does not turn an upstream workspace identifier or an upstream role into a
Labby login or role.

Configure a dedicated user HTTP OAuth upstream that supports authorization code with PKCE,
dynamic client registration and the MCP worker's verified team identity flow. Unattended or shared provider
credentials are not a substitute. Then select:

```toml
[auth]
mode = "oauth"
provider = "mcp_team"
mcp_team_upstream = "team-worker"
mcp_team_issuer_url = "https://worker.example.invalid"
```

Set the usual Labby public URL, explicit admin email and token encryption key
alongside these settings. The named upstream must have an HTTP URL and an OAuth
block in the gateway configuration. Labby resolves the MCP URL from that named
upstream; an environment-supplied MCP URL is not a supported override. The
issuer and resource must share the same HTTPS origin, and issuer paths other
than the root must not end in a slash. Register the callback formed by the
configured Labby public base URL plus `/auth/mcp-team/callback`, for example
`https://<labby-host>/auth/mcp-team/callback` when no base path is configured. The interactive setup CLI does not provision
this provider. A self-hosted proxy without the durable Access sign-in gate
refuses this login.

To explicitly onboard newly verified, individually allowlisted Members to a
particular existing local Team instead of the ordinary initial grants, see
[host-only Team onboarding](CONFIG.md#inbound-oauth-configuration). The option is absent by default
and never uses an upstream workspace role to select a local role.

The worker, not Labby, verifies the linked human team identity and the
required consent. Labby pins the trusted issuer and resource and calls
`get_current_user` with the user's grant. The returned identity must be
authenticated, active, a non-agent with a native user ID and verified email.
The worker must allow identity-profile reads under the team identity grant; no write
permission is needed. Labby accepts the typed MCP structured result:

```json
{
  "ok": true,
  "status": 200,
  "data": {
    "authenticated": true,
    "user": {
      "id": "account-123",
      "email": "member@example.test",
      "emailVerified": true,
      "active": true,
      "isAgent": false
    }
  }
}
```

A successful consent by itself, a workspace identifier, or the old Linear
`get_user(me)` response is not enough. Labby derives its external subject
from the native user ID and the configured resource; it does not invent a
Linear UUID or infer upstream workspace membership. No Labby Team membership,
role, administrator authority or scope is granted by the worker's team identity status. Existing Labby admission and
Access controls decide all product permissions.

Labby also requires an explicitly configured admin email or an allowed-user
email entry. Domain-wide admission and automatic Viewer-by-domain admission
are not available for this provider. The durable access store must be
available; suspended accounts and unresolved approved identity moves remain
subject to its existing controls. Each renewal rechecks the team identity
through a dedicated grant for that same subject at the configured worker
resource and issuer, including for Labby administrators. This identity login
does not replace the gateway's separately configured shared upstream grant.
Both discovered authorization metadata and the stored credential must belong
to that issuer. A rejected upstream access token triggers one issuer-pinned
renewal attempt before the identity check is repeated. An unavailable check
cannot renew the session. The existing short idempotent refresh replay window may return a
previously issued response after checking current local admission; it does not
mint or extend an access token. Browser sign-in is bounded by the existing
24-hour maximum.

Use `labby doctor auth` for the local configuration checks. Those checks do
not verify a team identity or perform upstream consent. The OIDC
discovery/JWKS live probe is not a substitute for the worker identity check.

If this is an existing Labby installation, follow [changing the login](#changing-the-login)
and the [owner recovery workflow](../services/ACCESS.md#owner-recovery)
before any provider switch. A protected local owner setup is not an automatic
recovery path for an existing OAuth owner. Preserve the access store and complete
the approved identity move; never replace an existing owner by changing the login
mode. Changing a verified team MCP resource, upstream name or provider at the
same issuer is unsupported because the existing identity-move operation cannot
remap subjects within an issuer. Keep the original namespace or use a reviewed
move to a distinct approved issuer. Any separately authorized upstream
connection remains independent unless an
operator explicitly chooses the verified team MCP provider for inbound login.

### OpenID Connect login

`LABBY_AUTH_PROVIDER=oidc` signs people in at any OpenID Connect issuer that
accepts a public client: authorization code flow, S256 PKCE and a nonce, and no
client secret. It is never inferred. Settings for it without any
`LABBY_AUTH_PROVIDER` stop the gateway at startup.

Set `LABBY_AUTH_MODE=oauth`, `LABBY_AUTH_PROVIDER=oidc`,
`LABBY_OIDC_ISSUER_URL` and `LABBY_OIDC_CLIENT_ID`, alongside the normal admin
email and encryption key. The TOML equivalents under `[auth]` are
`provider = "oidc"`, `oidc_issuer_url` and `oidc_client_id`. Settings of a
provider that is not selected are ignored. Register the exact callback
`https://<labby-host>/login` if the login keeps a list. Some logins keep only
the host of the return address and always send the browser to `/login` there, so
Labby uses that path. With such a login, `LABBY_PUBLIC_URL` cannot have a path of
its own. The interactive setup CLI does not provision this provider.

**Who gets in.** Such a login may let anybody create an account, so signing in
there proves nothing by itself. Labby admits a person only when the login says
their email address is verified and the address is an administrator, is on the
allowlist, or has a domain in `LABBY_AUTH_ALLOWED_EMAIL_DOMAINS`. An empty
policy, an unverified address and an address that is not one plain
`name@domain` are all refused. Only configured administrators can be granted the
[`:admin` scope](#admin-scope-of-oauth-clients); a client that asks for it on
behalf of anybody else is refused, so have clients ask for `lab:read lab`.

Somebody suspended in Labby is refused as well, also when they come back with a
second account at the login that has the same address or a `name+tag` form of it.
Labby notes the address when it creates a person's account, and at every later
sign-in and renewal. A sign-in whose subject already belongs to somebody from another login is refused.
To let a suspended person back in, add them to another Team or make them a
platform administrator. If their address went to somebody else, stop the gateway
and run `labby auth identity move --skip PRINCIPAL --confirm` for the suspended
account, which stays suspended.
If the access store cannot be read, everybody is refused until it can. With
Google, Authelia and Linear the sign-in itself still succeeds in these cases, and
the suspension is enforced where the account is used.

Only people with an account in Labby can be suspended. An allowed domain alone
lets people read without one, so to shut out one such person, close their
account or address at the login, or list addresses instead of the domain.

**What the login must offer.** Its discovery document lives at the issuer URL
plus `/.well-known/openid-configuration` and names that same issuer, without a
slash at the end. It lists the response type `code`, the challenge method `S256`,
the token endpoint authentication method `none` and the signing algorithm
`RS256`. Every endpoint is on the issuer's origin. ID tokens are signed with RS256, name their
key in `kid`, and carry `iss`, `sub`, `aud`, `exp`, `iat`, `nonce`, `email` and
`email_verified`. Published keys of other kinds are ignored. A login that
fails any of these is refused, for example one whose endpoints are on another
host; `labby doctor auth --live` says why. Private-network issuers are not
supported.

The gateway starts while the login is down: it asks for the discovery document
at the first sign-in, and again every hour. While the login does not answer,
the last good document stays in use. People see only that the sign-in service
cannot be used; the reason is in the log, and `labby doctor auth --live` shows it
right away. Renewal works [as for Authelia](#authelia-open-beta): Labby keeps no
token of the login and rotates its own refresh token against the local policy,
so closing an account at the login counts from the next interactive sign-in. To
offboard somebody promptly, remove their address from the allowlist if it is
there, which ends their browser sessions, and suspend them in their Teams. That
stops their next sign-in and renewal. An access token already issued lasts until
it expires, one hour by default. A browser session of somebody who is only
suspended stays open until it runs out, with no more than its owner may still do.

One owner operation still needs a Google sign-in and refuses any other: `POST
/v1/access/owner-link/consume`.

### Changing the login

People, their Teams and their agent accounts are tied to who they are at one
login. Moving to another login makes everybody a stranger, unless the operator
approves the move:

1. Stop every Labby process and back up `~/.labby`.
2. Change the login settings. For `oidc`, check them with
   `labby doctor auth --live`. The access policy applies to the addresses people
   have at the new login, so check the administrators, the allowlist and the
   allowed domains too.
3. Run `labby auth identity move`. It changes nothing yet. It lists who would
   move, by the address the old login verified, and who would not:
   - `without_address`: an account whose address is unknown, such as one nobody
     has used since its last sign-in ran out. Name it with
     `--person PRINCIPAL=EMAIL`, or the person starts with a new account. (If
     the new login gives people the same subjects as the old one, they are
     refused instead.) A run with `--confirm` accepts that; an account that is
     suspended only after that no longer holds up anybody else.
   - `blocked_without_address`: the same, but the person is suspended. Decide
     with `--person` or `--skip`, because a suspended person whose move is not
     approved would arrive as somebody new. Until that is decided, `oidc` and `mcp_team` refuse
     everybody who has no account there yet.
   - `conflicts`: one address, several accounts. Leave all but one behind with
     `--skip PRINCIPAL`, or give the others their own address with `--person`.
     When only one account is listed, somebody without an account has used the
     address too; confirm whose it is with `--person PRINCIPAL=EMAIL`.
     An account that somebody made at the new login before their move was
     approved can be skipped as well; it is kept, disabled.
   - `approved_earlier`: an earlier run approved exactly this. It stands until
     you skip the account or name it with another address.
   - `without_account`: an address that has signed in but has no account to
     keep. Nothing to do.
4. Run it again with `--confirm`. This approves the moves and ends every
   sign-in, which the gateway requires before it starts with another login.
   While `conflicts`, `blocked_without_address` or `unknown_principals` (a name
   in `--person` or `--skip` that has nothing to move) lists anything, it changes
   nothing and the command fails. Go on only when the report says
   `applied: true`.
   Access tokens already issued last until they expire, one hour by default.
5. Start Labby. Everybody signs in once at the new login.

An approval is for one address at one login, works once, and lasts 30 days. The
first person to arrive with that verified address gets the account: its Teams,
Projects and roles, and its Claude and Codex accounts and chats. Another sign-in
with that address, or a late one, is refused rather than given an empty account.
Somebody who already has an account of their own at the new login keeps it.
Suspended people stay suspended.

To correct or extend an approval, stop the gateway and run the command again
with `--person` or `--skip` for that account. An earlier decision holds until
then. If the wrong person already got the account, the run takes it back
(`taken_back`) and ends that person's sign-ins; everybody else stays signed in.
Skipping a suspended account does not do that, because its sign-in is what keeps
its person out; name whose account it is instead.
An access token they already hold works until it expires, one hour by default.
Naming somebody who already signed in at the new login ends their sign-ins too,
and they have the account from their next sign-in. If a person's account at the login was replaced, skip them first and
then name them again.

The gateway drops the addresses the old login verified when it starts with the
new one. From then on only `--person` can approve somebody.

What does not move, because it is kept under the old sign-in:

- OAuth connections a person made to upstream servers under their own name. They
  have to be connected again.
- Saved Code Mode artifacts, snippet run history, unread agent messages and
  notices, and open sessions of the Phoenix interface.
- Agent accounts somebody added at the new login before their move was approved.
  They are hidden once the account is theirs.

Another client ID at the same login moves nobody, but it needs the same command
with `--confirm`, because it ends every sign-in too.

This is about a different login. Pointing the Linear login at another workspace
is not a move, and people there are new.

### Authelia open beta

Labby's pinned interoperability gate tests `authelia/authelia:4.39.10`. Register
one confidential authorization-code client in Authelia with:

- redirect URI `https://<exact LABBY_PUBLIC_URL authority>/auth/oidc/callback`;
- token endpoint authentication method `client_secret_basic`;
- `require_pkce: true` with only `S256`;
- scopes `openid`, `email`, and `profile`, with claims `sub`, `email`, and
  `email_verified`; and
- no `offline_access` grant. Labby intentionally stores no Authelia refresh token.

Authelia 4.39.10 requires the requested identity claims to be linked to the
client through a claims policy. A minimal client fragment is:

```yaml
identity_providers:
  oidc:
    claims_policies:
      labby:
        id_token: [email, email_verified]
    clients:
      - client_id: labby
        client_secret: '$pbkdf2-sha512$...'
        claims_policy: labby
        redirect_uris:
          - https://lab.example.com/auth/oidc/callback
        scopes: [openid, profile, email]
        grant_types: [authorization_code]
        response_types: [code]
        token_endpoint_auth_method: client_secret_basic
        require_pkce: true
        pkce_challenge_method: S256
```

Without the `claims_policy` link, authentication can succeed at Authelia but
Labby will reject the ID token because its verified email evidence is absent.

The callback is fixed for this provider. Google keeps its separate
`/auth/google/callback` contract; provider selection does not alias or leave
both callbacks active. Discovery runs at startup and requires exact issuer
equality. Authorization, token, and JWKS endpoints must stay on the issuer
origin, and redirects are rejected. Private-address issuers require
`LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN` to equal the exact HTTPS origin; a
private CA additionally requires `LABBY_AUTHELIA_CA_CERT_PATH`. Neither option
is a general SSRF or TLS bypass.

Changing provider kind, issuer, client ID, or fixed callback creates a new
provider generation. The gateway refuses to start with it while anybody is
still signed in;
[Changing the login](#changing-the-login) ends the sign-ins. Restart every
Labby process against the same configuration and database; stale processes fail closed at callback/token publication. Trust
origin, CA path, and policy changes also require an all-process restart even
when the identity generation is unchanged. To roll back, restore the previous
complete provider configuration; going back to another login once people have
signed in is a change of login as well. Users authenticate
again after a provider-generation switch; identity state is never silently
reused across generations.

Authelia renewal is local-policy-only: Labby rotates its own refresh token
without contacting the IdP. Removing a local allowed user/domain or changing
the provider generation invalidates sessions and renewable grants immediately.
Authelia-side disablement is observed only at the next interactive login or
when existing Labby session/refresh lifetimes end. An already-issued stateless
Labby access JWT remains usable for at most `LABBY_AUTH_ACCESS_TOKEN_TTL_SECS`;
choose that TTL to match required offboarding latency.

RP-initiated logout is not supported. If the Labby signing key is compromised,
stop all issuers, replace `LABBY_AUTH_KEY_PATH`, restart every process, and
invalidate active sessions/refresh grants; signing-key rotation is the
emergency way to invalidate residual access JWTs. If the Authelia client secret
or private CA material is compromised, rotate it at Authelia, replace the
server-held secret/file, and restart all Labby processes. Never put secrets in
TOML, command lines, logs, or support bundles.

## Remote CLI operator sign-in

`labby auth login --server https://lab.example` opens the existing browser OAuth
flow for the operator account. Configure `LABBY_SERVER_URL=https://lab.example`
for subsequent commands.

For a Labby on this computer, plain http works too:
`labby auth login --server http://127.0.0.1:8765`. One sign-in is enough there:
later commands find that Labby and use the sign-in without `--server`. Only a
loopback address or `localhost` is taken. Commands reach that Labby on this
computer alone, past any proxy that is set, and the sign-in stops if `localhost`
resolves to another computer. After `labby auth logout`, or a sign-in that did
not finish, commands go on without one. Use the address that `LABBY_PUBLIC_URL` names. On
plain http nothing proves who listens on the port, so on a computer that other
people have accounts on, use https.

Login does not create an identity grant or bypass
platform authorization: the authenticated account must already have authority
for the requested operation. It asks for `lab:admin`, so the server refuses an
account that is [no administrator](#admin-scope-of-oauth-clients).

Client registration is selected from server metadata. Automatic login prefers
Labby's server-hosted callback when the server advertises the complete native
authorization extension and a dynamic registration endpoint. That flow uses
dynamic registration and does not need a local callback listener or SSH tunnel.
Explicit preregistered or metadata-document selections, and saved preregistered
or custom metadata-document bindings, retain their selected registration and
loopback callback behavior.

For a first login that uses loopback, automatic selection uses the native client
at `/.well-known/labby-cli-client.json` when the server advertises CIMD support
and publishes that document. An incompatible published document fails login
with guidance to select an explicit client. When CIMD is unsupported or the
document is not published, the CLI uses an advertised dynamic registration
endpoint. Existing saved registrations are retained when hosted authorization
is unavailable. The selected registration is saved with the server profile so
refresh keeps the same client binding.
Reverse proxies must forward the public native-client document to Labby along
with OAuth routes. See [shared CLI sign-in](../design/REMOTE_GATEWAY_TARGET.md#share-the-cli-sign-in-with-a-local-mcp-client)
for reusing the encrypted CLI session through the default MCP bridge.

Explicit alternatives are available for deployment policy and older servers:

```bash
labby auth login --server https://lab.example --dynamic-registration
labby auth login --server https://lab.example --client-metadata-url https://client.example/labby.json
labby auth login --server https://lab.example --client-id registered-native-client
labby auth login --server https://lab.example --client-id registered-client --client-secret-env CLI_CLIENT_SECRET
```

Only the environment variable name is stored for a preregistered secret; the
secret value remains in its configured source. `CLI_CLIENT_SECRET` above is an
operator-chosen example name, not a built-in Labby environment variable. The metadata document contains
public client identity and loopback redirects only. It cannot authorize an
account or grant access to the gateway.

The server supports authorization-code with S256 PKCE and rotating refresh
tokens for human clients. Machine `client_credentials` and enterprise JWT-bearer
grants are available when their clients/issuers are configured, and only then
appear in metadata. Those workflows require their own credentials and trust
configuration; the interactive CLI login remains an authorization-code client.

The client reuses the PKCE callback, encrypted OAuth store, and token refresh
runtime. Sessions are isolated by canonical server origin under
`$LABBY_HOME/cli-sessions/`. Keys and stores are private to the local user.
A per-server file lock serializes login and refresh across CLI processes.
Only explicit `login` opens a browser; unavailable or revoked saved sessions
produce an actionable authentication error during ordinary commands.

A `LABBY_MCP_HTTP_TOKEN` that the caller exported takes precedence over a saved
sign-in. One that only Labby's own `.env` holds is there for `labby serve`: CLI
commands use a sign-in saved for that server first, and that token when there is
none or it no longer works. The shared token has no owner behind it on a gateway
whose owner signs in, so owner actions refuse it and name the sign-in instead.
Plugin-selected targets continue to use only `CLAUDE_PLUGIN_OPTION_API_TOKEN`.
MCP clients that start `labby mcp` without choosing a server never inherit a
saved sign-in.

## Native loopback callbacks

At authorization, HTTP loopback redirects (`127.0.0.1`, `[::1]`, and
`localhost`) may use an OS-assigned port different from the registered URI.
This supports native clients such as `codex mcp login lab`, whose CIMD document
registers a portless callback. Only the port may differ: scheme, host, path,
and query remain exact, with no normalization or wildcard expansion. Other
redirects still require an exact registered match. Authorization-code redemption
continues to require the exact redirect URI used in that authorization request,
including its selected port, together with the PKCE verifier.

### Reverse-proxy requirements

The reverse proxy must preserve the authorization response's `Location` URI,
including the HTTP scheme for native loopback listeners. A generic rule such as
`proxy_redirect http:// $scheme://;` can silently rewrite that callback to HTTPS.
The browser then attempts TLS against an HTTP-only listener and times out before
the client sends a token request to Labby.

Disable redirect rewriting in the proxy locations serving authorization responses,
or place narrowly scoped loopback-preserving rules before a generic rewrite. For
SWAG configurations that include `proxy.conf`, these rules must precede that
include in the affected OAuth location:

```nginx
proxy_redirect http://127.0.0.1: http://127.0.0.1:;
proxy_redirect http://localhost: http://localhost:;
proxy_redirect http://[::1]: http://[::1]:;
include /config/nginx/proxy.conf;
```

These rules cover explicitly ported native callbacks. Apply the same preservation
contract to the selected provider callback (`/auth/google/callback`,
`/auth/oidc/callback` or `/login`) and any authorization/consent route that returns a client
redirect. Do not change unrelated proxy routes or disable browser TLS protections.
Validate the proxy configuration before reloading it.

Verify with a fresh browser login, a successful client token exchange, and an
authenticated MCP call. A server-side callback log alone does not prove completion.
If a callback stalls, compare the browser's full scheme/host/port with the requested
redirect and check whether Labby received the subsequent `/token` request. Never
copy authorization codes, state, or tokens into logs or support reports.

## Startup Behavior

When OAuth mode is configured, `labby serve` performs these steps at startup:

1. Validate `LABBY_PUBLIC_URL`, `LABBY_AUTH_ADMIN_EMAIL`, and exactly one
   complete selected provider configuration. Every provider requires a valid
   `LABBY_TOKEN_ENCRYPTION_KEY`; Authelia additionally requires its issuer and
   any explicitly configured private-origin/CA trust material.
2. Open the SQLite auth store in WAL mode with a non-zero busy timeout. Legacy
   plaintext Google provider rows are atomically encrypted before they can be
   served.
3. Load or generate the persisted Ed25519 signing key. Legacy RSA key files are
   quarantined and rotated on first startup after upgrade.
4. Construct only the selected provider. Explicit Google uses its fixed Google
   callback; Authelia performs bounded discovery and uses the fixed
   `/auth/oidc/callback`; `oidc` uses `/login` and is not contacted until the
   first sign-in.

Startup fails closed if any of those steps fail.

Startup also fails if:

- `LABBY_AUTH_MODE=oauth` is set without `LABBY_PUBLIC_URL`
- the selected provider configuration is incomplete, or more than one provider is configured
- OAuth is selected without `LABBY_TOKEN_ENCRYPTION_KEY`
- `LABBY_AUTH_ADMIN_EMAIL` is missing, so no provider identity is explicitly permitted
- the auth database or signing key has insecure file permissions

## Browser session scopes and domain admission

Admission (may this identity sign in?) and authority (what may it do?) are
separate. The allowlist and domain settings only admit an identity. Durable
authority comes from the access store (Teams, Projects, platform
administration); see [Access service](../services/ACCESS.md).

### Browser session scopes

On every authenticated browser request, the auth middleware
(`crates/labby-auth/src/middleware.rs`) assigns the transport scope ceiling by
admission kind:

| Admission kind | Scopes (default config) |
| --- | --- |
| Verified email equals `LABBY_AUTH_ADMIN_EMAIL` | the configured static-token scopes (`lab:read lab:admin`) |
| Any other allowlisted identity, or an Authelia or `oidc` domain-allowlisted identity | the static-token scopes with each `<prefix>:admin` lowered to `<prefix>` (`lab:read lab`) |
| Admitted only by the Viewer domain policy | `lab:read` |

Durable authority is separate: an allowlisted identity is also provisioned
into the access store on its first session read with the role chosen when it
was allowed (see [Access
service](../services/ACCESS.md#onboard-a-teammate-no-access-yet)).

An allowlist entry is therefore never an administrative grant. On `/v1`
routes, a browser session whose durable Principal holds `platform.manage`
(for example after `access.platform_admin.grant`) is raised to `lab:admin`
from the access store (`crates/labby/src/api/platform_admin_elevation.rs`).
Elevation needs a Ready access runtime; if the store is unavailable, the
session keeps its lowered scopes. Elevation does not apply to MCP routes,
OAuth JWTs, or the static bearer.

### Admin scope of OAuth clients

An MCP client gets the scopes it asks for, except that an `:admin` scope is
only for administrators:

| Inbound login | Who can be granted an `:admin` scope |
|---|---|
| Google, Authelia | an address in `LABBY_AUTH_ADMIN_EMAIL`, or a Principal that holds durable `platform.manage` in the access store |
| Linear, `oidc` | an address in `LABBY_AUTH_ADMIN_EMAIL` |

A sign-in that asks for it on behalf of anybody else is refused with
`access_denied` and issues nothing, so have the clients of other people ask for
`lab:read lab`. This includes `labby auth login`, which asks for `lab:admin`
and so works only for administrators. A client can also start with the scope in
the `401` challenge, `lab:read`. Somebody allowed with the `admin` role holds
durable `platform.manage` from their first sign-in to the web UI on, not from
their first MCP client.

On the main MCP address a client without `lab:admin`, an administrator's own
included, goes without the servers that are
[kept for administrators](../services/UPSTREAM.md#who-may-use-an-upstream).

The rule is checked again when a code is redeemed and at every refresh. When
the person is no longer an administrator, or the token is older than this rule,
the refresh is refused and the client has to sign in again. With Google that
ends this one token; with the other providers it ends all sign-ins of the
person. If the access store cannot be read, durable administrators get a
retryable server error and keep their tokens; configured administrators do not
depend on it. An access token that was already issued lasts until it expires
(`LABBY_AUTH_ACCESS_TOKEN_TTL_SECS`, one hour by default); replacing the signing
key ends all of them at once.

Machine clients and enterprise issuers are not people who sign in. A trusted
issuer decides the scopes in its assertions. A machine client can ask for the
scopes in its `scopes` list; without that list it can ask for every supported
scope, `lab:admin` included, so always set one.

Consequences for operators:

- `requires_admin` actions (for example `setup` drafts, `snippets`,
  `server_logs`, `doctor`, and `browser` admin actions) are available to
  the configured admin's browser session and to Principals granted
  `platform.manage`, not to every allowlisted colleague.
- To give a colleague administrative reach, either allow their email with the
  `admin` role (which grants `platform.manage` at first sign-in) or grant it
  durably later with `access.platform_admin.grant` on their `principal_id`.
  Allowing an email with the default `member` role does not do it.

### Domain allowlist behavior by provider and surface

`LABBY_AUTH_ALLOWED_EMAIL_DOMAINS` is evaluated in three places, and they do
not agree today:

| Check | Google | Authelia, `oidc` |
| --- | --- | --- |
| Login callback (`crates/labby-auth/src/authorize.rs`, `check_email_allowlist`) | matches the provider `hd` claim | matches the verified email domain |
| Browser-session re-check on each authenticated request (`middleware.rs`, `sqlite.rs` `find_authorized_bound_browser_session`) | domain list is not passed; a domain-only session is not authorized. Unless the Viewer domain policy matches, the identity is revoked and the request returns `401` | matches the email address suffix |
| MCP team auto-provision: OAuth-delegated requests on a project-bound protected route whose upstreams include `team-depot` (`crates/labby/src/api/protected_mcp_route.rs` → `AuthState::is_current_identity_authorized` → `is_email_authorized`) | matches the email address suffix, not `hd` | matches the email address suffix |

In practice, a Google user admitted only by domain can complete the login
callback but does not keep a browser session past the first authenticated
request (unless the Viewer domain policy admits them). The same user can be
auto-provisioned as a Project member through a project-bound protected MCP
route, where the match is on the address suffix rather than on `hd`.

> **Open issue.** This per-surface inconsistency is known (review finding
> SEC-M1 on PR #637) and a product decision on the intended rule is pending.
> Until it is resolved, do not rely on `LABBY_AUTH_ALLOWED_EMAIL_DOMAINS` for
> Google browser access, and treat it as able to admit MCP auto-provisioning
> by address suffix. Use explicit allowlist entries or the
> [Viewer domain policy](../services/ACCESS.md#automatic-viewer-membership)
> instead.

Linear and Verified team MCP require explicit email admission rather than a domain
allowlist. Verified team MCP also does not allow automatic Viewer-by-domain admission.

### Identities and Principals

Labby keys a Principal on the provider issuer plus subject, not on the email
address. Each IdP account is a separate Principal. A second account (for
example a personal Google account next to a work account) is a different
Principal even when a person owns both, and it signs in as `unprovisioned`
until it is onboarded. Merging Principals is not supported. Identities are linked
only by the bootstrap owner's
[owner-link](../services/ACCESS.md#owner-identity-link) and by an
[identity move](../services/ACCESS.md#identity-move) to another login.

## Owner bootstrap and project-bound credentials

Labby supports two separate first-owner flows:

- `POST /v1/access/bootstrap-owner` remains the inbound-provider-backed browser flow. It
  requires the authenticated browser session, CSRF token, `lab:admin`, the
  canonical external identity, and an email matching
  `LABBY_AUTH_ADMIN_EMAIL`.
- `labby auth bootstrap` is the direct-local operator flow documented
  in [Local access bootstrap](../guides/LOCAL_ACCESS_BOOTSTRAP.md). Eligibility
  comes only from a one-time 256-bit proof prepared offline while the
  installation is pristine. Loopback location by itself grants nothing.

The local flow binds the first owner, default Project, already-published
Loadout, protected route, resource, audience, ordered scopes, installation
generation, and client-generated credential digest in one access-store
transaction. It does not depend on OAuth being configured. Its consume,
status, and cleanup routes accept `X-Labby-Bootstrap-Proof` only from a direct
loopback or Unix peer, reject forwarded authority, return uniform
non-enumerating denials, and set private no-store/no-referrer response headers.

Issued `lby_pc_v1_...` product credentials are distinct from OAuth access
tokens and from `LABBY_MCP_HTTP_TOKEN`. Every request revalidates the source
credential, project membership, policy epochs, published Loadout/route
generations, resource, audience, and scopes. Revocation therefore immediately
denies both the credential and browser sessions derived from it, even if
best-effort session-row cleanup has not completed. Labby's main MCP address
accepts such a credential only when it is bound to that address, so one that is
bound to a protected route works at that route.

`POST /token` continues to exchange OAuth grants only; it never consumes a
bootstrap proof or issues a project credential. Never edit the access database,
forge credential rows, or treat loopback reachability as bootstrap authority.

## Registration and Authorize Flow

OAuth mode exposes:

- `POST /register`
- `GET /authorize`
- `GET /auth/google/callback`
- `GET /auth/oidc/callback`
- `GET /login` (only with `oidc`)
- `GET /native/callback`
- `POST /native/poll`
- `POST /token`

Registration rules in the initial launch:

- loopback redirect URIs are always accepted
- native-app private-use URI redirects are always accepted
- when no explicit redirect allowlist is configured, Labby seeds common ChatGPT/Claude callback patterns
- explicit `LABBY_AUTH_ALLOWED_REDIRECT_URIS` or `[auth].allowed_client_redirect_uris` values replace the product defaults
- unlisted public HTTPS redirect URIs are rejected unless a configured pattern matches them
- `https://*` is supported as an explicit operator opt-in for trusting any HTTPS DCR callback
- `POST /register`, `/authorize`, and hosted browser-login initiation are process-locally rate limited
- new login/authorization state is rejected once the pending non-expired state cap is reached
- `/authorize` answers `422` without a redirect when a parameter is too long: `client_id`,
  `redirect_uri` and `resource` may have 2,048 bytes, `state` and `scope` 4,096, and
  `code_challenge` 128. A browser login whose `return_to` is longer than 4,096 bytes returns to
  the start page

### Dynamic registration responses

The registration endpoint uses the [RFC 7591](https://www.rfc-editor.org/rfc/rfc7591)
wire contract, including through the product HTTP router:

- A successful registration returns HTTP `201 Created`, the registered redirect
  URIs, a client ID, and `token_endpoint_auth_method: "none"`. These public clients
  do not receive a client secret; authorization still requires PKCE and consent.
- A rejected redirect returns HTTP `400` with `error: "invalid_redirect_uri"`.
  Missing, empty, or malformed registration metadata returns HTTP `400` with
  `error: "invalid_client_metadata"`.
- Responses include `Cache-Control: no-store` and `Pragma: no-cache`.
  Body-size limits and registration rate limits remain in force: oversized bodies
  return `413`, and rate-limited requests return `429` with `Retry-After`.
- Registration errors use OAuth `error` / `error_description` fields, not the
  product `kind` / `message` envelope. Diagnostic kinds and request correlation
  remain available in server logs. Rejected callback query values and internal
  storage errors are not reflected in registration error descriptions.

### Gemini custom connected apps

When Gemini reports that automatic registration failed, inspect the correlated
`POST /register` response before supplying manual credentials. Discovery success
alone does not establish successful registration or a completed OAuth flow.

Copy the redirect URI from Gemini's dialog, then verify every callback actually
submitted for registration. The copied primary callback alone may not suffice.
Google documents primary and sandbox callback hosts. A live Gemini custom-app
registration submitted six URLs: both `/r/` and `/a/` paths on the primary,
sandbox, and test hosts, all with the same exact partner ID:

```text
https://oauth-redirect.googleusercontent.com/r/<partner-id>
https://oauth-redirect-sandbox.googleusercontent.com/r/<partner-id>
https://oauth-redirect-test.googleusercontent.com/r/<partner-id>
https://oauth-redirect.googleusercontent.com/a/<partner-id>
https://oauth-redirect-sandbox.googleusercontent.com/a/<partner-id>
https://oauth-redirect-test.googleusercontent.com/a/<partner-id>
```

These are observed callback shapes, not a blanket list to trust. A missing
callback rejects the entire registration. Compare the rejected URI fingerprint
with the exact callback under investigation, and use the logged redirect origin
and callback count to distinguish the submitted bundle from the dialog's copied
URI. The server reports up to 16 rejected origins per request so a client with
multiple callback variants can be diagnosed in one attempt. Rejection logs do
not expose callback paths, query values, or userinfo.

Append only the verified exact addresses to the existing
`LABBY_AUTH_ALLOWED_REDIRECT_URIS` value or, when no environment override exists,
`[auth].allowed_client_redirect_uris`. Preserve existing client entries and the
exact partner ID. Do not allow every Google-hosted callback or use `https://*`
just to make registration succeed.

Environment values take precedence over TOML and explicit lists replace product
defaults. Apply the change through the supported operator configuration flow,
restart the service in a controlled maintenance step, and verify the running
process loaded the new value. A source-code default or a TOML-only change cannot
replace an active environment override.

Then repeat the connection in Gemini, acknowledge its custom-app security and
privacy consent, and verify registration, browser consent, token exchange, and an
authenticated read-only MCP call. Do not paste the gateway
bearer token or the upstream Google OAuth application secret into Gemini's client
secret field. Those credentials belong to different authentication boundaries.

See [Google's custom app guide](https://support.google.com/gemini/answer/17209137)
and [Google Account Linking registration](https://developers.google.com/identity/account-linking/registration).

### Sign-in provider in the metadata

`/.well-known/oauth-authorization-server` has `sign_in_provider`, a Labby
extension: `google`, `authelia`, `linear`, `mcp_team` or `oidc`. A signed-out
client uses it to put the provider's name on its sign-in button. Clients must
accept its absence and values they don't know, and show a plain sign-in button.

### Client ID metadata documents

Clients may skip `POST /register` entirely and use a Client ID Metadata
Document (CIMD) — an HTTPS URL as the `client_id`, per
`draft-ietf-oauth-client-id-metadata-document`. Labby advertises this with
`client_id_metadata_document_supported: true`. Document rules:

- `client_id` in the document must exactly equal the URL it was fetched from
- `client_name` and at least one `redirect_uris` entry are required, and every
  redirect URI is held to the same allowlist as DCR registration
- `token_endpoint_auth_method` names the client's preferred method and must be
  `none` or `private_key_jwt`. A client that can authenticate more than one way
  may also publish `token_endpoint_auth_methods_supported`; Labby accepts any
  method in that set, and every listed method must also be one of the two.
  Omitting the field means the preference is the only accepted method. Note
  that `token_endpoint_auth_methods_supported` is an RFC 8414 *authorization
  server* metadata name; ChatGPT's connector publishes it in its **client**
  document, and Labby honours it there rather than rejecting a client for
  using a method it advertises
- a set containing `private_key_jwt` still requires keys, even when the
  declared preference is `none`
- a `private_key_jwt` document must publish its public keys, either inline as
  `jwks` or by reference as `jwks_uri` (the form ChatGPT's connector uses).
  Inline keys take precedence and suppress the `jwks_uri` fetch
- a `jwks_uri` must pass the shared SSRF preflight (HTTPS, no private,
  loopback, link-local, CGNAT, or private-TLD host); an unusable one is
  rejected at `/authorize` rather than deferred to `/token`
- the referenced key set is fetched lazily at client-assertion validation and
  cached by URL; a `kid` that is absent from the cached set forces a refetch,
  so client key rotation does not have to wait out the cache TTL

Flow summary:

1. A client registers a loopback redirect URI, a native-app URI, a product-default callback URI, or one that matches the configured allowlist.
2. The client sends the user to `/authorize` with `response_type=code`.
3. Labby stores the request state, generates PKCE data, and redirects to the
   selected provider.
4. The selected provider redirects back to its exclusive callback:
   `/auth/google/callback` for Google, `/auth/oidc/callback` for Authelia,
   `/login` for `oidc`, `/auth/linear/callback` for Linear, or
   `/auth/mcp-team/callback` for Verified team MCP.
5. Labby enforces the merged allowlist: `LABBY_AUTH_ADMIN_EMAIL`, configured
   Workspace domains, and the current SQLite-backed allowed-user list managed
   through settings. The id_token's `email_verified` claim is required —
   unverified accounts are rejected even when an address or domain matches.
   Browser-login callers receive a 401; OAuth-client callers receive an RFC
   6749 §4.1.2.1 redirect with `error=access_denied`.
6. Labby exchanges the provider code server-side, stores a local authorization
   code, and redirects the client back to its registered redirect URI with the
   local code.
7. The client exchanges that local code at `/token` for a Labby access token.
   Google may also yield a renewable Labby grant when it granted upstream
   offline access; Authelia and `oidc` renewal is local-policy-only.

Google access and refresh tokens remain server-side only.

### Server-hosted native callback polling

Native clients that register Labby's advertised `native_callback_endpoint`
start authorization by requesting `/authorize` with
`Accept: application/vnd.labby.native-oauth-start+json`. Labby returns a
no-store JSON object containing `authorization_url` and an independent,
high-entropy `poll_token`. The client opens `authorization_url`, then sends
`POST native_poll_endpoint_v2` with JSON `{ "poll_token": "..." }` until it receives the one-shot local
authorization code.

The caller-provided OAuth `state` remains CSRF and callback correlation only;
it is never accepted as a polling credential. Labby stores only a SHA-256 hash
of `poll_token`, binds that hash to the pending client/redirect/PKCE request,
and transfers it to the one-shot result only after the provider callback has
redeemed the matching server state. A request that knows `state` but not the
server-generated `poll_token` receives `202 Accepted` and cannot retrieve the
code.

The polling credential never appears in a URI or redirect and therefore does
not enter access logs, browser history, proxy request targets, or Referer
headers. Both start and poll responses use `Cache-Control: no-store`.

This contract is advertised only through `native_poll_endpoint_v2` plus
`native_authorization_start_media_type`. The legacy `native_poll_endpoint`
field is deliberately absent. Clients that only know the legacy field
consequently fall back to their loopback OAuth flow instead of attempting
state-keyed polling. Deploy the Labby server first; upgraded clients then
discover v2 automatically. Old and new clients remain safe during a rolling
upgrade.

Google-specific notes:

- Labby sends `access_type=offline` when redirecting to Google so the provider can issue a refresh token
- Labby sends `prompt=consent` unless exactly one allowed email already has a
  reusable provider credential for the configured Google client ID. That
  credential is shared across downstream DCR/CIMD clients for the same subject.
- if Google does not return an upstream refresh token, Labby reuses the subject's
  stored credential only when it matches the configured Google client ID. Without
  either credential, the callback fails with `server_error` and requests
  reconnection with offline access; it does not complete login without a
  renewable credential.
- Labby validates the Google `id_token` cryptographically against Google JWKS and rejects tokens with the wrong issuer, audience, or expiry before minting any local identity

## Browser-Local Callback Forwarding

Labby also ships a local OAuth callback forwarder for browser-side machines:

```bash
labby auth relay local --machine node-a --port 38935
labby auth relay local --forward-base http://node.internal.example:38935/callback/node-a --port 38935
```

This helper exists for cases where:

- the browser receives a loopback redirect on one machine
- the actual OAuth client callback listener is running on another machine
- you need to forward the final callback request without reimplementing the OAuth flow

Important constraints:

- `relay-local` binds only to `127.0.0.1:<port>` on the browser machine
- it forwards only the final callback request
- it forwards only a callback-safe header allowlist; `Cookie`,
  `Authorization`, and similar ambient credentials are stripped
- it mirrors only a callback-safe response header allowlist; `Set-Cookie` and
  other credential-bearing response headers are not relayed back through the
  localhost helper
- it does not mint tokens, store PKCE state, or complete the OAuth exchange itself
- the real client listener must already be running and reachable before the callback arrives

## Public Callback Relay

Labby can also serve the public Codex MCP OAuth callback relay at:

```text
https://callback.example.com/callback/<machine>
https://callback.example.com/callback/<machine>/<suffix>
```

This is for remote, headless, or cross-namespace clients whose browser cannot
reach the client's local loopback listener directly. Regular non-headless
desktop clients should keep local loopback callbacks where possible.

Client configuration example:

```toml
mcp_oauth_callback_url = "https://callback.example.com/callback/devhost"
```

The public relay is transport-only. It forwards the final callback request to
the registered machine target; Codex or the MCP client still owns PKCE, state
validation, and token exchange.

Public relay constraints:

- public callback routes are unauthenticated: `GET|POST /callback/<machine>[/*suffix]`
- admin mutation lives under authenticated `/v1/oauth/relay/*` and requires `lab:admin`
- targets must be `http://<tailscale-ip>:38935/callback/<machine>` (host in the Tailscale CGNAT range `100.64.0.0/10`, e.g. `http://100.99.0.1:38935/callback/devhost`) with no userinfo, query, or fragment
- query strings, request bodies, auth headers, cookies, `code`, `state`, and full target URLs are not logged
- forwarding does not follow redirects and strips `Location` and `Set-Cookie`
- `/healthz` is shallow: process alive, relay enabled, registry loaded
- deep target reachability belongs in explicit doctor checks:

```bash
labby doctor relay --probe-targets --json
```

Admins can also manage the registry under **Settings › OAuth relay** or with the
[`oauth_relay` service](../services/OAUTH_RELAY.md), which check one machine at a
time and list the `[oauth.machines]` targets too.

The registry is separate from `[oauth.machines]` and is stored at:

```text
~/.labby/oauth-public-relay/registry.json
```

Offline registry management:

```bash
labby auth relay registry list --json
labby auth relay registry check --machine devhost
labby auth relay registry import --file /tmp/callback-relay-registry.json --json
labby auth relay registry register \
  --machine devhost \
  --target-url http://100.99.0.1:38935/callback/devhost
labby auth relay registry disable --machine devhost
labby auth relay registry enable --machine devhost
labby auth relay registry remove --machine devhost
```

CLI registry mutations write the sidecar file and report
`restart_required: true`; restart `labby serve` to refresh a running server's
in-memory snapshot. The authenticated admin API and the `oauth_relay` service
update the live snapshot and the sidecar together, and start from the sidecar as
it is, so a machine the CLI registered meanwhile is kept. Registry imports are all-or-nothing: any quarantined
machine or invalid target rejects the import without replacing the active
registry.

For the production cutover and rollback procedure, see
[CALLBACK_RELAY.md](./CALLBACK_RELAY.md).

## Codex MCP OAuth Client Setup

Codex desktop clients usually do not need callback relay settings. When the
browser and the `codex` process run on the same local machine, configure only the
MCP server URL and run the native login flow:

```toml
[mcp_servers.labby]
url = "https://labby.example.com/mcp"
```

```bash
codex mcp login labby
```

Use callback override settings only when the browser cannot reach Codex's
temporary local callback listener directly. Common examples are SSH sessions,
remote dev boxes, WSL/browser splits, dev containers, and headless Linux hosts.
In that shape, Codex still owns the PKCE state and token exchange; the relay only
transports the final browser callback to the waiting Codex process.

```toml
mcp_oauth_callback_port = 38935
mcp_oauth_callback_url = "https://callback.example.com/callback/<machine>"

[mcp_servers.labby]
url = "https://labby.example.com/mcp"
```

The public relay must also have a matching machine target that forwards to the
exact callback path on the Codex host, for example:

```text
https://callback.example.com/callback/devhost
  -> http://100.99.0.1:38935/callback/devhost
```

For Linux sessions without a usable desktop keyring or D-Bus session, prefer
file-backed MCP OAuth credentials:

```toml
mcp_oauth_credentials_store = "file"
```

This is mainly a headless/SSH workaround. Do not force it for ordinary desktop
clients where the platform credential store works.

### Using non-loopback redirect URIs

Loopback redirect URIs are always accepted by `labby-auth`. Native-app private-use
URI schemes such as `cursor://...`, `warp://...`, `vscode://...`, and
`com.raycast:/...` are also accepted without per-client allowlist entries.

The Labby gateway product seeds common browser-based MCP callback patterns for
ChatGPT and Claude when no explicit redirect allowlist is configured. It does
not trust every HTTPS callback by default. This keeps common ChatGPT/Claude
connectors working out of the box while preserving an operator-controlled
boundary for other public HTTPS callbacks. Arbitrary non-loopback `http://`
callbacks remain blocked.

Configure extra allowed redirect URI patterns with either:

- `LABBY_AUTH_ALLOWED_REDIRECT_URIS`
- `[auth].allowed_client_redirect_uris`

Example for an additional HTTPS callback relay:

```env
LABBY_AUTH_ALLOWED_REDIRECT_URIS=https://callback.example.com/callback/*
```

```toml
[auth]
allowed_client_redirect_uris = [
  "https://callback.example.com/callback/*",
]
```

Labby advertises and enforces RFC 9207 authorization-response issuer binding, so
current ChatGPT custom MCP connectors should select the stable redirect
`https://chatgpt.com/connector_platform_oauth_redirect` together with the stable
CIMD client ID `https://chatgpt.com/oauth/client.json`. The callback-ID form
`https://chatgpt.com/connector/oauth/{callback_id}` is ChatGPT's fallback for an
authorization server that does not meet those issuer-identification
requirements; it remains allowlisted for compatibility, not as the preferred
Labby path. Labby's product defaults cover both forms plus the legacy
`https://chatgpt.com/aip/plugin-callback`, Claude's
`https://claude.ai/api/mcp/auth_callback`, and Google Antigravity's
`https://antigravity.google/oauth-callback`. These are redirect allowlist entries,
not client identifiers: a ChatGPT or Antigravity CIMD client still uses its exact HTTPS
metadata-document URL as `client_id`, and Labby validates the document as
described above. Treat the stable CIMD URL as the client ID, not as a redirect
URI or an authorization-server metadata location. Other
browser-based clients, such as Gemini, VS Code, Zed, Cursor, Windsurf, Cline,
Roo Code, Kilo Code, Droid, OpenClaw, Hermes, and future MCP
clients, may use different HTTPS domains. Add those patterns explicitly as they
are verified, or configure `https://*` only when you intentionally accept the
risk of trusting any HTTPS DCR callback.

Patterns are matched as structured URLs, not raw substrings:

- scheme and port must match exactly
- host wildcards are allowed only as full labels, e.g. `https://*.example.com/callback` or `https://callback.*.tv/callback/*`
- path and query may use simple `*` wildcards
- partial host-label globs such as `https://callback.example.com*` are rejected and do not safely scope a trust boundary

Use this only for redirect URIs you explicitly operate or trust.

## Runtime JWT Validation

Bearer clients send `Authorization: Bearer <token>` to protected routes.
Browser-capable routes also accept authenticated session cookies, with CSRF
checks on mutations. Project credentials use their separate access-store
validation path; the JWT steps below describe OAuth bearer validation.

Validation steps:

1. Decode the JWT header to extract the `kid` (key ID).
2. Look up the signing key in the cached JWKS.
3. If the `kid` is unknown, trigger an eager JWKS refresh (see caching below).
4. Validate the JWT signature using one of the supported algorithms.
5. Validate the `iss` claim matches the configured issuer.
6. Validate the `aud` claim matches the configured audience.
7. Extract scopes from the `scope` claim (space-separated string) or the `scp` claim (JSON array).

Labby-issued access JWTs also require a nonempty `azp` authorized-party client
ID with no leading or trailing whitespace. The verified value is carried in a
separate request extension and exposed as optional `authorized_client_id` in
[gateway client observations](../services/GATEWAY.md#inbound-clients). It is
not derived from the self-declared MCP client name/version. A token issued with
a refresh token also has `grant_family`, a random name of that grant which stays
the same when it is renewed. It is no credential. Open agent host connections
use it to end with their own grant. Machine, enterprise and older tokens do not
have it. Source:
[JWT validation](../../crates/labby-auth/src/jwt.rs) and
[auth middleware](../../crates/labby-auth/src/middleware.rs).

### Supported Algorithms

- Labby-issued access tokens: EdDSA (Ed25519)
- Google ID tokens: RS256 verification only

### Scopes

Current Labby tokens use the standard space-delimited `scope` claim.

### AuthContext

On successful validation, an `AuthContext` is injected into the request extensions:

- `sub` — the authenticated user/client identifier from the `sub` claim.
- `scopes` — granted scopes.
- `issuer` — token issuer.

Downstream handlers can read `AuthContext` from request extensions for audit trails and scope-gated access.

Signature-valid access tokens minted before canonical identity provenance was
introduced still receive `AuthContext` for compatibility with ordinary
authenticated routes. They do not receive a `VerifiedIdentity` extension, so
project/access boundaries and other identity-gated handlers fail closed.
Malformed, incomplete, or conflicting provenance remains an authentication
failure rather than falling back to this legacy-token behavior.

## Token Exchange

`POST /token` supports:

- `grant_type=authorization_code`
- `grant_type=refresh_token`
- `grant_type=client_credentials` when a machine client is configured
- `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer` when an enterprise
  issuer is configured

Current constraints:

- authorization-code redemption is atomic and single-use
- Google renewable grants require a reusable subject-scoped Google refresh
  credential; Authelia grants renew against local policy without an IdP refresh token
- successful refresh grants atomically rotate the local refresh token; the old
  token cannot initiate another rotation. An exact bounded retry may return
  the persisted successor response after current authorization is revalidated;
  this recovery path does not mint another token
- `POST /revoke` implements idempotent refresh-token revocation
- machine clients are preregistered out of band with
  `LABBY_AUTH_MACHINE_CLIENTS_JSON` and authenticate with `client_secret_basic`
  or RFC 7523 `private_key_jwt`
- trusted enterprise ID-JAG issuers are configured with
  `LABBY_AUTH_ENTERPRISE_ISSUERS_JSON`; assertions must use
  `typ=oauth-id-jag+jwt` and are issuer, audience, client, resource, scope,
  expiry, signature, and replay validated
- successful and failed `/token` responses must send `Cache-Control: no-store`
  and `Pragma: no-cache`

Example machine-client configuration:

```json
[
  {
    "client_id": "ci-agent",
    "client_secret": "load-this-from-a-secret-manager",
    "scopes": ["lab"],
    "resources": ["https://lab.example.com/mcp"]
  }
]
```

For `private_key_jwt`, omit `client_secret` and provide a standard `jwks`
document — machine clients are preregistered, so they carry inline keys only,
unlike CIMD clients which may also publish `jwks_uri`. Enterprise issuer
entries use `issuer`, either `jwks_uri` (HTTPS) or
an inline `jwks`, and an optional `allowed_client_ids` list. Remote CIMD and
JWKS reads reject redirects, non-HTTPS URLs, private/loopback DNS results, and
oversized CIMD responses; successful documents are cached according to
`Cache-Control: max-age`.

### Tokens tied to the client (DPoP)

Experimental, and off by default. [DPoP](https://www.rfc-editor.org/rfc/rfc9449.html)
ties a token to a key that only the client has: each request carries a fresh
signature (a proof), so a stolen token alone is useless. Labby follows the
[MCP profile](https://github.com/modelcontextprotocol/ext-auth/blob/main/specification/experimental/dpop.mdx)
at the revision recorded in `labby_runtime::mcp_extensions`.

```toml
[mcp.extensions.dpop]
enabled = true
```

Saving `config.toml` applies it without a restart. The setting covers both
directions; for Labby as a client of connected servers, see
[UPSTREAM.md](../services/UPSTREAM.md#tokens-tied-to-labby-dpop).

While it is on:

- Both metadata documents carry `dpop_signing_alg_values_supported: ["ES256"]`,
  and a 401 that carries a `Bearer` challenge has a second `DPoP` one.
- A client that sends a `DPoP` proof to `/token` gets a token with `cnf.jkt` and
  `token_type: DPoP`. A public client's refresh token needs the same key from
  then on, and so does that of any client that may come without a credential. A
  client that can only authenticate with `private_key_jwt` is tied by that key
  instead, and gets a bearer token if it refreshes without a proof. `dpop_jkt` on `/authorize` ties the code as well.
- A client that sends no proof gets the same bearer tokens as before. Labby never
  sets `dpop_bound_access_tokens_required`. A client registered with
  `dpop_bound_access_tokens: true` gets no bearer tokens.

A bound token is accepted only with `Authorization: DPoP <token>` and one
`DPoP` header whose proof names the method, the address, and the token, is
within five minutes of now, and was not used before. As a bearer it gets a 401
with `invalid_token`; a bad proof gets a 401 with `invalid_dpop_proof`.

Turning the setting off stops the advertising and new bindings, except for
clients registered with `dpop_bound_access_tokens: true`, which never get a
bearer token. Tokens and grants that are already bound keep needing their proof, so turning it off never
makes one a bearer token.

Limits:

- The setting does nothing for the static bearer token, product credentials,
  browser sessions and stdio, which have no token to tie.
- A proof is for one hop. Labby cannot pass a caller's proof on to a connected
  server; it uses its own sign-in there.
- Used proofs are remembered in memory, per process: the latest 65,536 of them.
  After a restart, or above that number in five minutes, an older proof is
  limited by its age alone. The limit is shared by all clients. Labby does not ask for nonces.
- The session-message bridge takes its token outside the `Authorization`
  header, and an agent host connection checks a machine client again with the
  headers it opened with. Neither can carry a new proof, so a bound token is
  refused there.
- Behind a reverse proxy the proof's address must be the public one, so
  `LABBY_PUBLIC_URL` must be right.

### Auth Failure Semantics

Labby distinguishes unauthenticated callers from internal auth outages.

Rules:

- `/auth/session` returns an unauthenticated result only when the request truly
  lacks a valid session
- auth store, signing-key, provider, or persistence failures stay 5xx-class and
  use canonical error envelopes
- `/auth/logout` failures are surfaced as structured errors rather than being
  treated as best-effort success
- provider-facing logs must preserve stable `kind` classification when transport,
  status, decode, or grant failures happen

Browser-session introspection semantics:

- `GET /auth/session` returns `200` with `authenticated: false` only for a true
  logged-out outcome
- the same payload includes `login_available` so browser clients can suppress
  the hosted-login CTA when OAuth browser login is not configured
- **Settings > Sign-in providers** shows **Browser sign-in** as Active only when
  `login_available` is `true`. A server that offers only the bearer token shows
  it as Off, also to an operator who signed in to the console with that token
- a request that carries `Authorization: Bearer <LABBY_MCP_HTTP_TOKEN>` gets
  `authenticated: true` with `sub: "static-bearer"` and an empty `csrf_token`
  (CSRF is unnecessary for bearer-authenticated requests). Its authority is
  resolved like any other identity (see the field table under
  [Frontend Expectations](#frontend-expectations)): `is_admin` is `true` in the
  `transport` state, and in the `ready` state only when the resolved Principal
  holds `platform.manage`. This lets automation tooling (e.g.
  `agent-browser --headers`) drive the UI alongside OAuth browser users
- internal failures from session lookup, persistence, signing, or provider
  coordination remain structured 5xx responses instead of collapsing into
  `authenticated: false`

### Access owner bootstrap

`POST /v1/access/bootstrap-owner` is mounted only when OAuth browser state is
configured and is stricter than ordinary `/v1` routes. It accepts only an OAuth browser session with a matching `X-CSRF-Token`,
middleware-derived canonical `VerifiedIdentity`, `lab:admin`, and an
authenticated email equal to `LABBY_AUTH_ADMIN_EMAIL`. The email is the
eligibility gate for this initial operation; the durable Principal link uses
the verified provider issuer and subject.

Bearer authentication, static/local credentials, MCP, CLI, stdio, and loopback
origin do not substitute for those requirements. Success returns only
`{"status":"created"}` or `{"status":"already_applied"}` with
`Cache-Control: private, no-store`; handler failures use the canonical agent error
envelope, while authentication and CSRF failures retain the shared auth-middleware
envelope. Without OAuth browser state, the route is absent and returns `404`
before body validation. See [Access Owner Bootstrap](../services/ACCESS.md).

The access-control database is separate from the OAuth authorization store. It
is fixed at the absolute path `$LABBY_HOME/access.db` (default
`~/.labby/access.db`); `LABBY_AUTH_SQLITE_PATH` does not relocate it. A
gateway-subset protected route opts into Project authorization context with
`target.project_id`. Route add/test accept `--project-id`; update preserves the
current binding unless `--project-id` replaces it or `--clear-project-id`
explicitly removes it.

Allowlist removal is an immediate revocation boundary for renewable browser
and upstream credentials and for the durable access the entry granted.
`DELETE /v1/auth/allowed-emails/{email}` first revokes, in the access store,
the Initial Team membership, default-Project membership, and platform
administrator grant that allowlist admission created for every
provider-verified identity of the email (audited as
`access.allowlist.revoke`; see [Access](../services/ACCESS.md#onboard-a-teammate-no-access-yet)).
For the optional MCP Team onboarding policy, its original automatic Member grant
is revoked too (audited as `access.mcp_team_onboarding.revoke`); other Teams and
manually changed Team roles remain. Labby then resolves every subject associated with the email and atomically removes
the allowlist entry, browser sessions, local refresh grants, pending
authorization codes, and central Google provider credentials while advancing
the provider revocation epochs. Before the request succeeds, Labby also evicts
the subjects from its OAuth client cache and drains their generic,
subject-scoped, relay, and task-retained upstream peers. A later upstream use
must therefore authorize again instead of reusing an old credential or
connection.

Already-issued signed access tokens are stateless and therefore remain usable
only until their configured `LABBY_AUTH_ACCESS_TOKEN_TTL_SECS` expiry (3600
seconds by default); removal prevents them from being renewed. This bounded
residual lifetime is the only intentionally non-immediate part of allowlist
revocation.

### Frontend Expectations

The web UI and server-side frontend adapter must treat auth state as a three-way
 distinction:

- `loading`
- `unauthenticated`
- `auth_error`

They must also:

- capture response `x-request-id` values on failures
- avoid showing a hosted-login CTA unless hosted login is actually available
- keep the sign-in methods the server last advertised when a session check is
  refused (`401` or `403`) or fails, because those answers do not state them
- invalidate or refresh cached session state when later requests fail with
  `auth_failed` or a CSRF-style `validation_failed` response
- not treat unrelated validation failures as implicit logout/session-expiry events

#### `GET /auth/session` authenticated body

An authenticated response always carries `authority_state`, which is one of
three values (`crates/labby/src/api/browser_session.rs`,
`authenticated_session_body`):

| `authority_state` | Meaning | `authority` | `remediation` |
| --- | --- | --- | --- |
| `ready` | The identity is linked to a durable Principal. | `{principal_id, organization_id, authority_generation}` | absent |
| `transport` | No durable access store exists on this process yet (owner bootstrap has not run or is still pending, the store was unavailable as Labby started, or this process is not the lifecycle owner). Authority is projected from the transport credential only. The UI offers owner setup when `owner_bootstrap_available` is true and shows "No access yet" otherwise. | `null` | text telling the operator to complete owner bootstrap |
| `unprovisioned` | The identity signed in, but no Principal link exists. The UI shows "No access yet". Signing out and in again does not change this. | `null` | "This identity is authenticated but has no access authority yet. Ask an administrator to add this identity to a team." |

The server `remediation` string is canonical; the web UI shows it and falls
back to a built-in one only when the field is absent. The exception
is a `transport` session that is not offered owner setup: it gets the UI's own
text, because the server's describes a step that person cannot take. Onboarding
steps are in [Onboard a teammate](../services/ACCESS.md#onboard-a-teammate-no-access-yet).

Other fields present in all three states: `authenticated`, `login_available`,
`is_admin`, `is_configured_admin`, `user` (`sub`, `email`), `project_id`,
`project`, `owner`, `organization_id`, `teams`, `projects`, `capabilities`,
`authority_generation`, `expires_at`, `csrf_token`, and
`owner_bootstrap_available`. In the `transport` and `unprovisioned` states the
lists are empty and the IDs are `null`.

- `is_admin` is `true` in `ready` only when `capabilities` contains
  `platform.manage`; in `transport` it reflects whether the transport
  credential carries `lab:admin`; in `unprovisioned` it is always `false`.
- `is_configured_admin` is `true` only for a browser session whose email is
  listed in `LABBY_AUTH_ADMIN_EMAIL`, in every authority state. It is the
  predicate the administrator-list (`setup.settings.env.update` for the
  `authentication` section) and allowlist (`/v1/auth/allowed-emails`) routes
  enforce; `is_admin` alone, which every allowlist-admitted admin holds, does
  not reach them. The web UI shows those controls only when it is `true`.
- `owner_bootstrap_available` is `true` only when `authority_state` is
  `transport` and the caller is an OAuth browser session for the same subject,
  holding `lab:admin`, whose email equals `LABBY_AUTH_ADMIN_EMAIL`. It is always
  `false` for the static bearer, for project sessions, and for every
  `unprovisioned` identity. The UI offers owner setup only when it is `true`.

Development bypass (`web_ui_auth_disabled`) returns a different, dev-only
shape: `authenticated: true`, `login_available: false`, `is_admin: true`,
`is_configured_admin: true`, `dev_authority_bypass: true`, a synthetic `labby-dev` user, and an empty
`csrf_token`, with no `authority_state` or `owner_bootstrap_available`.

`/auth/session` and `/v1/access/owner-link/consume` are registered in
`crates/labby/src/api/openapi.rs` and appear in the generated OpenAPI document
and [route catalog](../generated/api-routes.md). Update their authored schemas
and regenerate when those contracts change; do not hand-edit generated files.

### OAuth Error Kinds

Most auth-route failures use the canonical error envelope described in
[Errors and recovery](../dev/ERRORS.md).

Documented auth-specific exception:

- `invalid_grant` remains a stable OAuth token/authorization error for
  authorization-code and refresh-token redemption failures such as expired,
  unknown, or mismatched grants
- `oauth_needs_reauth` is returned with `401 Unauthorized` when Google rejects
  the provider refresh token with `invalid_grant`; the client must reconnect to
  complete a new interactive authorization flow

## RFC 9728 Protected Resource Metadata

Labby exposes a metadata endpoint so MCP clients can discover which authorization server to use:

```http
GET /.well-known/oauth-protected-resource
```

This endpoint is **unauthenticated** — clients need it before they have a token.

Response:

```json
{
  "resource": "https://lab.example.com",
  "authorization_servers": ["https://lab.example.com"],
  "scopes_supported": ["lab:read", "lab", "lab:admin"],
  "bearer_methods_supported": ["header"]
}
```

### WWW-Authenticate Header

When a request fails authentication (401), the response includes:

```http
WWW-Authenticate: Bearer resource_metadata="https://lab.example.com/.well-known/oauth-protected-resource", scope="lab:read"
```

This header is only included when `LABBY_PUBLIC_URL` is configured. If not, the
header is omitted rather than advertising localhost. Challenges for read-only
discovery use `scope="lab:read"`; execution and administrative operations may
step up to `lab` or `lab:admin` without changing the protected resource.

## Gateway-Managed Route Metadata

Gateway-managed protected MCP routes publish route-specific OAuth protected
resource metadata under the public route host:

```http
GET /.well-known/oauth-protected-resource/<route-path>
```

For a route configured as `public_host = "mcp.example.com"` and
`public_path = "/telemetry"`, clients discover:

```http
GET https://mcp.example.com/.well-known/oauth-protected-resource/telemetry
```

The metadata `resource` value is the public MCP resource:

```json
{
  "resource": "https://mcp.example.com/telemetry",
  "authorization_servers": ["https://lab.example.com"],
  "scopes_supported": ["mcp:read", "mcp:write"],
  "bearer_methods_supported": ["header"]
}
```

An unauthenticated request to the route returns a route-specific challenge:

```http
WWW-Authenticate: Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/telemetry"
```

OAuth clients must request a token for the route resource
`https://mcp.example.com/telemetry` and present that token to
`https://mcp.example.com/telemetry`. The backend MCP URL remains private and must
not appear in public metadata, public challenges, or public error bodies.

Gateway-managed public MCP routes validate Labby OAuth JWTs whose audience is
the route resource. A route without a Project also accepts `LABBY_MCP_HTTP_TOKEN`
as on root `/mcp`, unless `disable_static_token_with_oauth` is set; a
Project-bound route rejects it.

Disabled or unknown protected routes must not advertise protected-resource
metadata or proxy to a backend. They should fail with a stable public error that
does not leak backend origins, backend paths, private IPs, or token env var
names.

Full route configuration and curl verification examples live in
[GATEWAY.md](../services/GATEWAY.md#gateway-managed-protected-mcp-routes).

## Direct Stdio Proxy OAuth

`labby proxy --auth oauth` uses the same stable Labby authorization-server
issuer but creates an ephemeral protected resource for the exact printed proxy
URL. The external port and MCP path are both part of the JWT audience:

```text
https://node.example.ts.net:53147/mcp
```

A random-port run is therefore a new resource on every invocation. Prefer a
fixed proxy port for a long-lived connector configuration.

Before publication, the CLI verifies the live daemon's issuer metadata, JWKS,
and gateway action inventory, then uses authenticated `POST /v1/gateway` action
dispatch to create, renew, and release the resource lease. There are no
route-local or dedicated `/v1/internal/*` lease endpoints. Normal shutdown
releases the lease; a forced termination recovers through the 120-second TTL
and the daemon's periodic expiry sweep.

Unlike configured Gateway protected routes, the direct proxy serves metadata
at the origin root, with no route suffix:

```http
GET https://node.example.ts.net:53147/.well-known/oauth-protected-resource
```

The document's `resource` remains the exact `/mcp` URL above, and the
`WWW-Authenticate` challenge points to that root metadata document. A token for
the same host with another port or path is rejected. Local HTTP OAuth is not
supported because resource leases accept HTTPS audiences; startup fails rather
than downgrading to bearer or none.

See the [stdio MCP proxy guide](../guides/STDIO_MCP_PROXY.md#how-the-oauth-sign-in-works)
for daemon discovery, lease timing, fixed-port guidance, and troubleshooting.

## Troubleshooting ChatGPT MCP Connectors

Use this checklist when a ChatGPT custom MCP connector fails during dynamic
client registration, OAuth, or the first MCP request after OAuth succeeds. The
important split is **which layer returned the error**: edge proxy, Labby's auth
server, Labby's protected-route auth, or the protected-route backend.

### Dynamic client registration returns 403

ChatGPT may show:

```text
Dynamic client registration failed: registration endpoint returned 403
```

First verify whether `POST /register` reached the origin. In an nginx/SWAG
front end, look for ChatGPT/OpenAI user agents around the failure time:

```bash
grep -E 'POST /register|/\.well-known/oauth|GET /mcp|POST /mcp' \
  /path/to/nginx/access.log | tail -n 80
```

Interpretation:

- `GET /.well-known/oauth-protected-resource/<path>` and
  `GET /.well-known/oauth-authorization-server` reach the origin, but
  `POST /register` is absent: the edge proxy or WAF blocked DCR before Labby
  saw it.
- `POST /register` reaches the origin and returns 4xx: inspect Labby logs and
  redirect allowlist config.
- `POST /register` reaches the origin and returns 201: DCR itself is not the
  current failure; continue to the OAuth/token/MCP checks below.

When Cloudflare proxying is enabled, a WAF/bot rule can block ChatGPT's DCR
POST while allowing metadata GETs. Confirm the origin path by bypassing
Cloudflare with `--resolve`:

```bash
WAN_IP=203.0.113.10
ISSUER=mcp.example.com

curl --resolve "$ISSUER:443:$WAN_IP" \
  -sS -D - "https://$ISSUER/.well-known/oauth-authorization-server" -o /tmp/as.json

curl --resolve "$ISSUER:443:$WAN_IP" \
  -sS -D - -X POST "https://$ISSUER/register" \
  -H 'Content-Type: application/json' \
  --data '{
    "redirect_uris":["https://chatgpt.com/connector/oauth/<callback-id>"],
    "client_name":"dcr-smoke",
    "scope":"mcp:read mcp:write",
    "grant_types":["authorization_code"],
    "response_types":["code"],
    "token_endpoint_auth_method":"none"
  }'
```

Use the actual callback URI from the failed connector when reproducing a
redirect-allowlist problem; the placeholder above is only the expected shape.

If the direct-origin POST returns 201 but ChatGPT still gets 403, fix the edge
configuration, not Labby. The simplest operational fix is to make the connector
host DNS-only instead of Cloudflare-proxied. Alternatively, add a narrow WAF
bypass for the OAuth/MCP paths used by MCP clients:

- `/.well-known/oauth-protected-resource*`
- `/.well-known/oauth-authorization-server*`
- `/register`
- `/authorize`
- `/token`
- `/mcp`

If Labby rejects the DCR POST itself, check the redirect URI ChatGPT registered
and compare it with `LABBY_AUTH_ALLOWED_REDIRECT_URIS` or
`[auth].allowed_client_redirect_uris`. Current ChatGPT custom connectors use
callbacks shaped like:

```text
https://chatgpt.com/connector/oauth/<callback-id>
```

Older flows may use:

```text
https://chat.openai.com/aip/plugin-callback
```

When `LABBY_AUTH_ALLOWED_REDIRECT_URIS` is set explicitly, it replaces product
defaults. Include both the current and legacy ChatGPT callback patterns if the
deployment needs to support both.

### OAuth completes, but ChatGPT says it cannot connect

ChatGPT may complete the browser OAuth flow, then show:

```text
There was a problem connecting <name>. Try again later.
```

Check the request sequence at the origin:

```bash
grep -E 'POST /token|POST /mcp|/\.well-known/oauth' \
  /path/to/nginx/access.log | tail -n 80
```

Common signatures:

- `POST /token` returns 200, then `POST /mcp` returns 401:
  token exchange worked; the failure is the first MCP request.
- Labby logs `protected MCP route auth failed: missing bearer token`:
  the client did not send a bearer token, or it did not discover the
  route-specific metadata challenge correctly.
- Labby logs `protected MCP route auth failed: JWT validation failed`:
  the access token issuer or audience does not match the public route resource.
- Labby logs `protected MCP route auth accepted`, then
  `protected MCP route proxy finish ... status=401`:
  Labby accepted ChatGPT's OAuth token, then proxied the request to a backend
  that rejected the unauthenticated upstream request.

The last case is easy to create accidentally when publishing a friendly root
URL. This is wrong for a route that should expose Labby itself:

```toml
[[protected_mcp_routes]]
name = "root"
enabled = true
public_host = "example.com"
public_path = "/mcp"
backend_url = "https://mcp.example.com/mcp"
scopes = ["mcp:read", "mcp:write"]
```

That configuration validates the OAuth token for `https://example.com/mcp`,
then forwards to another protected public MCP endpoint without an upstream
credential. The backend returns 401.

For a public route that should expose a scoped Labby gateway surface, use a
`gateway_subset` target instead. Gateway subsets are mounted in-process after
the public route's OAuth check, so there is no second public auth hop:

```toml
[[protected_mcp_routes]]
name = "root"
enabled = true
public_host = "example.com"
public_path = "/mcp"
scopes = ["mcp:read", "mcp:write"]

[protected_mcp_routes.target]
kind = "gateway_subset"
project_id = "project-42"
upstreams = ["github", "quick-shell", "filesystem"]
services = ["gateway"]
expose_code_mode = true
```

Gateway-subset routes are mounted when `labby serve` starts. Editing a running
route through the live gateway may return `restart_required`; update
`config.toml` and restart the service:

```bash
systemctl restart labby.service
labby route get root --json
```

After restart, verify the public challenge and route metadata:

```bash
curl -sS -D - -o /tmp/mcp-unauth-body https://example.com/mcp
cat /tmp/mcp-unauth-body

curl -sS https://example.com/.well-known/oauth-protected-resource/mcp
```

Expected properties:

- `GET /mcp` without auth returns 401
- `WWW-Authenticate` points to
  `https://example.com/.well-known/oauth-protected-resource/mcp`
- protected-resource metadata has
  `"resource": "https://example.com/mcp"`
- authorization server metadata points to the issuer configured by
  `LABBY_PUBLIC_URL`

After a real connector retry, Labby service logs should show the happy path:

```text
oauth token response minted access token
protected MCP route auth accepted
initializing HTTP MCP session handler ... route_scope=protected:<route-name>
tool list ok
```

On a `gateway_subset` route, `mcp:read` counts as `lab:read` and `mcp:write` as
`lab`, so a token with the default route scopes can list and run the tools the
route exposes. At Labby's main MCP address these two scopes give no tools.

In Code Mode visibility, ChatGPT sees the small Labby-owned synthetic surface
instead of one action per upstream tool. `codemode_read` accepts `lab:read`,
`lab`, or `lab:admin` and can invoke only tools whose live descriptor explicitly
sets `readOnlyHint: true` without a contradictory `destructiveHint: true`.
`codemode` and the optional `codemode_ui` require `lab` or `lab:admin` and retain
full execution authority. On the root gateway, the always-available `mcp_app`
control tool uses the same read/open scopes, while changing Labby-owned app
visibility requires `lab:admin`. Fresh installs expose its manager UI by default;
an operator can disable that UI resource without removing the control tool. The
control tool is omitted from protected subset routes
so a subset-scoped token cannot mutate gateway-global UI visibility.

Gateway management actions on a protected `gateway_subset` route are bounded
to that route's configured upstream allowlist. Every aggregate listing —
`gateway.list`, `gateway.status`, `gateway.mcp.list`, `gateway.import_pending.list`,
`gateway.import_tombstones.list`, and `gateway.skills.list` — contains only
route-visible upstreams. Every operation that names a single upstream rejects
one outside the subset as unknown: configuration, status, discovery,
client-config, test, update, and remove, plus the MCP lifecycle operations
(`enable`, `disable`, `restart`, `cleanup`), the `gateway.oauth.*` family, and
the import and tombstone operations. A subset route additionally refuses
`gateway.test` with an unsaved inline `spec`,
which would otherwise execute an arbitrary stdio command outside the mounted
subset. These restrictions apply even when the token has an admin scope; the
route remains an authority boundary, not merely a catalog filter.

Creation is the deliberate exception. `gateway.add` and
`gateway.import_pending.approve` are not bounded by the route's allowlist — the
upstream they create does not exist yet, so there is nothing to check a name
against — and they may create an upstream the route does not expose. Alongside
them the gateway-global mutation surface — `gateway.reload`,
`gateway.protected_route.*`,
`gateway.loadout.*`, `gateway.service_config.set`,
`gateway.code_mode.set`, `gateway.discover`, and `gateway.import` with
`all: true` — is not bounded by the route's upstream allowlist. That exemption
does not grant mutation authority: the token's transport scope is a ceiling,
and the caller must also hold durable `platform.manage` authority for changes
owned by the installation, or `scope.manage` authority for an explicitly
selected Team's loadouts and protected routes. Team selection does not grant
installation authority. An admin-scoped subset token alone cannot authorize
these mutations. See [durable authority and transport scopes](#browser-session-scopes-and-domain-admission)
and [selecting the authority context](../access-control/MULTI_USER_AUTHORITY.md#selecting-the-authority-context).
Do not treat a subset allowlist as the only authority boundary.


Synthetic Code Mode keeps ordinary raw upstream tools out of the approval-facing
catalog. Upstream MCP App owners and callbacks pass through only when the same
allowed upstream exposes a real native `ui://` app binding and proxies that
resource; both `proxy_resources` and `expose_resources` are enforced. Callback
metadata alone does not escape raw-tool suppression, ambiguous names fail
closed, and destructive app tools require `lab` or `lab:admin` rather than
`lab:read`.

For OAuth upstreams, the app tool catalog is taken only from that caller's cached
subject connection. Native `ui://` reads resolve back to that same subject-bound
upstream and preserve relay/cancellation metadata; a subject-scoped resource
policy denial cannot fall through to a global connection. Other upstream churn
remains discoverable inside `codemode.search(...)` / `codemode.describe(...)`
without expanding the host Tool JSON.

## Browser authorization and MCP caller scope

The gateway browser OAuth controls manage the shared upstream grant. A successful
browser callback confirms that flow completed; it does not prove that a particular
MCP connector can use the grant. Admin callers (`lab:admin`) use the shared gateway
identity. Authenticated non-admin callers use their own subject and cannot borrow
that shared grant. Repeating the browser authorization does not populate their
personal credential entry. Missing, empty, or whitespace-only non-admin
subjects fail closed, including Code Mode callers wrapped in host authority;
that wrapper does not promote the caller to the shared operator grant.

The same subject boundary applies to Code Mode OpenAPI specs configured with
`oauth_upstream`. The OpenAPI registry stores only the upstream name. At dispatch,
the gateway resolves and refreshes the credential for the authenticated caller's
verified `sub`, injects the resulting bearer after the sandbox boundary, and never
falls back to another subject or to the shared operator credential. Missing subject,
missing personal credentials, and route/tool-scoped OpenAPI execution fail closed.

When an upstream reports missing personal credentials, call the native Gateway
service action `gateway.oauth.authorize` with `{ "upstream": "<name>" }` from
a connector with `lab` scope. Creating a personal grant requires `scope.manage`;
a `lab:read`-only connector cannot initiate authorization. Use a `lab`-scoped
connector for the same account to establish the grant, then retry from the
read-only connector. Open the returned `authorization_url` in a browser signed into the same
Labby account, approve the upstream authorization, then retry the upstream call.
On a Code Mode-enabled MCP connection, discover and describe the projected
`gateway.gateway.oauth.authorize` action before calling it with the same
`upstream` argument. Code Mode exposes it only when the verified personal caller
has the required execution context; listing a tool is not proof that an
upstream credential already exists or that authorization has completed.
The action obtains the credential subject from the verified transport context,
rejects subject overrides and route-hidden upstreams, and cannot replace central
Google-provider or shared operator credentials. The callback requires the matching
browser account and consumes the expiring PKCE state once. No admin scope is added.

The authorization server returns to `LABBY_PUBLIC_URL`, while the browser's Labby
session cookie exists only on the address where browser logins land. Those differ
when `LABBY_GOOGLE_CALLBACK_URL` names another host. A callback that arrives without
the caller's session is handed to the login address once, with the same request. A
browser that is signed out there logs in once and then carries on. A browser signed
in to a different account gets a page that names the account the sign-in belongs to,
and the pending sign-in stays open until it expires. Only the account that started
a personal sign-in can finish it.

To send the browser back to another application after the callback, pass
`return_to` with an `https` URL:
`{ "upstream": "<name>", "return_to": "https://app.example/after" }`.
Its origin must exactly match an entry in `[auth] personal_oauth_return_origins`
(environment: `LABBY_AUTH_PERSONAL_OAUTH_RETURN_ORIGINS`, comma-separated):

```toml
[auth]
personal_oauth_return_origins = ["https://app.example", "https://dev.example:5880"]
```

Entries are bare `https` origins: scheme, host and optional port, with no path,
query, fragment, userinfo or wildcard. Loopback and custom schemes are never
implied. `return_to` is limited to 2 KiB and must not already carry the
`upstream`, `status` or `error_kind` query keys the callback appends. An
off-list or malformed `return_to` is refused with `invalid_param` before the
authorization server is contacted. Every path on a listed origin is accepted,
so list only origins whose applications do not themselves redirect onward. The accepted URL is stored with the pending
OAuth state (`upstream_oauth_state.return_to`). After the callback completes, the
browser is redirected to it with `upstream`, `status` (`ok` or `fail`) and, on
failure, `error_kind` appended. If the origin was removed from the list
in the meantime, the built-in `/gateway/oauth/result` page is used instead. Shared
operator authorization (`gateway.oauth.start`) does not accept `return_to`.

Check the connector's account and granted scopes. For an operator connector intended to have admin
access, explicitly request and approve `lab:admin` through the connector's login
flow. Do not automatically elevate restricted connectors or copy shared credentials
into a personal entry. Reconnect if the client retains an older session, then
verify an actual upstream tool call; discovery alone is not sufficient proof.

## Auth Precedence

When both static bearer and OAuth are configured, auth is checked in this order:

1. **Static bearer token** — constant-time comparison via `LABBY_MCP_HTTP_TOKEN`. If it matches, the request is authenticated with the configured static-token scopes (`static_token_scopes` in `crates/labby-auth/src/config.rs`; default `lab:read` and `lab:admin`). The same list seeds the browser session of `LABBY_AUTH_ADMIN_EMAIL`; other allowlisted browser sessions receive it with admin scopes lowered.
2. **OAuth JWT** — if the static bearer check fails (or no static token is configured), the token is validated as a JWT against the cached JWKS. Tokens for Labby's own `/mcp` resource use the configured Labby scope; Gateway-managed protected MCP routes may advertise and enforce route-specific scopes such as `mcp:read mcp:write`.
3. **401** — if both checks fail (or neither auth method is configured for the token presented).

Static bearer tokens bypass all JWT validation. This allows operators to use a simple token for automation while also supporting OAuth for interactive or multi-tenant use.

For node runtime background traffic, the supported auth path in this implementation is the shared static bearer token when `LABBY_MCP_HTTP_TOKEN` is configured.

## Safety Gate

Labby refuses to bind on a non-localhost address without any auth configured:

```text
refusing to bind HTTP on 0.0.0.0:8765 without authentication.
Set LABBY_MCP_HTTP_TOKEN or LABBY_AUTH_MODE=oauth, or bind to 127.0.0.1 for local-only access.
```

Loopback hosts exempt from this check: `127.0.0.1`, `::1`, `[::1]`, `localhost`.

## Example: Deploying with OAuth

```bash
# In ~/.labby/.env
LABBY_MCP_TRANSPORT=http
LABBY_MCP_HTTP_HOST=0.0.0.0
LABBY_MCP_HTTP_PORT=8765
LABBY_AUTH_MODE=oauth
LABBY_PUBLIC_URL=https://lab.example.com
# Optional when the webapp and OAuth issuer use different hosts:
# LABBY_GOOGLE_CALLBACK_URL=https://labby.example.com/auth/google/callback
LABBY_GOOGLE_CLIENT_ID=google-client-id
LABBY_GOOGLE_CLIENT_SECRET=google-client-secret
LABBY_AUTH_ADMIN_EMAIL=admin@example.com
# Generate and persist this secret as described below; do not use this placeholder.
LABBY_TOKEN_ENCRYPTION_KEY=<64-lowercase-hex-digits>

# Start
labby serve
```

Verify the metadata endpoint:

```bash
curl https://lab.example.com/.well-known/oauth-protected-resource
```

Call a protected endpoint with a Labby access token:

```bash
curl -H "Authorization: Bearer eyJhbG..." \
     https://lab.example.com/v1/gateway \
     -H "Content-Type: application/json" \
     -d '{"action":"gateway.list","params":{}}'
```

## Verifying Auth Configuration

### Credential-encryption key lifecycle

Generate the key from the operating-system CSPRNG and write it directly to the
owner-only environment file; never paste it into logs, tickets, or command
output. A compatible value is 32 random bytes encoded as lowercase hex:

```bash
umask 077
key="$(openssl rand -hex 32)"
# Merge LABBY_TOKEN_ENCRYPTION_KEY=$key into /home/labby/.labby/.env using
# `labby setup` or another backup-first atomic secret-file editor.
unset key
```

`labby setup --provision`, host-service install, and host-service restart
preflight an existing `/home/labby/.labby/.env`. When OAuth is active and the
key is missing, setup creates a timestamped `.env.bak.*` first, atomically
merges a generated key with mode `0600`, restores `labby:labby` ownership, and
only then restarts the service. Existing valid keys are preserved byte for byte.
An invalid configured key aborts the restart rather than replacing it.

Provider cutover is a stop-the-world maintenance operation. Stop every Labby
process that can write the shared auth database, run `labby doctor auth --live`
with the target Authelia or `oidc` configuration, and take a SQLite backup
before the first new binary starts. [Changing the login](#changing-the-login)
has the steps that let people keep their accounts. Authelia discovery completes before the v15 migration; `oidc` is not
checked at startup, so for it the live check is the only one. Once v15 commits,
older writers must remain stopped. Verify the durable state
after startup with:

```sql
PRAGMA user_version;
PRAGMA integrity_check;
PRAGMA foreign_key_check;
SELECT COUNT(*) AS provider_rows FROM inbound_identity_provider;
SELECT provider, issuer, generation FROM inbound_identity_provider WHERE singleton = 1;
SELECT 'authorization_codes' AS source, identity_issuer, provider_generation, COUNT(*)
FROM authorization_codes GROUP BY identity_issuer, provider_generation
UNION ALL
SELECT 'refresh_tokens', identity_issuer, provider_generation, COUNT(*)
FROM refresh_tokens GROUP BY identity_issuer, provider_generation
UNION ALL
SELECT 'browser_sessions', identity_issuer, provider_generation, COUNT(*)
FROM browser_sessions GROUP BY identity_issuer, provider_generation;
```

The expected final `user_version` is `24`: provider metadata and identity
backfill are installed by v15, v16 adds expiry-leading cleanup indexes, v17
adds two desktop sign-in tables that nothing uses since the desktop app was
removed, and v18 constrains allowed-user roles to
`member` or `admin`. Existing unknown roles make the v18 migration fail closed.
v19 to v24 need no check of their own.
`integrity_check` must return `ok`,
`foreign_key_check` must return no rows, and the singleton provider query must
return exactly one row matching the selected provider. Compare each grouped
identity-bearing row count with its pre-migration table count; v14 rows must be
mapped to Google's canonical issuer and generation `1`.

Rollback after the migration sequence requires stopping all writers and restoring the matching
pre-cutover database backup; changing only the binary or provider environment
is not a supported downgrade.

Back up the following as one recovery set before upgrades and before changing
OAuth configuration:

- the effective `.env`, including `LABBY_TOKEN_ENCRYPTION_KEY`;
- `auth.db` via SQLite's backup API or while the service is stopped;
- the JWT signing key at `LABBY_AUTH_KEY_PATH`.

Store the recovery set in an encrypted secret backup with access controls at
least as strict as the production environment. A database copy without the
matching token-encryption key cannot decrypt provider credentials. Loss of the
key is intentionally unrecoverable: stop the service, restore a matching
database/key backup or revoke the affected Google grants and rebuild the auth
database, then require users to authorize again. Do not generate a replacement
over the existing encrypted database and expect old credentials to survive.

There is no shipped encryption-key rotation command or migration tool. A
separately implemented and reviewed offline migration would need to:

1. Stop or drain Labby OAuth writes.
2. Create and verify a consistent backup of the database, old key, environment,
   and JWT signing key.
3. Decrypt every encrypted provider credential and persisted refresh-retry
   response with the old key and re-encrypt it with the new key in one
   transaction.
4. Atomically update the environment to the new key, restart, run `labby doctor`,
   and perform a read-only OAuth smoke test.
5. Retain the old recovery set until the new database/key pair is verified.

These are migration requirements, not an available operator procedure. Never
rotate by editing only `LABBY_TOKEN_ENCRYPTION_KEY`; that makes existing ciphertext
undecryptable and OAuth startup/use will fail closed.

Current verification is owned by Labby's built-in health/doctor surfaces and focused integration tests. The repository retains `plugins/scripts/check-oauth.sh` as a compatibility probe, but there is no top-level `scripts/check-oauth.sh` product contract and deployment guidance must use the built-in doctor surfaces as the source of truth.

### Pre-flight — `labby doctor auth`

Use `labby doctor auth` to inspect auth/OAuth environment, persisted files, permissions, and configuration before or alongside a running server. Use `labby doctor proxy` for caller-visible public proxy checks and `labby doctor relay` for callback-relay registry/target checks.

### Running-server checks

A deployed server should be verified through its real public surface:

- `/health` and `/ready` reachability/readiness
- static bearer or OAuth authorization on protected `/v1/*` and `/mcp` routes
- OAuth authorization-server/protected-resource metadata and JWKS when OAuth mode is enabled
- issuer/resource audiences derived from the configured public URLs
- upstream OAuth callback/relay behavior when those features are configured

Use focused integration tests for exact protocol/status/header assertions; do not copy historical Marketplace, Fleet/node, or Registry-browser endpoint checks into current deployment runbooks.

## Related Docs

- [CONFIG.md](./CONFIG.md) — config loading and env var conventions
- [TRANSPORT.md](../surfaces/TRANSPORT.md) — HTTP transport setup and middleware
- [ERRORS.md](../dev/ERRORS.md) — `auth_failed` error kind
- [RMCP.md](../surfaces/RMCP.md) — RMCP auth ownership contract
