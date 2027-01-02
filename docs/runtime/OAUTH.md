---
title: "How people and apps sign in to Labby"
created: "2026-07-30"
updated: "2027-01-02"
---

# How people and apps sign in to Labby

Labby needs to know who is asking before it lets anyone use your tools over the network. You have two choices, and you can have both:

- **One token** (`LABBY_AUTH_MODE=bearer`). Everyone who has `LABBY_MCP_HTTP_TOKEN` gets in as an admin. Some actions, such as managing Teams, also check who the token stands for, so it doesn't open everything. This is the easiest way if only you use Labby.
- **Real sign-ins** (`LABBY_AUTH_MODE=oauth`). People sign in with an account they already have, and apps such as Claude and ChatGPT open a sign-in page. Each person can have different rights.

For sign-ins you pick **one** service:

| Service | Good if | |
|---|---|---|
| Google | you and your people have Google accounts | the most tried |
| [Authelia](#authelia-open-beta) | you run your own Authelia | open beta |
| [Any other OpenID Connect service](#openid-connect-login) | you have another sign-in service of your own | set it up by hand |
| [Linear](#linear) | your team uses Linear | set it up by hand |
| [Your team's MCP server](#verified-team-mcp-login) | that server can vouch for who people are | set it up by hand |

`labby setup` asks you for one of these:

| You want | CLI | What Labby saves |
|---|---|---|
| Only a token | `--auth bearer --oauth none` | `LABBY_AUTH_MODE=bearer` and a new `LABBY_MCP_HTTP_TOKEN` |
| Only sign-ins | `--auth oauth --oauth google\|authelia` | `LABBY_AUTH_MODE=oauth` and no token |
| Both | `--auth both --oauth google\|authelia` | `LABBY_AUTH_MODE=oauth` and a new token, as your way in if the service is down |

If you give `--oauth google|authelia` without `--auth`, you get both, as in older versions.

Labby then issues its own tokens (JWTs) to apps, and publishes its keys and how to sign in. The first part of this page is about setting this up, the middle about connecting apps and fixing problems, and the rest is the contract for people who build on it. The list of every address and what it needs is [generated](../generated/api-routes.md).

## Settings

Put these in `.env` or the environment. What isn't secret can also go under `[auth]` in `config.toml`. The environment wins.

### Environment variables

| Variable | Needed for | What it does |
|----------|----------|-------------|
| `LABBY_AUTH_MODE` | no | `bearer` for one token (the default) or `oauth` for sign-ins. |
| `LABBY_MCP_HTTP_TOKEN` | bearer mode or OAuth + bearer | The token. Leave it empty if you only want sign-ins. |
| `LABBY_TOKEN_ENCRYPTION_KEY` | oauth mode | The [key](#the-encryption-key) that protects stored sign-ins in `auth.db`: 32 bytes as 64 hex digits or 43 base64url characters. |
| `LABBY_PUBLIC_URL` | oauth mode | The address people reach Labby at. It can have a path. Google sends people back here too, unless `LABBY_GOOGLE_CALLBACK_URL` is set. |
| `LABBY_GOOGLE_CLIENT_ID` | Google provider | Client ID from Google. |
| `LABBY_GOOGLE_CLIENT_SECRET` | Google provider | Client secret from Google. |
| `LABBY_AUTH_PROVIDER` | no | The one sign-in service: `google`, `authelia`, `linear`, `oidc`, or `mcp_team`. Older setups with only Google don't need it. |
| `LABBY_LINEAR_CLIENT_ID` | Linear, unless `LABBY_LINEAR_MCP_UPSTREAM` is set | Client ID of your Linear app, set up for PKCE. Not needed if you sign in through an MCP server. |
| `LABBY_LINEAR_WORKSPACE_ID` | Linear | The UUID of the Linear workspace whose people may sign in. |
| `LABBY_LINEAR_MCP_UPSTREAM` | Linear | The connected server to sign in through, in place of a Linear app. |
| `LABBY_MCP_TEAM_UPSTREAM` | Verified team MCP | The connected server that vouches for people. Its address comes only from that entry. |
| `LABBY_MCP_TEAM_ISSUER_URL` | Verified team MCP | The exact HTTPS address of its sign-in service. |
| `LABBY_OIDC_ISSUER_URL` | `oidc` | The exact HTTPS address of the service, as its own description says it. |
| `LABBY_OIDC_CLIENT_ID` | `oidc` | The public client ID there. There is no secret. |
| `LABBY_AUTHELIA_ISSUER_URL` | Authelia | The exact address of Authelia. All its sign-in pages must be on this host. |
| `LABBY_AUTHELIA_CLIENT_ID` | Authelia | Client ID in Authelia. |
| `LABBY_AUTHELIA_CLIENT_SECRET` | Authelia | Its secret. Labby uses `client_secret_basic`. |
| `LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN` | no | Allows one private HTTPS address, if Authelia has one. No other private address is allowed by this. |
| `LABBY_AUTHELIA_CA_CERT_PATH` | no | A certificate file (PEM) of your own, only for Authelia. Mount it for reading only. |
| `LABBY_AUTH_SQLITE_PATH` | no | Another place for the database of sign-ins. |
| `LABBY_AUTH_KEY_PATH` | no | Another place for the signing key. |
| `LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION` | no | Apps may register themselves (RFC 7591). Default `true`. With `false` (or `auth.enable_dynamic_registration = false`), only apps that describe themselves at an address (CIMD) or that you registered work. Registering lets nobody in by itself. Labby keeps every client somebody signed in with, and the newest 4096 that nobody has; the redirect URIs of one registration may take 8 KiB together. |
| `LABBY_AUTH_ALLOWED_REDIRECT_URIS` | no | Where apps may send people after signing in, with commas. Without it, the usual addresses of ChatGPT and Claude are allowed. Your list replaces those. Use `https://*` only if you trust every HTTPS address. See [allow more redirect addresses](#allow-more-redirect-addresses). |
| `LABBY_AUTH_ADMIN_EMAIL` | oauth mode | The email of the admin, or several with commas. Labby doesn't start if it is empty or an entry isn't one address. Only these people get full rights in the browser (`lab:read lab:admin` unless you changed them). You add others in Settings, and they aren't admins: see [who gets in](#who-gets-in-and-what-they-may-do). |
| `LABBY_AUTH_ALLOWED_EMAIL_DOMAINS` | no | Lets in everyone from these domains, with commas, as well as the people above. The email must be verified. With Google the company the account belongs to (`hd`) counts, with Authelia and `oidc` the domain of the email. With `oidc`, each entry must be one exact domain, or Labby doesn't start. It doesn't work the same everywhere: see [the table](#domain-allowlist-behavior-by-provider-and-surface). Empty, the default, turns it off. |
| `LABBY_AUTH_VIEWER_EMAIL_DOMAINS` | no | Lets in people from these domains as Viewers, who can look and not run anything. Off by default. The exact domain of the verified email counts. It wins over `auth.viewer_email_domains`, and needs `auth.viewer_project_id`. See [Viewers](../services/ACCESS.md#automatic-viewer-membership). |
| `LABBY_GOOGLE_CALLBACK_URL` | no | Where Google sends people back, as a full address, if your web page is at another host than `LABBY_PUBLIC_URL`. Otherwise Labby puts it together from that and `LABBY_GOOGLE_CALLBACK_PATH`. |
| `LABBY_GOOGLE_CALLBACK_PATH` | no | The path of that address. Default `/auth/google/callback`. |
| `LABBY_GOOGLE_SCOPES` | no | What to ask Google for, with commas. Default `openid,email,profile`. |
| `LABBY_AUTH_REGISTER_REQUESTS_PER_MINUTE` | no | How often apps may register in a minute. Default `20`. |
| `LABBY_AUTH_AUTHORIZE_REQUESTS_PER_MINUTE` | no | How many sign-ins may start in a minute. Default `60`. |
| `LABBY_AUTH_TOKEN_REQUESTS_PER_MINUTE` | no | How many `/token` and `/revoke` requests one IP address may send in a minute. Default `120`. |
| `LABBY_AUTH_MACHINE_CLIENTS_JSON` | programs without a person | A JSON list of machine clients. Each has either `client_secret` or `jwks`, and the `resources` and `scopes` it may use. |
| `LABBY_AUTH_ENTERPRISE_ISSUERS_JSON` | company sign-ins | A JSON list of issuers you trust (ID-JAG), with `jwks` or an HTTPS `jwks_uri`, and optional `allowed_client_ids`. |
| `LABBY_AUTH_MAX_PENDING_OAUTH_STATES` | no | How many unfinished sign-ins Labby keeps at once. Default `1024`. When it is full, the address (IPv4, or IPv6 /64) with the most loses its oldest to one with fewer. If you already have the most, you get `429`. Behind a proxy everybody has the same address, so limit this for each person at the proxy. |
| `LABBY_AUTH_CODEX_ISSUER_COMPATIBILITY` | no | Gets around [a bug in Codex](https://github.com/openai/codex/issues/34684). With `true`, Labby leaves out its name (`iss`, RFC 9207) in the answer to a sign-in. Default `false`. Remove it once your Codex is fixed. |

### Linear

1. In Linear, register an OAuth application with exactly this return address: `https://<labby-host>/auth/linear/callback`.
2. Set `LABBY_AUTH_MODE=oauth`, `LABBY_AUTH_PROVIDER=linear`, `LABBY_LINEAR_CLIENT_ID` and `LABBY_LINEAR_WORKSPACE_ID`, and the usual admin email and encryption key. Under `[auth]` the names are `provider`, `linear_client_id` and `linear_workspace_id`. `labby setup` can't do this for you.
3. Add the email of each person who may use Labby.

Being in your Linear workspace isn't enough to get in, which is why you add each person. People who aren't admins can't ask for [admin rights](#admin-scope-of-oauth-clients), and roles in Linear or email domains give no rights in Labby.

Labby only asks Linear for `read`, as the person who signs in, with PKCE (S256). It asks Linear who they are (`viewer`) and checks that they are in the workspace. It refuses accounts that are turned off, guests and apps. Labby remembers the person by the IDs of the workspace and the person.

#### Linear through an MCP upstream

Instead of a Linear app, you can sign in through a connected MCP server that wraps Linear and has a sign-in of its own, such as a worker for notifications. Set `linear_mcp_upstream` (`LABBY_LINEAR_MCP_UPSTREAM`) to the name of an HTTP `[[upstream]]` whose `oauth` block uses dynamic registration, and leave `linear_client_id` out. You also need `LABBY_OAUTH_ENCRYPTION_KEY`. Labby takes the address from that entry, so nobody can send it somewhere else from a browser.

Labby registers itself with that server, sends the person to its consent page, and then calls Linear's tool `get_user` with `me` to learn their ID and email. **That server must let in only people of your workspace.** Labby can't check that here, and takes `linear_workspace_id` as your word for it. If Labby then lets the person in, it stores the sign-in to that server, encrypted. An admin's becomes the shared one. Everyone else gets their own. If Labby refuses someone, it stores nothing.

**If the consent works but Labby says that Linear MCP didn't verify the identity,** the server didn't prove a real Linear account. A server that has moved to another tracker may still offer its tools, but can't be used to sign in as Linear. Don't put a workspace ID or another profile in its place. Keep it as a connected server, and choose another way to sign in to Labby. The general [OpenID Connect login](#openid-connect-login) has its own rules. For example, a sign-in page on another host than the service doesn't work there.

**Changing a Labby that people already use.** A new Labby with only a token makes you the owner by itself, as long as there is no owner. With sign-ins already in place, changing the setting doesn't move the owner. First make sure which address you mean. `labby auth status --server <server-origin>` shows whether your command line has a saved sign-in, without asking the server. Then have a current admin make the change, or follow [owner recovery](../services/ACCESS.md#owner-recovery) and [changing the login](#changing-the-login). Stop Labby and make a backup first. **Never delete the list of people, create a second owner, or switch a shared Labby to the token just to get past a sign-in error.**

`labby server auth login <upstream>` signs Labby in to that server. It doesn't sign you in to Labby, and only a current admin can run it. Having an account on the computer, or a sign-in at the server, doesn't make you one.

**How long a sign-in lasts.** When you remove someone from Labby, they lose the browser and can't renew. An access token they already have works until it runs out. Labby doesn't hear when someone leaves your Linear workspace. So a sign-in counts for at most 24 hours after Linear last vouched for the person, or less if `LABBY_AUTH_REFRESH_TOKEN_TTL_SECS` is shorter:

- **Through an MCP server:** when an app renews and half that time is over, Labby asks again with `get_user`. It goes on only if the answer names the same person and their email may still get in. If the server refuses the token early with a 401, Labby renews it once and asks again. If the server ended the sign-in or doesn't answer for that person, they sign in again after the 24 hours. If it doesn't answer at all, renewals after that time fail with `temporarily_unavailable` (HTTP 429), and the app can try again. After an hour of that, the person has to sign in. A break of four hours or a restart starts the hour anew. The shared sign-in belongs to the admin who signed in last, so other admins still sign in every 24 hours.
- **With a Linear app:** Labby keeps nothing to ask with, so people sign in again after at most 24 hours.
- **In the browser:** always after at most 24 hours.

An access token made just before the end can still work until it runs out. To shut someone out quickly, remove them from Labby too.

Signing in with Linear doesn't connect Linear's tools. Add the Linear MCP server and sign in to it separately.

### Verified team MCP login

Here an MCP server that you trust vouches for who people are. It has to be built for this. This isn't the Linear sign-in, and what someone is in the other team gives them nothing in Labby.

Connect that server as an HTTP server with a sign-in for each person (authorization code, PKCE, dynamic registration). A shared sign-in or one without a person doesn't work here. Then choose it:

```toml
[auth]
mode = "oauth"
provider = "mcp_team"
mcp_team_upstream = "team-worker"
mcp_team_issuer_url = "https://worker.example.invalid"
```

- Set the usual public address, admin email and encryption key as well.
- Labby takes the server's address from the entry you named. No variable can change it.
- The sign-in service and the server must be at the same HTTPS host. If the service's address has a path, leave out the last slash.
- Register your public address plus `/auth/mcp-team/callback` as the return address, for example `https://<labby-host>/auth/mcp-team/callback`.
- `labby setup` can't do this for you, and `labby proxy` refuses this kind of sign-in.
- New people can join one Team by themselves: see [the setting](CONFIG.md#how-people-sign-in-to-labby). It's off unless you add it, and no role from the other team counts.

**What Labby checks.** It calls `get_current_user` with the person's own sign-in. The answer must say that they are signed in, active, a person and not an agent, with an ID of their own and a verified email. Reading the profile is enough, and no permission to write is needed:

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

The consent alone, a workspace ID, or the older answer of `get_user(me)` isn't enough. Labby remembers the person by that ID and the server's address, and doesn't guess anything about Linear or a workspace from it. Who may do what is decided only in Labby.

- Each person must be an admin or on the list of allowed emails. Letting in a whole domain doesn't work here, also not as Viewers.
- Labby's list of people must be available. People who are suspended, or whose move from another login isn't decided, stay out.
- At every renewal Labby asks the server again with a sign-in kept only for this, for admins too. It must come from the same service. If the server refuses the token, Labby renews it once and asks again. If it can't ask, nothing is renewed. A repeated request within a short time can get the same answer again, which makes nothing new and nothing last longer. Browser sign-ins last at most 24 hours.
- The sign-in that Labby uses for the server's tools is another one.

`labby doctor auth` checks your settings. It can't check a person or the consent, and its live test for OpenID Connect doesn't replace this.

**If people already use your Labby,** follow [changing the login](#changing-the-login) and [owner recovery](../services/ACCESS.md#owner-recovery) first. Setting up an owner on the computer itself doesn't bring back an owner who signed in. Keep the list of people, and never replace the owner by changing the login. Changing the server's address, its name or the kind of sign-in while the service stays the same isn't supported, because people can't be moved within one service. Keep the old names, or move to another service that you approve. Other sign-ins to that server don't change.

### OpenID Connect login

`LABBY_AUTH_PROVIDER=oidc` signs people in at any OpenID Connect issuer that
accepts a public client: authorization code flow, S256 PKCE and a nonce, and no
client secret. Labby never picks it by itself. If you set its variables without
`LABBY_AUTH_PROVIDER`, Labby doesn't start.

Set `LABBY_AUTH_MODE=oauth`, `LABBY_AUTH_PROVIDER=oidc`,
`LABBY_OIDC_ISSUER_URL` and `LABBY_OIDC_CLIENT_ID`, alongside the normal admin
email and encryption key. The TOML equivalents under `[auth]` are
`provider = "oidc"`, `oidc_issuer_url` and `oidc_client_id`. Settings of a
provider that is not selected are ignored. Register the exact callback
`https://<labby-host>/login` if the login keeps a list. Some logins keep only
the host of the return address and always send the browser to `/login` there, so
Labby uses that path. With such a login, `LABBY_PUBLIC_URL` cannot have a path of
its own. `labby setup` can't set this up for you.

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
login. Moving to another login makes everybody a stranger, unless you
approve the move:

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

The tests use `authelia/authelia:4.39.10`. In Authelia, register a confidential client with:

- the return address `https://<exact LABBY_PUBLIC_URL authority>/auth/oidc/callback`
- `client_secret_basic` for the token address
- `require_pkce: true` with only `S256`
- the scopes `openid`, `email` and `profile`, with the claims `sub`, `email` and `email_verified`
- no `offline_access`. Labby keeps no token of Authelia's on purpose.

Authelia 4.39.10 puts the email into the token only if a claims policy says so. The smallest client that works:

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

Without `claims_policy`, people get through Authelia, and then Labby refuses them because there is no verified email.

**The address.** Labby reads Authelia's description at startup. The issuer must be exactly what you set, its pages must be on the same host, and Labby follows no redirects. If Authelia has a private address, set `LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN` to exactly that HTTPS address. If it has a certificate of your own, also set `LABBY_AUTHELIA_CA_CERT_PATH`. Both count only for this one address. Google's return address, `/auth/google/callback`, doesn't work while you use Authelia.

**Changing something later.** If you change the kind of service, its address or the client ID, old sign-ins no longer fit. Labby doesn't start while anyone is still signed in: [changing the login](#changing-the-login) ends the sign-ins. Restart every Labby that shares the database, with the same settings. An old one that still runs refuses to finish sign-ins. Also restart all of them after you change the trusted address, the certificate path or who may get in. To go back, put the whole old setting back. If people have signed in meanwhile, that is a change of login too. People always have to sign in again.

**When you remove someone.** Labby renews without asking Authelia. If you take a person or domain off Labby's list, their browser and renewals end at once. If you turn someone off in Authelia, Labby notices at their next sign-in or when the current one runs out. An access token they already have works for at most `LABBY_AUTH_ACCESS_TOKEN_TTL_SECS`, so make that as short as you need. Signing out of Labby doesn't sign you out of Authelia.

**If a key leaks.** For Labby's signing key: stop every Labby, replace the file at `LABBY_AUTH_KEY_PATH`, restart them all, and end the sign-ins. A new key is also the emergency way to make all access tokens useless. For Authelia's client secret or certificate: change it in Authelia, replace it here, and restart every Labby. Never put secrets into `config.toml`, a command, a log or a support report.

## Sign in from the command line

`labby auth login --server https://lab.example` opens your browser to sign in. Set `LABBY_SERVER_URL=https://lab.example` so that later commands go there.

For a Labby on this computer, plain http works too:
`labby auth login --server http://127.0.0.1:8765`. You sign in once there, and later commands find that Labby without `--server`. This only takes `localhost` or an address of this computer, goes past any proxy, and stops if `localhost` means another computer. After `labby auth logout`, or a sign-in you didn't finish, commands go on without one. Use the address that `LABBY_PUBLIC_URL` names. With plain http nothing proves who answers on the port, so use https on a computer where others have accounts.

Your account must already be an admin. The command asks for `lab:admin`, and Labby refuses an account that is [no admin](#admin-scope-of-oauth-clients). Signing in doesn't give you rights.

Normally the browser's answer goes to the other Labby and your command picks it up there. You don't need an open port or an SSH tunnel. Older servers, and clients you choose yourself, send it to a port on your computer:

```bash
labby auth login --server https://lab.example --dynamic-registration
labby auth login --server https://lab.example --client-metadata-url https://client.example/labby.json
labby auth login --server https://lab.example --client-id registered-native-client
labby auth login --server https://lab.example --client-id registered-client --client-secret-env CLI_CLIENT_SECRET
```

For a secret, Labby stores only the name of the variable. `CLI_CLIENT_SECRET` is just an example. A metadata address only describes the client and where the answer goes. It lets nobody in.

**How the client is chosen.** If the server offers the full way above and dynamic registration, Labby uses that. Clients you chose, and saved ones that were registered by hand or have their own metadata address, keep their way. Otherwise, at the first sign-in, Labby uses `/.well-known/labby-cli-client.json` if the server publishes it and supports such documents. If that document doesn't fit, the sign-in fails and tells you to choose a client. If there is none, Labby uses dynamic registration. The choice is saved with the server. A proxy must pass that document on to Labby like the other sign-in addresses. To use the same sign-in for apps that start `labby mcp`, see [shared CLI sign-in](../design/REMOTE_GATEWAY_TARGET.md#share-the-cli-sign-in-with-a-local-mcp-client).

**Where it's stored.** Encrypted, for each server separately, in `$LABBY_HOME/cli-sessions/`, readable only by you. One command at a time may use it. Only `login` ever opens a browser. If a saved sign-in no longer works, other commands tell you so.

**Which one wins.** A `LABBY_MCP_HTTP_TOKEN` you set in your shell wins over a saved sign-in. One that is only in Labby's own `.env` is meant for `labby serve`: commands use a saved sign-in first, and this token if there is none or it no longer works. Where the owner signs in, the shared token belongs to nobody, so actions for the owner refuse it and name the sign-in to use. Addresses set by the Claude plugin only use `CLAUDE_PLUGIN_OPTION_API_TOKEN`. Apps that start `labby mcp` without choosing a server never get a saved sign-in.

For programs without a person, a server can also accept `client_credentials` or enterprise tokens, if you set them up. Those don't use this command.

## When the answer comes back to a port on your computer

Apps such as `codex mcp login lab` open a port on your computer for the answer, and the system picks the number. So for `127.0.0.1`, `[::1]` and `localhost`, the port may be different from the one that was registered. Everything else must be exactly the same: scheme, host, path and query. Other addresses must match completely. When the app picks up its token, it must name the exact address it used, port included, and prove that it began the sign-in (PKCE).

### What your proxy must leave alone

A proxy must not change the `Location` of these answers. A rule such as `proxy_redirect http:// $scheme://;` turns the address into HTTPS. Your browser then tries HTTPS on a port that only speaks HTTP, nothing happens, and the app gives up.

Turn such rewriting off for Labby's sign-in addresses, or put rules in front of it that keep addresses of this computer. In SWAG they must come before the `proxy.conf` line:

```nginx
proxy_redirect http://127.0.0.1: http://127.0.0.1:;
proxy_redirect http://localhost: http://localhost:;
proxy_redirect http://[::1]: http://[::1]:;
include /config/nginx/proxy.conf;
```

Do the same for the return address of your sign-in service (`/auth/google/callback`, `/auth/oidc/callback` or `/login`), and for every page of Labby's that sends people back to an app. Leave other addresses, and the protections of HTTPS, as they are. Test the proxy's settings before you reload it.

Then try a new sign-in, let the app get its token, and make a real call. A line about the callback in the log doesn't prove that it all worked. If it hangs, compare the whole address in the browser with the one the app asked for, and look whether Labby got a `/token` request afterwards. Never copy codes, `state` values or tokens into logs or reports.

## What Labby checks at startup

With sign-ins turned on, `labby serve`:

1. checks `LABBY_PUBLIC_URL`, `LABBY_AUTH_ADMIN_EMAIL`, `LABBY_TOKEN_ENCRYPTION_KEY` and the settings of exactly one sign-in service
2. opens the database for sign-ins (SQLite), and encrypts old Google entries that weren't
3. loads its signing key (Ed25519), or makes one. An old RSA key is put aside and replaced at the first start after an update
4. gets the service ready. It reads Authelia's description now, and asks an `oidc` service only at the first sign-in

If any of this fails, Labby doesn't start. That includes:

- `LABBY_AUTH_MODE=oauth` without `LABBY_PUBLIC_URL`
- missing settings for the service, or settings for more than one
- no `LABBY_TOKEN_ENCRYPTION_KEY`
- no `LABBY_AUTH_ADMIN_EMAIL`, because then nobody is allowed in
- a database or key file that others can read or change

## Who gets in, and what they may do

These are two questions. The list of emails and domains only decides who gets **in**. What they may **do** is kept in Labby's list of people, with Teams, Projects and admins: see [People and permissions](../services/ACCESS.md).

### In the browser

For each request from a signed-in browser, Labby sets the most that person may do (`crates/labby-auth/src/middleware.rs`):

| How they got in | Rights, unless you changed them |
| --- | --- |
| Their verified email is in `LABBY_AUTH_ADMIN_EMAIL` | those of the token (`lab:read lab:admin`) |
| They are on the list, or with Authelia or `oidc` from an allowed domain | the same with each `<prefix>:admin` lowered to `<prefix>` (`lab:read lab`) |
| Only through the domains for Viewers | `lab:read` |

Someone on the list also gets a place in the list of people the first time they open the web console, with the role you chose when you added them (see [let someone in](../services/ACCESS.md#let-someone-in)).

So being on the list never makes anyone an admin. If someone was made an admin in the list of people (`platform.manage`, for example with `access.platform_admin.grant`), their browser gets `lab:admin` on `/v1` addresses (`crates/labby/src/api/platform_admin_elevation.rs`). This needs the list of people to be available. Otherwise they keep the lower rights. It doesn't count for MCP addresses, for tokens of apps, or for the shared token.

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

What this means for you:

- `requires_admin` actions (for example `setup` drafts, `snippets`,
  `server_logs`, `doctor`, and `browser` admin actions) are for
  the admins you set and for people with
  `platform.manage`, and not for everyone on the list.
- To make someone an admin, either add their email with the
  `admin` role (which grants `platform.manage` at first sign-in) or do it
  later with `access.platform_admin.grant` on their `principal_id`.
  Adding an email with the normal role `member` doesn't do it.

### Domain allowlist behavior by provider and surface

`LABBY_AUTH_ALLOWED_EMAIL_DOMAINS` is checked in three places, and today they don't agree:

| Where | Google | Authelia, `oidc` |
| --- | --- | --- |
| When someone signs in (`crates/labby-auth/src/authorize.rs`, `check_email_allowlist`) | the company the account belongs to (`hd`) | the domain of the verified email |
| At every later request from the browser (`middleware.rs`, `sqlite.rs` `find_authorized_bound_browser_session`) | the domain isn't looked at, so someone who got in only through it isn't allowed. Unless the domains for Viewers let them in, their sign-in is ended and they get a `401` | the end of the email address |
| When someone joins a project's MCP team by themselves: a request with a sign-in, at an address tied to a Project, whose servers include `team-depot` (`crates/labby/src/api/protected_mcp_route.rs`, then `AuthState::is_current_identity_authorized`, then `is_email_authorized`) | the end of the email address, not `hd` | the end of the email address |

With Google this means: someone who gets in only through their domain can sign in, and is out again at the next page (unless the domains for Viewers let them in). The same person can become a member of a Project through an MCP address tied to it, because there the end of their email counts.

> **Known problem.** This is finding SEC-M1 from the review of PR #637, and it still has to be decided how it should be. Until then, don't rely on `LABBY_AUTH_ALLOWED_EMAIL_DOMAINS` for Google in the browser, and expect that it can let people join a Project's MCP team by the end of their address. Add people one by one, or use the [domains for Viewers](../services/ACCESS.md#automatic-viewer-membership).

With Linear and a team's MCP server you always have to add each email. Domains don't count there, and with a team's MCP server the domains for Viewers don't either.

### One person, several accounts

Labby knows a person by their sign-in service and their ID there, not by their email. So a private and a work Google account are two people for Labby, even if both are yours. The second one shows as `unprovisioned` until someone lets it in. You can't merge people. There are two ways to connect a second sign-in: the first owner can [add another for themselves](../services/ACCESS.md#add-another-sign-in-for-the-owner), and everyone can be [moved to another login](../services/ACCESS.md#move-everyone-to-another-login).

## The first owner, and keys for one project

There are two ways to make the first owner:

- **In the browser**, with `POST /v1/access/bootstrap-owner`. You must be signed in with an email from `LABBY_AUTH_ADMIN_EMAIL` and have `lab:admin`, and the request needs the CSRF token.
- **On the computer itself**, with `labby auth bootstrap`. See [Set up Labby for local use](../guides/LOCAL_ACCESS_BOOTSTRAP.md). It works only with a one-time proof (256 bits) that you make while Labby is stopped and still new. Being on the same computer isn't enough by itself.

The second way creates the owner, the first Project, its Loadout and address, and the key for it, all in one step. It doesn't need sign-ins. Its addresses take `X-Labby-Bootstrap-Proof` only from the same computer, directly or over a Unix socket, refuse requests that came through a proxy, answer every refusal the same way, and tell browsers not to store anything.

A key for one project (`lby_pc_v1_...`) is neither a sign-in token nor `LABBY_MCP_HTTP_TOKEN`. Labby checks it anew with every request: the key itself, the Project, the permissions, the Loadout and the address. So if you take it back, it stops at once, and so do browser sign-ins made with it, even if they are still listed for a moment. Labby's main MCP address takes such a key only if it was made for that address. One made for another address works there.

`POST /token` only trades sign-ins. It never takes a bootstrap proof, and never gives out a project key. Never edit the list of people by hand or make up entries in it.

## How an app registers and signs in

With sign-ins turned on, Labby has:

- `POST /register`
- `GET /authorize`
- `GET /auth/google/callback`
- `GET /auth/oidc/callback`
- `GET /login` (only with `oidc`)
- `GET /native/callback`
- `POST /native/poll`
- `POST /token`

An app says where the person should go after signing in (its redirect address). Labby accepts:

- addresses on the same computer, and addresses that open an app, always
- the usual ones of ChatGPT and Claude, as long as you set no list of your own
- what your list allows, in `LABBY_AUTH_ALLOWED_REDIRECT_URIS` or `[auth].allowed_client_redirect_uris`. **Your list replaces the built-in one.** `https://*` allows every HTTPS address, so use it only if you mean that

It refuses other public addresses. There are limits on how often apps may register or start a sign-in, and on how many unfinished sign-ins Labby keeps. `/authorize` answers `422`, without sending anyone on, if a value is too long: 2,048 bytes for `client_id`, `redirect_uri` and `resource`, 4,096 for `state` and `scope`, and 128 for `code_challenge`. If the `return_to` of a browser sign-in is longer than 4,096 bytes, people land on the start page.

### What registration answers

`POST /register` follows [RFC 7591](https://www.rfc-editor.org/rfc/rfc7591):

- **It worked:** HTTP `201 Created` with the redirect addresses, a client ID and `token_endpoint_auth_method: "none"`. Such clients get no secret. They still need PKCE and the person's consent.
- **The redirect address isn't allowed:** HTTP `400` with `error: "invalid_redirect_uri"`.
- **Something is missing, empty or not right:** HTTP `400` with `error: "invalid_client_metadata"`.
- **Too large or too often:** `413`, or `429` with `Retry-After`.

Answers have `Cache-Control: no-store` and `Pragma: no-cache`. Errors use `error` and `error_description`, as the standard says, and not Labby's own `kind` and `message`. The server's log has the kind and the request ID. The error text never repeats the query of a refused address or anything from inside Labby.

### Connect Gemini

If Gemini says that automatic registration failed, look at what Labby answered to `POST /register` before you type in any client details. That Gemini found Labby doesn't mean that it could register.

Copy the redirect address from Gemini's window, and check which ones it really sent. It can be more than one. One real registration sent six, with two paths on three hosts, all with the same partner ID:

```text
https://oauth-redirect.googleusercontent.com/r/<partner-id>
https://oauth-redirect-sandbox.googleusercontent.com/r/<partner-id>
https://oauth-redirect-test.googleusercontent.com/r/<partner-id>
https://oauth-redirect.googleusercontent.com/a/<partner-id>
https://oauth-redirect-sandbox.googleusercontent.com/a/<partner-id>
https://oauth-redirect-test.googleusercontent.com/a/<partner-id>
```

These are examples of what was seen, not a list to trust. One address that isn't allowed makes the whole registration fail. The log shows which hosts were refused (up to 16 for each request) and how many addresses were sent, but never paths or queries.

Add only the exact addresses you have checked to `LABBY_AUTH_ALLOWED_REDIRECT_URIS`, or to `[auth].allowed_client_redirect_uris` if the variable isn't set. Keep the entries you have, and the exact partner ID. Don't allow all of Google's hosts, or `https://*`, just to get past this.

The environment wins over `config.toml`, and your list replaces the built-in one. Restart Labby and check that it uses the new value. Changing only `config.toml` does nothing while the variable is set.

Then connect again in Gemini, agree to its notes on custom apps, and check every step: registration, the consent page, the token, and a call that only reads. Don't paste Labby's token or your Google app's secret into Gemini's field for a client secret. They are for other things.

See [Google's custom app guide](https://support.google.com/gemini/answer/17209137)
and [Google Account Linking registration](https://developers.google.com/identity/account-linking/registration).

### Sign-in provider in the metadata

`/.well-known/oauth-authorization-server` has `sign_in_provider`, a Labby
extension: `google`, `authelia`, `linear`, `mcp_team` or `oidc`. A signed-out
client uses it to put the provider's name on its sign-in button. Clients must
accept its absence and values they don't know, and show a plain sign-in button.

### Client ID metadata documents

An app can skip registration and use an HTTPS address as its `client_id`. At that address is a document that describes the app (CIMD, `draft-ietf-oauth-client-id-metadata-document`). Labby says that it supports this with `client_id_metadata_document_supported: true`. The rules for the document:

- `client_id` in it must be exactly the address it came from.
- It needs `client_name` and at least one entry in `redirect_uris`. Each must be allowed, as for registration.
- `token_endpoint_auth_method` is the way the app prefers to prove itself, and must be `none` or `private_key_jwt`. An app that can do more than one may list them in `token_endpoint_auth_methods_supported`, and every entry must be one of these two. Labby then takes any of them. Without that list, only the preferred one counts. In the standard (RFC 8414) this name belongs to sign-in *servers*, but ChatGPT puts it into its **client** document, and Labby accepts that.
- If `private_key_jwt` is among them, keys are required, even if the app prefers `none`. They are in the document (`jwks`) or at an address (`jwks_uri`, as ChatGPT does). Keys in the document win, and Labby then doesn't fetch the address.
- A `jwks_uri` must be HTTPS and public: no private, loopback, link-local or CGNAT address, and no private top-level domain. Otherwise Labby refuses at `/authorize` already, and not only at `/token`.
- Labby fetches those keys when it first needs them and keeps them for a while. If a key's `kid` isn't among them, it fetches again, so an app can change keys at any time.

**The steps of a sign-in:**

1. The app registers a redirect address, or uses a document as above.
2. It sends the person to `/authorize` with `response_type=code`.
3. Labby remembers the request and sends the person to your sign-in service.
4. The service sends them back: to `/auth/google/callback` for Google, `/auth/oidc/callback` for Authelia, `/login` for `oidc`, `/auth/linear/callback` for Linear, or `/auth/mcp-team/callback` for a team's MCP server. Only the one of your service works.
5. Labby checks that the email is verified and allowed: in `LABBY_AUTH_ADMIN_EMAIL`, on the list in Settings, or from an allowed domain. An email that isn't verified is always refused. Someone in the browser then gets a 401, and an app gets `error=access_denied` at its redirect address (RFC 6749 §4.1.2.1).
6. Labby gets the service's token itself, and sends the person back to the app with a code of its own.
7. The app trades that code at `/token` for a token of Labby's. With Google it can also renew later, if Google allowed that. With Authelia and `oidc`, Labby renews by its own rules.

Google's tokens never leave the server.

### Picking up the answer from Labby

Programs without an open port, such as `labby auth login`, can let Labby take the answer. They register Labby's `native_callback_endpoint` and request `/authorize` with `Accept: application/vnd.labby.native-oauth-start+json`. Labby answers with an `authorization_url` to open and a random `poll_token`. The program opens the address, and then sends `POST native_poll_endpoint_v2` with `{ "poll_token": "..." }` until it gets the code, once.

- The program's own `state` only ties the answer to the request. Labby never takes it in place of the `poll_token`.
- Labby stores only the SHA-256 of the `poll_token`, tied to this program, address and PKCE value. Someone who knows only `state` gets `202 Accepted` and never the code.
- The `poll_token` is never part of an address. So it isn't in logs, the browser's history or `Referer`. Both answers have `Cache-Control: no-store`.
- Labby announces this only with `native_poll_endpoint_v2` and `native_authorization_start_media_type`. The older `native_poll_endpoint` is left out on purpose, so that older programs use a port on the computer and don't try the old way. Update the Labby server first. New programs then find this by themselves, and old ones keep working.

**With Google:**

- Labby asks Google for a token it can renew (`access_type=offline`).
- It makes Google ask for consent (`prompt=consent`), unless exactly one allowed email already has a Google sign-in stored for this client ID. All apps of one person share that sign-in.
- If Google sends nothing to renew with, Labby uses the stored one of that person if it fits the client ID. If there is none, the sign-in fails with `server_error` and asks to connect again with offline access.
- Labby checks the signature, issuer, audience and end date of Google's `id_token` before it accepts anyone.

## Pass an answer on to another computer

Sometimes the browser is on one computer and the app that waits for the answer on another. Run this on the computer with the browser:

```bash
labby auth relay local --machine node-a --port 38935
labby auth relay local --forward-base http://node.internal.example:38935/callback/node-a --port 38935
```

It listens on `127.0.0.1:<port>` and passes the last step of the sign-in on, and nothing else. The app on the other computer must already be waiting. The command leaves out `Cookie`, `Authorization` and similar headers on the way there, and `Set-Cookie` and the like on the way back. It makes no tokens and doesn't finish the sign-in itself. That stays with the app.

## Public Callback Relay

Labby can also do this at a public address, for computers without a screen or that a browser can't reach:

```text
https://callback.example.com/callback/<machine>
https://callback.example.com/callback/<machine>/<suffix>
```

If your browser and app are on the same computer, you don't need it. In Codex it looks like this:

```toml
mcp_oauth_callback_url = "https://callback.example.com/callback/devhost"
```

The relay only passes the answer on to the computer you registered. Checking it and getting the token stays with Codex or whichever app asked.

- Nobody has to sign in at `GET|POST /callback/<machine>[/*suffix]`. Changing the list, under `/v1/oauth/relay/*`, needs `lab:admin`.
- A target must be `http://<tailscale-ip>:38935/callback/<machine>`, with an address from Tailscale's range `100.64.0.0/10`, such as `http://100.99.0.1:38935/callback/devhost`, and without user name, query or `#`.
- The log never has the query, the body, sign-in headers, cookies, `code`, `state` or the full target.
- The relay follows no redirects, and takes `Location` and `Set-Cookie` out of the answer.
- `/healthz` only says that Labby runs, the relay is on and the list is loaded. To check whether the computers can be reached:

```bash
labby doctor relay --probe-targets --json
```

Admins can also manage the list under **Settings › OAuth relay** or with the [`oauth_relay` service](../services/OAUTH_RELAY.md), which check one computer at a time and also show the ones in `[oauth.machines]`. The relay's own list is separate from that section, in:

```text
~/.labby/oauth-public-relay/registry.json
```

From the command line, also while Labby is stopped:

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

These commands write the file and say `restart_required: true`. Restart `labby serve` so that it sees the change. Changes through Settings, the API or `oauth_relay` count at once, and keep computers that the command line added meanwhile. An import is all or nothing: one target that isn't right and nothing changes.

[Move the callback relay](./CALLBACK_RELAY.md) has the steps for switching a relay that is in use, and back.

## Connect Codex

If Codex and your browser are on the same computer, this is all you need:

```toml
[mcp_servers.labby]
url = "https://labby.example.com/mcp"
```

```bash
codex mcp login labby
```

If the browser can't reach Codex (over SSH, on a remote computer, with WSL, in a container, or without a screen), send the answer through the relay:

```toml
mcp_oauth_callback_port = 38935
mcp_oauth_callback_url = "https://callback.example.com/callback/<machine>"

[mcp_servers.labby]
url = "https://labby.example.com/mcp"
```

The relay needs an entry for that computer, with exactly the same path:

```text
https://callback.example.com/callback/devhost
  -> http://100.99.0.1:38935/callback/devhost
```

On Linux without a place for passwords (no keyring or D-Bus), let Codex keep its sign-in in a file:

```toml
mcp_oauth_credentials_store = "file"
```

Don't do that where the system's own store works.

### Allow more redirect addresses

Labby always accepts addresses on the same computer, and addresses that open an app, such as `cursor://...`, `warp://...`, `vscode://...` and `com.raycast:/...`.

If you set no list, it also accepts the usual ones of ChatGPT and Claude, so those work right away. It doesn't trust every HTTPS address. Plain `http://` to another computer is always refused.

Add others in `LABBY_AUTH_ALLOWED_REDIRECT_URIS` or `[auth].allowed_client_redirect_uris`. For example, for your own callback relay:

```env
LABBY_AUTH_ALLOWED_REDIRECT_URIS=https://callback.example.com/callback/*
```

```toml
[auth]
allowed_client_redirect_uris = [
  "https://callback.example.com/callback/*",
]
```

**What the built-in list has:**

- ChatGPT: `https://chatgpt.com/connector_platform_oauth_redirect`, which ChatGPT should pick with Labby, because Labby names itself in its answers (RFC 9207). `https://chatgpt.com/connector/oauth/{callback_id}` is for servers that don't, and stays allowed. So does the old `https://chatgpt.com/aip/plugin-callback`.
- Claude: `https://claude.ai/api/mcp/auth_callback`
- Google Antigravity: `https://antigravity.google/oauth-callback`

These are addresses to return to, not client IDs. ChatGPT's client ID is the address of its document, `https://chatgpt.com/oauth/client.json`, which Labby checks [as above](#client-id-metadata-documents).

Other apps in the browser (Gemini, VS Code, Zed, Cursor, Windsurf, Cline, Roo Code, Kilo Code, Droid, OpenClaw, Hermes and others) may use other addresses. Add each one once you have checked it. Use `https://*` only if you accept the risk of trusting every HTTPS address.

How an entry is compared:

- The scheme and port must be the same.
- `*` in the host stands for one whole part, as in `https://*.example.com/callback` or `https://callback.*.tv/callback/*`.
- `*` works in the path and query.
- `https://callback.example.com*` is refused, because it would also allow other people's hosts.

List only addresses that you run or trust.

## How Labby checks a token

An app sends `Authorization: Bearer <token>`. The browser uses a cookie, and a CSRF token for changes. Keys for one project are [checked differently](#the-first-owner-and-keys-for-one-project). For a token from a sign-in, Labby:

1. reads the key ID (`kid`) from the token
2. looks for that key among the ones it knows
3. fetches the keys again if it isn't there
4. checks the signature
5. checks that `iss` is the right issuer
6. checks that `aud` is the address the token is for
7. reads the permissions from `scope` (words with spaces) or `scp` (a list)

Labby's own tokens also need `azp`, the ID of the app, not empty and without spaces around it. [The list of connected apps](../services/GATEWAY.md#who-is-connected-to-labby) shows it as `authorized_client_id`. It isn't the name and version that an app says about itself.

A token that can be renewed also has `grant_family`, a random name that stays the same through renewals. It opens nothing. Connections to the agent host use it to end together with their sign-in. Tokens of machines and companies, and older ones, don't have it. The code is in [`jwt.rs`](../../crates/labby-auth/src/jwt.rs) and [`middleware.rs`](../../crates/labby-auth/src/middleware.rs).

### Kinds of signature

- Labby's own tokens: EdDSA (Ed25519)
- Google's ID tokens: RS256, only for checking

### Permissions in a token

Labby writes them in the standard `scope` field, with spaces between them.

### AuthContext

Once a token is accepted, the request carries an `AuthContext` that the code behind it can read:

- `sub`: who the person or app is
- `scopes`: what they may do
- `issuer`: who issued the token

Older tokens, from before Labby recorded where an identity comes from, still get an `AuthContext`, so ordinary addresses work. They get no `VerifiedIdentity`, so everything that depends on who exactly it is refuses them. A token whose record of this is broken or contradicts itself is refused completely.

## Getting and renewing tokens

`POST /token` takes:

- `grant_type=authorization_code`
- `grant_type=refresh_token`
- `grant_type=client_credentials`, if you set up a machine client
- `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer`, if you set up a company's issuer

What to know:

- A code works once.
- With Google, Labby can renew only if it has a Google sign-in of that person that can be renewed. With Authelia, it renews by its own rules.
- Each renewal gives a new refresh token, and the old one can't start another renewal. If the answer got lost, an app that repeats exactly the same request within a short time can get the same answer again, after Labby has checked the person's rights. That makes no further token.
- `POST /revoke` ends a refresh token, and doing it twice is fine.
- You register machine clients in `LABBY_AUTH_MACHINE_CLIENTS_JSON`. They prove themselves with `client_secret_basic` or `private_key_jwt` (RFC 7523).
- You list a company's issuers in `LABBY_AUTH_ENTERPRISE_ISSUERS_JSON`. Their tokens must have `typ=oauth-id-jag+jwt`. Labby checks the issuer, audience, client, address, permissions, end date and signature, and that each is used only once.
- Every answer of `/token`, good or bad, must have `Cache-Control: no-store` and `Pragma: no-cache`.

An example of a machine client:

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

For `private_key_jwt`, leave out `client_secret` and add the public keys as `jwks`. Machine clients can't use `jwks_uri`. An issuer has `issuer`, either `jwks_uri` (HTTPS) or `jwks`, and if you like `allowed_client_ids`. When Labby fetches documents or keys, it follows no redirects, accepts only HTTPS and public addresses, and limits the size of client documents. It keeps what it fetched as long as `Cache-Control: max-age` says.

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

### When something goes wrong

Labby keeps "you aren't signed in" and "something inside Labby failed" apart:

- `/auth/session` says that nobody is signed in only if that is really so.
- If the database, the signing key or the sign-in service fails, the answer must be a 5xx error in Labby's usual form, never `authenticated: false`.
- If `/auth/logout` fails, it says so.
- Log lines about the sign-in service must keep the same `kind` for the same failure.

`GET /auth/session` answers:

- `200` with `authenticated: false` when nobody is signed in. `login_available` says whether signing in in the browser is set up at all.
- **Settings > Sign-in providers** shows **Browser sign-in** as Active only if `login_available` is `true`. With only a token it shows Off, also to someone who used the token to get in.
- With `Authorization: Bearer <LABBY_MCP_HTTP_TOKEN>`, `authenticated: true` with `sub: "static-bearer"` and an empty `csrf_token`, which a token doesn't need. Its rights are found like anyone's (see [the fields](#get-authsession-authenticated-body)): `is_admin` is `true` in the state `transport`, and in `ready` only if that person holds `platform.manage`. This lets tools such as `agent-browser --headers` use the web console.

### Making the first owner in the browser

`POST /v1/access/bootstrap-owner` exists only if people can sign in in the browser, and is stricter than other `/v1` addresses. It needs a signed-in browser with a matching `X-CSRF-Token`, a verified identity, `lab:admin`, and an email from `LABBY_AUTH_ADMIN_EMAIL`. The email only opens this one door. The owner is then remembered by their sign-in service and ID.

No token, local access, MCP, command line or stdio can replace this. The answer is `{"status":"created"}` or `{"status":"already_applied"}` with `Cache-Control: private, no-store`. Errors have Labby's usual form, and those about the sign-in or CSRF the form of the sign-in. Without browser sign-ins, the address answers `404`. See [People and permissions](../services/ACCESS.md).

The list of people is a database of its own, always at `$LABBY_HOME/access.db` (normally `~/.labby/access.db`). `LABBY_AUTH_SQLITE_PATH` doesn't move it. An address for a choice of servers is tied to a Project with `target.project_id`. Adding and testing an address take `--project-id`. An update keeps it unless you give another `--project-id` or `--clear-project-id`.

**What happens when you take an email off the list** (`DELETE /v1/auth/allowed-emails/{email}`):

1. Labby takes back what the list gave to every account with that verified email: the first Team, the default Project and admin rights. The record says `access.allowlist.revoke` (see [let someone in](../services/ACCESS.md#let-someone-in)). If they joined a Team by themselves through a team's MCP server, that goes too (`access.mcp_team_onboarding.revoke`). Other Teams, and roles that somebody changed by hand, stay.
2. In one step it removes the entry, their browser sign-ins, their refresh tokens, unfinished sign-ins and their stored Google sign-in.
3. Before it answers, it also closes all their connections to your servers. To use one again they have to sign in again.

An access token they already have works until it runs out (`LABBY_AUTH_ACCESS_TOKEN_TTL_SECS`, 3600 seconds unless you changed it) and can't be renewed. That is the only part that isn't immediate, and it is on purpose.

### What the web console must do

It must tell three states apart: `loading`, `unauthenticated` and `auth_error`. It must also:

- keep the `x-request-id` of a failed answer
- offer the sign-in page only if there is one
- remember which ways to sign in the server last named when a check is refused (`401` or `403`) or fails, because those answers don't say
- check again who is signed in when a later request fails with `auth_failed`, or with `validation_failed` because of the CSRF token
- not take other validation errors for a sign-out

#### `GET /auth/session` authenticated body

An authenticated response always carries `authority_state`, which is one of
three values (`crates/labby/src/api/browser_session.rs`,
`authenticated_session_body`):

| `authority_state` | Meaning | `authority` | `remediation` |
| --- | --- | --- | --- |
| `ready` | The sign-in belongs to a person in Labby's list. | `{principal_id, organization_id, authority_generation}` | absent |
| `transport` | This Labby has no list of people yet (there is no owner, the list wasn't available when Labby started, or another process is in charge of it). Only the token or sign-in itself decides. The UI offers owner setup when `owner_bootstrap_available` is true and shows "No access yet" otherwise. | `null` | text telling the admin to finish setting up the owner |
| `unprovisioned` | They signed in, but aren't in Labby's list of people. The UI shows "No access yet". Signing out and in again does not change this. | `null` | "This identity is authenticated but has no access authority yet. Ask an administrator to add this identity to a team." |

The server `remediation` string is canonical; the web UI shows it and falls
back to a built-in one only when the field is absent. The exception
is a `transport` session that is not offered owner setup: it gets the UI's own
text, because the server's describes a step that person cannot take. Onboarding
steps are in [Onboard a teammate](../services/ACCESS.md#let-someone-in).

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
  listed in `LABBY_AUTH_ADMIN_EMAIL`, in all three states. Only these people may change the list of admins (`setup.settings.env.update`, section `authentication`) and the list of allowed emails (`/v1/auth/allowed-emails`). `is_admin` isn't enough for that. The web console shows both only when this is `true`.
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

### Kinds of errors

Most errors have the form described in [Errors and recovery](../dev/ERRORS.md). Two are special:

- `invalid_grant` is the standard error for a code or refresh token that ran out, isn't known or doesn't fit
- `oauth_needs_reauth` comes with `401 Unauthorized` when Google refuses to renew (`invalid_grant`). The app has to connect again with a new sign-in

## How apps find the sign-in

An app asks Labby where to sign in, before it has any token:

```http
GET /.well-known/oauth-protected-resource
```

**Nobody has to be signed in** to read this. The answer:

```json
{
  "resource": "https://lab.example.com",
  "authorization_servers": ["https://lab.example.com"],
  "scopes_supported": ["lab:read", "lab", "lab:admin"],
  "bearer_methods_supported": ["header"]
}
```

### The hint in a 401

If a request isn't signed in, the 401 says where to look:

```http
WWW-Authenticate: Bearer resource_metadata="https://lab.example.com/.well-known/oauth-protected-resource", scope="lab:read"
```

Labby sends this only if `LABBY_PUBLIC_URL` is set, and never names `localhost`. For reading it asks for `scope="lab:read"`. Running tools or managing Labby can need `lab` or `lab:admin`, at the same address.

## Servers with an address of their own

Each such address has its own description, at its own host:

```http
GET /.well-known/oauth-protected-resource/<route-path>
```

With `public_host = "mcp.example.com"` and `public_path = "/telemetry"` that is:

```http
GET https://mcp.example.com/.well-known/oauth-protected-resource/telemetry
```

`resource` is the public address:

```json
{
  "resource": "https://mcp.example.com/telemetry",
  "authorization_servers": ["https://lab.example.com"],
  "scopes_supported": ["mcp:read", "mcp:write"],
  "bearer_methods_supported": ["header"]
}
```

A request without a sign-in gets a hint for this address:

```http
WWW-Authenticate: Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/telemetry"
```

An app has to ask for a token for `https://mcp.example.com/telemetry` and use it there. The real address of the server behind it stays private. It must not appear in the description, the hint or an error.

Labby accepts its own tokens made for exactly this address. Without a Project it also takes `LABBY_MCP_HTTP_TOKEN`, as `/mcp` does, unless `disable_static_token_with_oauth` is set. An address tied to a Project refuses that token.

An address that is turned off or doesn't exist must not be described or passed on. Its error must not show hosts, paths, private IPs or names of variables. [Give a server an address of its own](../services/GATEWAY.md#give-a-server-an-address-of-its-own) has all settings and `curl` examples to check them.

## Sign-ins for `labby proxy`

`labby proxy --auth oauth` uses your running Labby for the sign-in, with a token for exactly the address it prints. Port and path are part of that:

```text
https://node.example.ts.net:53147/mcp
```

With a random port, every start is a new address. Choose a fixed port for an app you want to keep connected.

Before it opens, the command checks that the running Labby describes its sign-in, has its keys and offers the needed actions. Then it reserves the address through `POST /v1/gateway`, renews that while it runs, and gives it back at the end. If it is killed, the reservation ends by itself after 120 seconds. There are no special addresses for this under `/v1/internal/*`.

Its description is at the top of the host, without the path:

```http
GET https://node.example.ts.net:53147/.well-known/oauth-protected-resource
```

`resource` in it is still the whole address with `/mcp`, and the hint in a 401 points there. A token for another port or path is refused. Sign-ins need HTTPS. With plain HTTP the command stops, and doesn't switch to a token or to no sign-in.

The [stdio MCP proxy guide](../guides/STDIO_MCP_PROXY.md#how-the-oauth-sign-in-works) has more on finding Labby, the times, fixed ports and problems.

## When ChatGPT can't connect

First find out **who** sent the error: your proxy or Cloudflare, Labby's sign-in, the address you opened, or the server behind it.

### "Registration endpoint returned 403"

ChatGPT shows:

```text
Dynamic client registration failed: registration endpoint returned 403
```

Did `POST /register` reach your computer? In nginx or SWAG, look for ChatGPT around that time:

```bash
grep -E 'POST /register|/\.well-known/oauth|GET /mcp|POST /mcp' \
  /path/to/nginx/access.log | tail -n 80
```

- You see `GET /.well-known/oauth-protected-resource/<path>` and `GET /.well-known/oauth-authorization-server`, but no `POST /register`: something in front of Labby blocked it.
- `POST /register` is there with a 4xx: look at Labby's log and the allowed redirect addresses.
- `POST /register` is there with a 201: registering worked. Go on with the next section.

Cloudflare can block ChatGPT's `POST` and let the `GET` requests through. Go around it with `--resolve` to check:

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

To test the redirect addresses, use the real one from the connection that failed. The one above only shows the form.

If this gives 201 and ChatGPT still gets 403, change Cloudflare and not Labby. The easiest way is to set the host to DNS only. Or add an exception for just these paths:

- `/.well-known/oauth-protected-resource*`
- `/.well-known/oauth-authorization-server*`
- `/register`
- `/authorize`
- `/token`
- `/mcp`

If Labby itself refuses, compare ChatGPT's redirect address with `LABBY_AUTH_ALLOWED_REDIRECT_URIS` or `[auth].allowed_client_redirect_uris`. ChatGPT may use one like this:

```text
https://chatgpt.com/connector/oauth/<callback-id>
```

or an older one:

```text
https://chat.openai.com/aip/plugin-callback
```

Your own list replaces the built-in one, so put both in if you need both.

### You signed in, but ChatGPT can't connect

ChatGPT shows:

```text
There was a problem connecting <name>. Try again later.
```

Look at the requests:

```bash
grep -E 'POST /token|POST /mcp|/\.well-known/oauth' \
  /path/to/nginx/access.log | tail -n 80
```

- `POST /token` gives 200 and then `POST /mcp` gives 401: the token is fine, the first real request failed.
- Labby's log says `protected MCP route auth failed: missing bearer token`: ChatGPT sent no token, or didn't find the description of this address.
- It says `protected MCP route auth failed: JWT validation failed`: the token is for another address or from another issuer.
- It says `protected MCP route auth accepted` and then `protected MCP route proxy finish ... status=401`: Labby accepted the token, and the server behind the address refused, because Labby sent no sign-in to it.

The last one happens easily if you want a nicer address for Labby itself. This is **wrong** for that:

```toml
[[protected_mcp_routes]]
name = "root"
enabled = true
public_host = "example.com"
public_path = "/mcp"
backend_url = "https://mcp.example.com/mcp"
scopes = ["mcp:read", "mcp:write"]
```

It checks the token for `https://example.com/mcp` and then passes the request on to another address that also wants a sign-in. To offer a choice of Labby's servers, use `gateway_subset`. Labby then answers itself, with no second sign-in:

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

Labby sets up such addresses when it starts. If you change one while it runs, you may get `restart_required`. Change `config.toml` and restart:

```bash
systemctl restart labby.service
labby route get root --json
```

Then check from outside:

```bash
curl -sS -D - -o /tmp/mcp-unauth-body https://example.com/mcp
cat /tmp/mcp-unauth-body

curl -sS https://example.com/.well-known/oauth-protected-resource/mcp
```

- `GET /mcp` without a sign-in gives 401.
- `WWW-Authenticate` names `https://example.com/.well-known/oauth-protected-resource/mcp`.
- The description has `"resource": "https://example.com/mcp"`.
- The sign-in server in it is the one from `LABBY_PUBLIC_URL`.

After ChatGPT has connected, the log shows:

```text
oauth token response minted access token
protected MCP route auth accepted
initializing HTTP MCP session handler ... route_scope=protected:<route-name>
tool list ok
```

**What ChatGPT may do there.** At an address for a choice of servers, `mcp:read` counts as `lab:read` and `mcp:write` as `lab`, so a token with the usual permissions can list and run the tools. At Labby's main MCP address these two give no tools.

With Code Mode, ChatGPT sees a few tools of Labby's and not every tool of every server:

- `codemode_read` works with `lab:read`, `lab` or `lab:admin`, and can only call tools marked `readOnlyHint: true` and not also `destructiveHint: true`.
- `codemode` and the optional `codemode_ui` need `lab` or `lab:admin`, and can call everything that is allowed.
- `mcp_app`, only at the main address, works with the same permissions as `codemode_read`. Changing which of Labby's widgets show needs `lab:admin`. Its page is on in a new Labby, and an admin can turn that page off without losing the tool. At an address for a choice of servers the tool is missing, because it would change something for the whole Labby.

**Managing servers at such an address.** Lists (`gateway.list`, `gateway.status`, `gateway.mcp.list`, `gateway.import_pending.list`, `gateway.import_tombstones.list`, `gateway.skills.list`) show only the servers of this address. Any other server is unknown there, for reading, testing, changing, removing, turning on and off, restarting, cleaning up, `gateway.oauth.*` and imports. `gateway.test` also refuses a new server's settings (`spec`), because that could start any command. This holds for admins too: the address is a real limit and not only a shorter list.

Some actions aren't limited to those servers, because they create something new or change the whole Labby: `gateway.add` and `gateway.import_pending.approve`, which may add a server that this address doesn't show, and `gateway.reload`, `gateway.protected_route.*`, `gateway.loadout.*`, `gateway.service_config.set`, `gateway.code_mode.set`, `gateway.discover`, and `gateway.import` with `all: true`. That doesn't mean everyone may use them. The token only sets the most a caller can do. They must also be an admin in Labby's list of people (`platform.manage`), or for Loadouts and addresses of a Team they name, hold `scope.manage` there. Naming a Team gives no rights over the whole Labby, and an admin token for this address alone isn't enough. See [who gets in, and what they may do](#who-gets-in-and-what-they-may-do) and [choosing a Team](../access-control/MULTI_USER_AUTHORITY.md#selecting-the-authority-context). So don't treat the list of servers as the only limit.

**Widgets.** With Code Mode on, a server's own tools stay out of the list that people approve. A widget and the tools it calls get through only if the same allowed server has a real `ui://` page for it and passes that page on. Both `proxy_resources` and `expose_resources` count. Only saying that a tool is for a widget isn't enough, a name that isn't clear is refused, and a widget's destructive tools need `lab` or `lab:admin`.

For a server with personal sign-ins, the widget's tools come only from that person's own connection, and so do its `ui://` pages. If a person may not read one, Labby never takes it from a shared connection. You still find everything else with `codemode.search(...)` and `codemode.describe(...)`.

## Your own sign-in to a server, and the shared one

When an admin signs in to a server on the web console, that is the **shared** sign-in. Admins (`lab:admin`) use it. Everyone else needs **their own** and can never borrow the shared one, also not through Code Mode. Signing in again on the web console doesn't help them. If Labby doesn't know who is calling, it refuses. That a sign-in page finished doesn't prove that a certain app can use the result.

The same holds for APIs in Code Mode with `oauth_upstream`. Labby stores only the server's name there, looks up the caller's own sign-in for each call, and adds the token outside the script. Without a person or a sign-in of theirs, or at an address or in a run that is limited to certain tools, such a call is refused.

**If a server says that your sign-in is missing:**

1. From an app with the `lab` permission, call `gateway.oauth.authorize` with `{ "upstream": "<name>" }`. You need `scope.manage` for a sign-in of your own. An app with only `lab:read` can't start one. Do it in another app with the same account, and then go on in the first.
2. Open the `authorization_url` in a browser that is signed in to Labby with the same account, and agree.
3. Try the call again.

In Code Mode, search for `gateway.gateway.oauth.authorize` and describe it, and then call it with the same `upstream`. It shows only if you can use it. That a tool is listed doesn't prove that you are signed in to its server.

Labby takes the person from the request itself, and refuses another name or a server that this address doesn't show. This can't replace the shared sign-in or the central Google one. Each page works once, runs out after a while, and has to be finished in the browser of the same account. Nobody becomes an admin through it.

**If the browser lands on another address.** The server sends you back to `LABBY_PUBLIC_URL`, but your browser may be signed in to Labby at the host of `LABBY_GOOGLE_CALLBACK_URL`. Labby then sends you there once. If you aren't signed in there, you do that first and it goes on. If you are signed in as someone else, a page tells you which account this belongs to, and the sign-in stays open until it runs out. Only the account that began it can finish it.

**Return to your own app.** Pass `return_to` with an `https` address: `{ "upstream": "<name>", "return_to": "https://app.example/after" }`. Its host must be on this list (or in `LABBY_AUTH_PERSONAL_OAUTH_RETURN_ORIGINS`, with commas):

```toml
[auth]
personal_oauth_return_origins = ["https://app.example", "https://dev.example:5880"]
```

- An entry is only `https`, the host and a port if needed, without path, query, `#`, user name or `*`. Addresses on the same computer and ones that open an app don't count by themselves.
- Every path at a listed host is allowed, so list only hosts whose apps don't send people on to somewhere else.
- `return_to` can have 2 KiB, and must not already contain `upstream`, `status` or `error_kind`. Labby adds those: `status` is `ok` or `fail`, and `error_kind` says what went wrong.
- If it isn't on the list or not right, you get `invalid_param` before anything else happens. If you take the host off the list meanwhile, the person lands on `/gateway/oauth/result`. The address is stored with the unfinished sign-in (`upstream_oauth_state.return_to`).
- The shared sign-in (`gateway.oauth.start`) doesn't take `return_to`.

**If an app should be an admin's,** have it ask for `lab:admin` when it signs in, and agree to that. Don't raise other apps to that, and don't copy the shared sign-in to a person. If the app still uses an old connection, connect it again. Then make a real call to the server. That its tools are listed isn't proof.

## Which sign-in counts

With both a token and sign-ins, Labby checks in this order:

1. **The token** (`LABBY_MCP_HTTP_TOKEN`), compared in constant time. If it fits, the request has the rights in `static_token_scopes` (`crates/labby-auth/src/config.rs`), `lab:read` and `lab:admin` unless you changed them. Admins in the browser get the same, and other people on the list get them without the admin part.
2. **A token from a sign-in.** For Labby's own `/mcp` it needs Labby's permissions. Addresses of their own can ask for others, such as `mcp:read mcp:write`.
3. Otherwise a **401**.

The fixed token skips all other checks. So you can use it for scripts while people sign in.

## Labby doesn't open to the network without a sign-in

If you let Labby listen on more than this computer and set up neither a token nor sign-ins, it stops:

```text
refusing to bind HTTP on 0.0.0.0:8765 without authentication.
Set LABBY_MCP_HTTP_TOKEN or LABBY_AUTH_MODE=oauth, or bind to 127.0.0.1 for local-only access.
```

`127.0.0.1`, `::1`, `[::1]` and `localhost` are fine without.

## A full example with Google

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

See if the description is there:

```bash
curl https://lab.example.com/.well-known/oauth-protected-resource
```

Use a token from Labby:

```bash
curl -H "Authorization: Bearer eyJhbG..." \
     https://lab.example.com/v1/gateway \
     -H "Content-Type: application/json" \
     -d '{"action":"gateway.list","params":{}}'
```

## Keep it working



### The encryption key

`LABBY_TOKEN_ENCRYPTION_KEY` protects the sign-ins in `auth.db`. Make one from random bytes, and put it straight into `.env`. Never paste it into a log, a ticket or a chat:

```bash
umask 077
key="$(openssl rand -hex 32)"
# Merge LABBY_TOKEN_ENCRYPTION_KEY=$key into /home/labby/.labby/.env using
# `labby setup` or another backup-first atomic secret-file editor.
unset key
```

`labby setup --provision`, and installing or restarting the host service, look at `/home/labby/.labby/.env`. If sign-ins are on and the key is missing, they first make a copy (`.env.bak.*`), add a new key, set the permissions (`0600`, `labby:labby`) and then restart. A key that is there and right never changes. If it isn't right, the restart stops and nothing is replaced.

**If you lose the key, the stored sign-ins are gone for good.** So before an update or a change to the sign-in settings, back up these together:

- `.env`, with `LABBY_TOKEN_ENCRYPTION_KEY`
- `auth.db`, through SQLite's backup function or while Labby is stopped
- the signing key at `LABBY_AUTH_KEY_PATH`

Keep that backup encrypted and at least as well protected as the computer itself. If the key is lost: stop Labby, and bring back a database and key that belong together. Or revoke the Google sign-ins, start a new database, and have everyone sign in again. Don't make a new key for the old database. It can't read what is in there.

**You can't change the key yet.** There is no command for it. Changing only `LABBY_TOKEN_ENCRYPTION_KEY` makes the stored sign-ins unreadable, and Labby refuses to start or use them. A tool for this, if someone builds and reviews one, would have to:

1. stop Labby's sign-ins
2. make and check a backup of the database, the old key, the settings and the signing key
3. decrypt every stored sign-in and kept renewal answer with the old key, and encrypt it with the new one, in one transaction
4. change the setting at the same time, restart, run `labby doctor` and try a sign-in that only reads
5. keep the old backup until the new pair is proven

### When you change the sign-in service

[Changing the login](#changing-the-login) has the steps that let people keep their accounts. About the database:

Stop every Labby that can write to the shared database, run `labby doctor auth --live` with the new settings for Authelia or `oidc`, and back the database up before the new version starts for the first time. Labby checks Authelia before it changes the database to version 15. It doesn't check `oidc` at startup, so the live check is your only one. After that change, older versions of Labby must stay off. Once it runs, check:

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

`user_version` should be `24`. Version 15 adds the sign-in service, 16 adds indexes for cleaning up, 17 adds two tables for a desktop app that is gone, and 18 allows only `member` and `admin` as roles. If an older entry has another role, the change stops there. 19 to 24 need no check.

`integrity_check` must say `ok`, and `foreign_key_check` must show no rows. The last query about the service must show exactly one row, with the service you chose. Compare the number of entries with the one before. Entries from version 14 belong to Google's issuer and generation `1`.

To go back, stop every Labby and restore the backup from before. Changing only the program or the settings isn't enough.

### Check your settings

`labby doctor auth` looks at the variables, files, permissions and settings, whether Labby runs or not. `labby doctor proxy` checks the public address as an app sees it, and `labby doctor relay` the callback relay. Use these and not the old script `plugins/scripts/check-oauth.sh`, which is only kept for older setups.

### Check a running Labby

Test it through its public address:

- `/health` and `/ready` answer
- `/v1/*` and `/mcp` want a token or a sign-in
- with sign-ins: the descriptions and keys are there
- the addresses in them are the ones you set
- signing in to your servers, and the relay, if you use them

Tests in the code check the exact status codes and headers. Don't copy checks for Marketplace, Fleet or the Registry from old guides. Those are gone.

## Related pages

- [Settings](./CONFIG.md), for the files and which value wins
- [Transport](../surfaces/TRANSPORT.md), for setting up HTTP
- [Errors](../dev/ERRORS.md), for `auth_failed`
- [RMCP](../surfaces/RMCP.md), for what the MCP library does in signing in
