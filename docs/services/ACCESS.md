---
title: "Access Service"
created: "2026-08-23"
updated: "2026-12-25"
---

# Access Service

Labby's durable multi-user authority lives in the access store
(`$LABBY_HOME/access.db`, schema v9; see the
[data model](../access-control/DATA_MODEL.md)). This page is
the operator guide for it:

- the registered `access` service (Teams, invitations, platform
  administration, Team credentials);
- onboarding a teammate, including what "No access yet" means;
- owner bootstrap (browser and offline proof), owner identity link, and owner
  recovery;
- the default Project and the automatic Viewer policy.

Admission and authority are separate. `LABBY_AUTH_ADMIN_EMAIL`, the allowlist,
and the domain settings decide who may sign in. Durable Team, Project, and
platform-administration records decide what a signed-in identity may do. Only
browser sessions whose email is listed in `LABBY_AUTH_ADMIN_EMAIL` (one address
or a comma-separated list) receive `lab:admin` from configuration; everyone
else gets administrative reach only through `access.platform_admin.grant`. See
[Browser session scopes](../runtime/OAUTH.md#browser-session-scopes-and-domain-admission).

## Access actions

The generated [action catalog](../generated/action-catalog.md) is authoritative
for the 19 `access` actions (17 domain actions plus `help` and `schema`), their
parameters, required capabilities, and `requires_admin` flags. Do not copy that
table here. In summary:

| Group | Actions | Required capability |
| --- | --- | --- |
| Platform administration | `access.platform_admin.grant`, `access.platform_admin.revoke`, `access.team.create` | `platform.manage`; `requires_admin` (`lab:admin`) |
| Team membership | `access.team.member.add`, `.remove`, `.role.set`, `.suspend`; `access.team.suspend`, `access.team.activate`; `access.team_invitation.create` | `membership.manage` |
| Invitation accept | `access.team_invitation.accept` | `scope.operate` |
| Team resources | `access.team_project.assign`, `access.gateway_credential.bind`, `access.gateway_credential.revoke` | `scope.manage` |
| Caller identity | `access.whoami` | none: the caller's own account |
| Reads | `access.team.list`, `access.project.effective.list`, `access.gateway_credential.list` | caller projection / `scope.read` |

Surfaces: the `access` MCP tool and `POST /v1/access/admin`, both with the
shared `action` plus `params` envelope. The web command palette runs these
actions through the same endpoint. There is no CLI projection. Browser
sessions must send `X-CSRF-Token` for every action except `help`, `schema`,
`access.whoami`, `access.team.list`, and `access.project.effective.list`. Every
action runs as the verified caller; `principal_id` and `team_id` parameters
select a target and never establish authority.

```http
POST /v1/access/admin
Content-Type: application/json
X-CSRF-Token: <browser-session token>

{"action": "access.team.member.add",
 "params": {"team_id": "<team>", "principal_id": "<principal>", "role": "member"}}
```

Over MCP, call the `access` tool with the same body:
`{"action": "access.team.list", "params": {}}`.

`access.whoami` tells a client who it is signed in as, without asking an
upstream. The answer has the same shape for every login:

```json
{"account_id": "<principal>", "email": "person@example.com"}
```

`account_id` is the Labby account. It stays the same when the account moves to
another login. `email` is the address that login verified, and `null` when none
was verified, as with the static bearer token. Labby keeps no personal name from
a login, so the answer has none.

Team roles are `owner`, `admin`, and `member`. A Team role does not by itself
grant Project authority; `access.team_project.assign` gives the Team an explicit
Project role.

Repeating a change that is already in place succeeds for an authorized caller
and records nothing: no epoch, revision, or audit change. This covers
`access.team.suspend`, `access.team.activate`, and
`access.team.member.role.set`, `.suspend`, and `.remove`, so a retry after a lost
response is safe. Suspending a Team also ends the Team-based authority of its
own owners and admins, so only a platform administrator can repeat that
suspension or activate the Team again. In the same way, someone who gave up
their own Team authority (by removing, suspending, or demoting themselves) gets
`forbidden` when they repeat that change.

### Error kinds

Access actions use the canonical agent error envelope
(`crates/labby/src/dispatch/access_errors.rs`):

- `forbidden`: the caller lacks authority, or the target does not exist. Absent
  and unauthorized targets return the same denial so identifiers cannot be
  enumerated.
- `invalid_param`: malformed Team, Project Loadout, or bootstrap input.
- `not_found`: no Team Gateway credential binding for that upstream (only after
  Team authority is proven).
- `conflict`: creating a Team or a Gateway credential binding with an id that is
  already in use, removing or demoting the last active Team owner, a different
  Project Loadout assignment, or conflicting owner bootstrap state.
- `access_setup_required`: the access store is missing or uninitialized, or it
  is of an older schema. The message says which: owner setup, a pending
  bootstrap, or `labby state access migrate` with the found and needed schema.
- `service_unavailable`: the access store is locked, read-only, corrupt, insecure, newer than this binary, or busy.

## Onboard a teammate ("No access yet")

The default onboarding below is unchanged. An operator may explicitly configure
a different active local Team for new individually allowlisted ordinary members
of the verified MCP Team login; see [host-only onboarding](../runtime/CONFIG.md#inbound-oauth-configuration).
That path grants only its selected Team Member role and inherited Project access,
not a direct default-Project or platform grant. Removing the allowlist entry revokes
the automatic grant and, as for everyone else, any Initial Team, default-Project,
and platform administrator grant. Other Teams and manual role changes remain.


1. **Add the email.** In **Settings → Authentication → Allowed users**, enter
   the teammate's email and choose a role: **Member** (Initial Team member,
   default Project member) or **Admin** (Initial Team admin, default Project
   admin, and platform administrator). API: `POST /v1/auth/allowed-emails`
   with `{"email": "...", "role": "member" | "admin"}`; `role` defaults to
   `member`. The role vocabulary is `labby_auth::AllowedUserRole`, enforced
   by the auth store and by a schema `CHECK` on `allowed_users.role`; other
   values are refused with `validation_failed`. Emails are trimmed and
   Unicode-lowercased with one shared fold (`labby_auth::util::normalize_email`)
   on every store and lookup path. Only a configured admin's browser session
   (one whose email is in `LABBY_AUTH_ADMIN_EMAIL`; `/auth/session` reports
   this as `is_configured_admin`) may read or change the allowlist. Platform
   administration alone (`is_admin`) is refused with `forbidden`, and the web
   UI offers the Authentication panel only to configured admins.
2. **The teammate signs in.** On their first `GET /auth/session` the server
   matches the provider-verified email (never the session's display email)
   against the allowlist and creates the Principal, Team membership, Project
   membership, and any platform-admin grant in one transaction
   (`crates/labby/src/access/team_provision.rs`, `provision_allowlisted`),
   audited as `access.allowlist.provision`. The allowlist is re-checked
   under the access writer immediately before provisioning, so an entry
   removed after the session's first lookup admits nothing. A writer held by
   another commit is waited for up to two seconds; only exhausting that
   deadline is logged as a warning. The session projects `ready`
   immediately. Emails listed in `LABBY_AUTH_ADMIN_EMAIL` are admitted as
   `admin` the same way. An identity that already has a Principal — for
   example one admitted earlier by the Viewer domain policy or by MCP
   auto-provision — is never upgraded by the allowlist; change its access
   with `access.team.member.role.set`, `access.team.member.add`, or
   `access.platform_admin.grant`. A `revoked` Initial Team membership also
   blocks allowlist re-admission.
3. **Later changes** use the `access` service: `access.team.member.role.set`,
   `access.platform_admin.grant` / `.revoke`, `access.team.member.remove`.
   Suspending or removing the last active Team membership of somebody who was
   in the Initial Team also sets their default-Project membership to `disabled`,
   in the same transaction and with an audit row of its own (reason
   `no_active_team`). A platform-administrator grant is separate and ends only
   with `.revoke`. To move somebody to another Team, add them there first: a
   later `.add` does not bring a disabled Project membership back, and access
   then needs `access.team_project.assign` for the new Team.
4. **Removing the entry** (`DELETE /v1/auth/allowed-emails/:email`) revokes
   sign-in and the durable access the entry granted, in that order of
   evidence: for every provider-verified identity of the email it sets the
   Initial Team membership to `revoked`, the default-Project membership to
   `disabled`, and any platform administrator grant to `revoked`, in one
   access-store transaction audited as `access.allowlist.revoke`; then it
   removes the allowlist row and revokes the identity's browser sessions and
   renewable credentials. The access writer is held until the row is gone so
   a first sign-in racing the removal cannot re-provision. The Principal row
   is kept for audit history, and Team `owner` authority is never touched.
   Re-adding the email later does **not** re-provision the identity, because
   its revoked Initial Team membership blocks allowlist admission; restore
   access through an explicit recovery workflow: `access.team.member.add`
   refuses an existing membership row and `.role.set` refuses revoked rows.
   `access.platform_admin.grant` alone does not restore Team or Project membership.
   If the access store is unavailable the
   removal fails with `service_unavailable` and the entry stays, so a retry
   revokes everything together.

A teammate with the **Member** role does not get every server that the
administrator set up. A server that runs with the installation's own access, like
a local command or a saved token, is for administrators until the administrator
shares it or adds it to a protected route or Loadout for the teammate's Team.
See [Who may use an upstream](./UPSTREAM.md#who-may-use-an-upstream).

Until the owner has finished setup, accounts that are not listed in
`LABBY_AUTH_ADMIN_EMAIL` see "No access yet" with a note that names that setting
but not the addresses in it. To let another account finish setup, change the
setting, restart Labby and reload the page. Where people sign in only with a
token, the note says to run `labby doctor` on the host, finish an offline bootstrap
if one is pending or else run `labby setup --role server`, and restart Labby.

A listed administrator sees this page instead of the setup form while an
[offline bootstrap](../guides/LOCAL_ACCESS_BOOTSTRAP.md) is pending, or when the
access store was unavailable as Labby started. Run `labby doctor`, fix what it
reports and restart Labby. In the second case people who already had access see
this page too, as long as they are still signed in; an `oidc` login refuses new
sign-ins until the store is back. A store that is locked, damaged, insecure, read-only or from a
newer Labby gives an error instead of this page.

Once Labby is set up, "No access yet" appears for an identity that signed in but
is on neither the allowlist nor the admin list, for example one admitted by
`LABBY_AUTH_ALLOWED_EMAIL_DOMAINS` alone; add the email with a role to admit
it. For such a domain-only identity the web UI's no-access screen makes one
read-only `GET /v1/catalog` so the [automatic Viewer policy](#automatic-viewer-membership)
can run, then reloads the session. It also appears when admission could not
be written to the access store, for example while it is busy; the next session
read retries.

### Using a second account (for example work and personal)

Labby keys each Principal on the identity provider's issuer plus subject. A
different Google account is a different Principal, even for the same person.
It signs in as `unprovisioned` and must be onboarded with the steps above like
any teammate, with its own Team memberships. Principals cannot be merged. Only an
[owner identity link](#owner-identity-link) and an
[identity move](#identity-move) add an identity to an existing Principal.

## Owner bootstrap

The first owner is created exactly once, by one of two entry points that write
the same reserved Organization, owner Principal, identity link, default
Project, owner membership, and audit rows. Both refuse a store that is not
pristine.

### Browser bootstrap

When OAuth browser mode is configured, Labby mounts one narrow HTTP route:

```http
POST /v1/access/bootstrap-owner
Content-Type: application/json
X-CSRF-Token: <browser-session token>

{
  "organization_name": "Local",
  "project_name": "Default"
}
```

This is not a general policy-mutation API. It has no CLI, MCP, Code Mode,
stdio, or bearer-automation projection. The web UI offers owner setup only
when `GET /auth/session` returns `owner_bootstrap_available: true`.

#### Authorization boundary

The request succeeds only when every gate is satisfied:

- OAuth browser mode is configured;
- the normal `/v1` middleware validates the session cookie and matching `X-CSRF-Token`;
- that middleware supplies both `AuthContext` and a canonical `VerifiedIdentity` derived from the authenticated session;
- the session carries `lab:admin`; and
- the authenticated email matches the configured `LABBY_AUTH_ADMIN_EMAIL` case-insensitively.

The configured email is an eligibility gate for this initial operation, not the durable Principal key. The stored owner link comes from the middleware-derived canonical provider issuer and subject. Request JSON cannot provide or override identity.

A static bearer, OAuth bearer without a browser session, local credential, Unix peer, MCP request, CLI/stdio invocation, forged handler extension, or loopback origin cannot bypass these gates. Loopback placement is not authentication.

#### Behavior and responses

Both names are trimmed, limited to 128 bytes, and reject empty or control-containing values. A successful transaction creates the reserved rows and bootstrap metadata atomically.

Success is intentionally redacted:

- `201 {"status":"created"}` means the transaction created the bootstrap state.
- `200 {"status":"already_applied"}` means the same identity and names were already applied.

The response never returns Principal IDs, provider subjects, identity fingerprints, policy rows, or database details. All handler responses use `Cache-Control: private, no-store` and the canonical agent error envelope; authentication and CSRF rejections retain the shared auth-middleware envelope. A missing or invalid browser session returns `401`; a missing or invalid CSRF token, malformed JSON, or invalid name returns `422`; authorization failures return `403` (kind `forbidden`; the message currently distinguishes "caller is not the configured admin" from other denials); conflicts return `409`; unavailable, busy, or integrity-failing storage returns `503`. When OAuth browser mode is absent, the route is not mounted and the ordinary router fallback returns `404` before request-body validation.

Doctor inspects access-store health read-only. Setup of a token-only server creates its owner from the static credential when there is none; it never replaces an owner, and leaves a pending bootstrap or a blocked store as it is. Neither calls this endpoint or repairs authorization state.

### Offline proof bootstrap

`labby auth bootstrap` (`prepare`, `consume`, `status`, `recover`,
`cleanup`) creates the owner from a one-time 256-bit proof prepared offline
while the installation is pristine, through `POST /auth/bootstrap/consume` and
its sibling `/auth/bootstrap/*` routes. It also issues a project-bound product
credential. Loopback location by itself grants nothing. See
[Local access bootstrap](../guides/LOCAL_ACCESS_BOOTSTRAP.md).

### Existing stores

Owner bootstrap never migrates an existing older-schema store. Upgrading a
v1–v8 store to v9 is the offline `labby state access migrate` flow in
[MIGRATION.md](../access-control/MIGRATION.md).

Because every schema crossing costs the operator an approved offline
migration, the schema version is bumped only when a shipped feature reads or
writes the new tables. Tables with no reader or writer outside the migration
code do not justify a bump. Schema v8 added recurring Task schedules
and the image tables of the Dev Containers service. Both services were since
removed; their tables remain, unused, until another change needs a new version.
Schema v9 adds consumed local Artifact distribution state. Pairing and network
delivery remain outside that schema; the migration suite pins the current table set.

## Owner identity link

Owner-link adds one more external identity to the existing owner Principal. To
take everybody to another login, use an [identity move](#identity-move). There
is no other way to link or merge Principals.

1. With the gateway stopped, approve the specific identity offline:
   `labby auth owner link --approval-file <file>`. The protected JSON
   manifest binds the new identity's fingerprint, the installation, the owner
   Principal, and an existing Project, Loadout, and protected route.
2. Start the gateway. From the new identity's browser session, call
   `POST /v1/access/owner-link/consume` with the session's CSRF token.

Consume accepts only a Google browser session that holds `lab:admin` and whose
verified email equals `LABBY_AUTH_ADMIN_EMAIL`
(`crates/labby/src/api/services/owner_link.rs`). Approval and consumption are
recorded as audit events, and consumption and linking commit in one
transaction.

## Identity move

`labby auth identity move` lets people keep their Principals when the gateway
[changes to another login](../runtime/OAUTH.md#changing-the-login). It runs
offline only and is not an HTTP or MCP action. Four audit events belong to it:

- `access.identity_move.prepare` is the operator's approval: this Principal's
  link, for the fingerprint of one new issuer plus one normalized address, for
  30 days. What a run says about one issuer leaves approvals for others alone. It holds until a later run skips that Principal or names it with
  another address. A skipped
  Principal gets a deny row, which withdraws its earlier approval. A run that
  gives a Principal to another address, or skips one that is not refused at
  sign-in, also removes the link that
  the earlier approval created, or gives a link that was taken over back to its
  account, and ends the sign-ins of that identity.
- `access.identity_move.consume` is its one use. At sign-in, before any session,
  code or account exists, a verified address with an approval adds the new
  issuer and subject as a link of the approved Principal, in one transaction.
  From then on the subject identifies the person and the address no longer
  matters.
- `access.identity_move.list` says that a confirmed run left this Principal
  without an approval, because its address was unknown.
- `access.sign_in.address` keeps the fingerprint of the address somebody signed
  in with, so that a suspended person is known by it.

An identity without an account is refused when its approval is used or expired.
An identity that already has another account keeps it, and a warning is logged,
with one exception: an account that automatic admission made for it
(`team-member-…`) gives its link up and is disabled, if the operator skipped it
or if its person loses nothing by that: it is active, has that one link, only the
memberships that admission gave it, and nothing else in the access store names
it. A new link copies the status of the old one, so a disabled link stays
disabled.

With an [OpenID Connect login](../runtime/OAUTH.md#openid-connect-login) the
access store has the last word at sign-in and at every renewal: a disabled link
or Principal, somebody whose every Team membership is suspended or ended (Project
memberships, for somebody never in a Team), an identity whose subject belongs to
a link of another issuer, and a store that cannot be read are all refused. An
active platform administrator needs no membership. Somebody without a link is
also refused when their address belongs to a refused Principal
(`access.sign_in.address` and `access.identity_move.prepare` rows hold its
fingerprint) that the operator did not
skip, and as long as a refused Principal of an earlier login has no link here and
was in no confirmed run (an approval, a deny or an `access.identity_move.list`
row). Neither the last of these nor a store that cannot be read
ends a grant at renewal; they only delay it. The
other providers let the
sign-in through when the store cannot be read, and leave suspension to the checks
on each request.

Removing an allowed address also revokes the allowlist grants of the Principal
whose approval for that address waits to be used.

Agent accounts and chats are filed under the first subject a Principal signed in
with. The agent host looks that up, so they stay in place after any number of
moves. While the access store cannot be read, it answers people who signed in
with `service_unavailable`, at every login, rather than show them somebody new.

## Owner recovery

Situations and what to do:

- **The owner's IdP account changes or is lost.** The owner Principal is bound
  to issuer plus subject, not email. Link the replacement account with
  [owner identity link](#owner-identity-link) (Google only; with another login,
  use [labby auth identity move](../runtime/OAUTH.md): skip the owner, then name
  the owner with the new address). Because consume requires the
  configured admin email, set `LABBY_AUTH_ADMIN_EMAIL` to the replacement
  account's verified email first (and restart) if it differs.
- **`LABBY_AUTH_ADMIN_EMAIL` was changed after bootstrap.** Changing it moves
  the configured-admin scopes to the new email's browser session, but it does
  not move durable ownership, and bootstrap is refused because an owner exists.
  The new identity is `unprovisioned` until it is linked (above) or onboarded.
- **The access store is damaged.** Restore `access.db` from a WAL-consistent
  backup ([MIGRATION.md](../access-control/MIGRATION.md#backup-and-restore),
  [disaster recovery](../runtime/DISASTER_RECOVERY.md)).
- **The owner's Team membership was suspended.** The catalog has no
  reactivate-member action. `access.team.member.role.set` changes only the role
  and leaves suspension in place; `.add` rejects an existing membership row.
  Use an explicitly reviewed access-store recovery workflow. Do not assume
  another platform administrator can reactivate it through these actions.

Do not delete `access.db` to "reset" access. The runtime then reports setup
required and projects only transport authority, and every Team, membership,
invitation, platform-admin grant, and product credential is lost.

Labby notices when `access.db` is gone from an installation that had accounts:
it logs one warning at startup, and `/ready` answers `degraded` with
`access_setup_pending` until the store is back. Stop Labby and restore the file
as above, or set up the owner again. The `first-use/` directory beside
`access.db`, even when empty, records that there were accounts, so an
installation that is to go on without them needs that directory removed too. An
installation that never set up access stays `ready`.

For a suspected privilege exposure, see the
[privilege-exposure runbook](../runtime/PRIVILEGE_EXPOSURE_RUNBOOK.md).

## The default Project

Owner bootstrap creates one Project, `bootstrap-default`. It is the scope that
memberships, product credentials, Project Loadouts, Project-bound protected
routes, and the Artifact and Skill Library use to decide access. There is
nothing to manage: Labby has no service or page for creating, renaming, or
archiving Projects.

- `access.project.effective.list` returns the caller's Project roles.
- `access.team_project.assign` gives a Team a role on an existing Project.

A store written by an earlier release can hold more Projects. Their rows,
memberships, and assignments are kept and enforced exactly as before, and an
archived Project stays archived. Archive any Project whose access should end
before upgrading, because this release has no action for it.

## Automatic Viewer membership

An explicit host-owned policy can admit verified browser identities as Viewers of an existing project:

```toml
[auth]
viewer_email_domains = ["example.com"]
viewer_project_id = "existing-project-id"
```

The policy is disabled by default and currently supports Google browser sign-in only. Enabling it with another provider is a configuration error. `LABBY_AUTH_VIEWER_EMAIL_DOMAINS` overrides the domain list; the project remains selected by the host configuration, never by a browser request. This policy is separate from the legacy login/admin allowlist.

After a qualifying verified sign-in, the first authenticated `/v1` request provisions membership using the provider-bound issuer and subject. An unprovisioned session otherwise calls only `/auth/session`, so the web UI's no-access screen issues one read-only `GET /v1/catalog` and then reloads the session; the server alone decides admission. Email verification must come from the trusted identity provider. Domains match exactly and case-insensitively; subdomains and suffix lookalikes do not qualify. Session email text alone is not evidence of verified domain ownership.

New memberships receive Viewer, not Member or Admin. Existing active roles remain unchanged. Repeat or concurrent admission is idempotent. Disabled or suspended memberships, principals, projects, organizations, and revoked identity links are never reactivated by this policy.

Viewers may discover, read, and publish Team Library artifacts, but Viewer membership does not grant administrative or execution permissions. A domain-only browser session receives read scope; artifact publishing separately checks the project-level publish permission. Static bearer and project-credential requests do not create domain memberships.

The project must already exist and be active. Admission does not bootstrap an organization, create a project, consume owner-link approval, or manufacture an identity for an email address before sign-in.

## Background Code Mode runs

A `codemode` run returned to a Tasks-capable client as an MCP Task keeps the
authority it was admitted with. Labby re-checks the route's Team credential
binding and the project transport binding at promotion, and refuses the
handle (cancelling the run) if either has lapsed. After promotion, upstream
calls made by that run are not re-authorized individually: a credential
revoked mid-run stops new requests at once but not the run already in flight,
which is bounded by `code_mode.timeout_ms` (180 s by default). Cancel the task
with `tasks/cancel`, or set `code_mode.task_promotion = false`, to avoid this
window.

## Related docs

- [Access-control specification](../access-control/SPEC.md)
- [Multi-user authority contract](../access-control/MULTI_USER_AUTHORITY.md)
- [Access-control data model](../access-control/DATA_MODEL.md)
- [Access-control architecture](../access-control/ARCHITECTURE.md)
- [OAuth runtime](../runtime/OAUTH.md)
- [Local access bootstrap](../guides/LOCAL_ACCESS_BOOTSTRAP.md)
- [Privilege-exposure runbook](../runtime/PRIVILEGE_EXPOSURE_RUNBOOK.md)
- [Setup service](./SETUP.md)
- [Doctor service](./DOCTOR.md)
