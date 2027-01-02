---
title: "Decide who may use your Labby"
created: "2026-08-23"
updated: "2027-01-02"
---

# Decide who may use your Labby

This page is for the person who runs a Labby that several people use. It shows how to let someone in, what each role may do, how the first owner is created, and how to get back in when something is lost.

Two things are decided separately:

- **Who can sign in.** Your settings decide that: `LABBY_AUTH_ADMIN_EMAIL`, the list of allowed users, and allowed domains.
- **What a person may do.** Their Team, their Project and whether they are an admin decide that. Labby keeps this in the access store, `$LABBY_HOME/access.db` (schema v9, see [what is in it](../access-control/DATA_MODEL.md)).

A browser session gets full admin access (`lab:admin`) when its email is in `LABBY_AUTH_ADMIN_EMAIL`, which holds one address or several with commas. Everyone else becomes an admin only through `access.platform_admin.grant`. See [what a browser session may do](../runtime/OAUTH.md#browser-session-scopes-and-domain-admission).

## Let someone in

1. **Add their email.** Go to **Settings → Authentication → Allowed users** and choose a role:

   | Role | What they get |
   | --- | --- |
   | **Member** | Member of the first Team and of the default Project |
   | **Admin** | Admin of both, and of the whole Labby |

   Only people in `LABBY_AUTH_ADMIN_EMAIL` can see or change this list. Being made an admin later isn't enough.
2. **They sign in.** Labby compares the email that their provider has confirmed with the list, and creates their account with its Team and Project.
3. **Change it later** with the actions below: `access.team.member.role.set`, `access.platform_admin.grant` and `.revoke`, `access.team.member.remove`.
4. **To remove them, delete the entry.** That ends their sign-ins, their place in the first Team and the default Project, and their admin access. Their account stays in the history.

**A member doesn't get all your servers.** A server that uses your own access, like a command on this computer or a saved token, is for admins only, until you share it or add it to an address or a loadout for their Team. See [who may use a server](./UPSTREAM.md#who-may-use-an-upstream).

Good to know before you change something:

- **Adding a removed email again doesn't bring the person back.** Their place in the first Team is marked as ended. `access.team.member.add` refuses someone who was there before, `.role.set` refuses someone who was removed, and `access.platform_admin.grant` alone doesn't give back a Team or Project. You then need a planned repair of the access store.
- **To move someone to another Team, add them there first.** If you remove or suspend someone's last Team, and they were in the first Team, they also lose the default Project. Adding them to a Team later doesn't bring that back. Give the new Team a role with `access.team_project.assign`.
- Being an admin of Labby is separate. It ends only with `access.platform_admin.revoke`, or when you delete the entry in step 4.
- The list never changes someone who already has an account, for example because their domain was allowed earlier. Use the actions in step 3.
- Deleting an entry never takes ownership of a Team away.

**For programs:** `POST /v1/auth/allowed-emails` with `{"email": "...", "role": "member" | "admin"}`, where `role` is `member` if you leave it out, and `DELETE /v1/auth/allowed-emails/:email`. Other roles give `validation_failed`, and callers who may not change the list get `forbidden`. If the access store can't be used, removing fails with `service_unavailable` and the entry stays, so try again.

You can also choose another Team for new people who sign in through your MCP Team login. They become members of that Team only, without the default Project. See [the settings for it](../runtime/CONFIG.md#inbound-oauth-configuration).

### When someone sees "No access yet"

They are signed in, but Labby doesn't know them.

- **Labby is set up:** their email isn't on the list. Add it with a role. This also happens when only their domain is allowed (`LABBY_AUTH_ALLOWED_EMAIL_DOMAINS`), or for a moment when the access store is busy.
- **The owner hasn't finished the setup:** only people in `LABBY_AUTH_ADMIN_EMAIL` can go on. The page names the setting, and not the addresses in it. To let someone else finish, change it, restart Labby and load the page again. If people sign in only with a token, run `labby doctor` on the server. Then finish a setup that was begun there, or run `labby setup --role server`, and restart Labby.
- **You are an admin and see it too:** either a [setup on the computer itself](../guides/LOCAL_ACCESS_BOOTSTRAP.md) was begun and not finished, or the access store couldn't be opened when Labby started. Run `labby doctor`, fix what it says and restart Labby. In the second case, people who had access see the page too. With an OpenID Connect sign-in, nobody new can sign in until the store is back.

A store that is locked, damaged, readable by others, read-only or from a newer Labby gives an error, and not this page.

### Someone with two accounts

Labby knows a person by the account at their provider. A work account and a private one are two people to it. Each has to be let in, and they can't be joined. Only [adding a sign-in for the owner](#add-another-sign-in-for-the-owner) and [moving to another login](#move-everyone-to-another-login) connect a new account to someone who is already there.

## Teams, admins and keys

These are the actions of the `access` service. Use them in the web page's command palette, with the `access` MCP tool, or with `POST /v1/access/admin`. There is no command for them. The [action list](../generated/action-catalog.md) has all 19 with their exact fields.

| For | Actions | What you need |
| --- | --- | --- |
| The whole Labby | `access.platform_admin.grant`, `access.platform_admin.revoke`, `access.team.create` | `platform.manage`, and `lab:admin` |
| People in a Team | `access.team.member.add`, `.remove`, `.role.set`, `.suspend`; `access.team.suspend`, `access.team.activate`; `access.team_invitation.create` | `membership.manage` |
| Accepting an invitation | `access.team_invitation.accept` | `scope.operate` |
| What a Team can use | `access.team_project.assign`, `access.gateway_credential.bind`, `access.gateway_credential.revoke` | `scope.manage` |
| Who am I? | `access.whoami` | Nothing |
| Looking | `access.team.list`, `access.project.effective.list`, `access.gateway_credential.list` | You see what is yours, or need `scope.read` |

```http
POST /v1/access/admin
Content-Type: application/json
X-CSRF-Token: <browser-session token>

{"action": "access.team.member.add",
 "params": {"team_id": "<team>", "principal_id": "<principal>", "role": "member"}}
```

Over MCP, send the same body to the `access` tool, such as `{"action": "access.team.list", "params": {}}`.

- From a browser, send `X-CSRF-Token`, except for `help`, `schema`, `access.whoami`, `access.team.list` and `access.project.effective.list`.
- You always act as yourself. `principal_id` and `team_id` say whom you mean, and never who you are.
- The roles in a Team are `owner`, `admin` and `member`. They give nothing in a Project until `access.team_project.assign` gives the Team a role there.
- **It is safe to send a change twice.** If it is already so, nothing happens and nothing is recorded. This holds for suspending and activating a Team, and for `.role.set`, `.suspend` and `.remove` of a member.
- **Suspending a Team also stops its own owners and admins.** Only an admin of Labby can then activate it. In the same way, if you remove, suspend or demote yourself, doing it a second time gives `forbidden`.

`access.whoami` has the same form for every sign-in:

```json
{"account_id": "<principal>", "email": "person@example.com"}
```

`account_id` is the account in Labby. It stays when the person moves to another login. `email` is the confirmed address, or `null` if there is none, as with the token. Labby keeps no names of people.

### When an action fails

| Error | What it means |
| --- | --- |
| `forbidden` | You may not do this, or there is no such thing. Labby doesn't say which |
| `invalid_param` | Something you sent isn't right |
| `not_found` | This Team has no key for that server. You only learn that if you may see the Team |
| `conflict` | The ID is taken, you would remove or demote the last owner of a Team, the Project already has another loadout, or a setup was begun with other data |
| `access_setup_required` | The access store isn't there, is empty or comes from an older Labby. The message says what to do: set up the owner, finish a setup, or run `labby state access migrate` |
| `service_unavailable` | The access store is locked, busy, read-only, damaged, readable by others, or from a newer Labby |

## Owner bootstrap

Creating the first owner happens once. It makes the organization, the owner's account, the default Project and a record of it. There are two ways, and both work only while there are no accounts yet.

**In the browser.** If you set up a sign-in with OAuth, the web page offers it to the admin after the first sign-in. That page sends this:

```http
POST /v1/access/bootstrap-owner
Content-Type: application/json
X-CSRF-Token: <browser-session token>

{
  "organization_name": "Local",
  "project_name": "Default"
}
```

It works only if all of this is true: OAuth for browsers is set up, the session's cookie and `X-CSRF-Token` are right, the session has `lab:admin`, and its confirmed email is in `LABBY_AUTH_ADMIN_EMAIL`. A token, an app over MCP, a command, or just being on the same computer isn't enough. The account is the one at the provider, and nothing in the request can change that.

| Answer | What it means |
| --- | --- |
| `201 {"status":"created"}` | The owner is created |
| `200 {"status":"already_applied"}` | You have already done exactly this |
| `401` | No session, or it has ended |
| `403` | You aren't the admin in the settings |
| `404` | OAuth for browsers isn't set up |
| `409` | It doesn't fit what is there |
| `422` | The CSRF token or the data isn't right. A name has 1 to 128 bytes and no control characters |
| `503` | The access store can't be used right now |

The page shows this only if `GET /auth/session` says `owner_bootstrap_available: true`. The answers hold no IDs and aren't cached.

**On the computer itself.** `labby auth bootstrap` creates the owner with a proof that works once, and gives you a key. See [Get in when you have no account yet](../guides/LOCAL_ACCESS_BOOTSTRAP.md).

If people sign in only with a token, `labby setup` for a server creates an owner for that token if there is none. It never replaces one. Doctor only looks.

**A store from an older Labby** isn't changed by this. Move it with `labby state access migrate`, while Labby is stopped. See [Move the access store](../access-control/MIGRATION.md).

## Add another sign-in for the owner

This gives the owner a second Google account to sign in with:

1. Stop Labby. Approve the account with `labby auth owner link --approval-file <file>`. The file is JSON, readable only by you, and names the new account's fingerprint, this Labby, the owner, and a Project, loadout and address that exist.
2. Start Labby. In a browser session of the new account, call `POST /v1/access/owner-link/consume` with its CSRF token.

It has to be a Google session with `lab:admin`, whose confirmed email is the one in `LABBY_AUTH_ADMIN_EMAIL`. Both steps are recorded.

## Move everyone to another login

When you [change to another login](../runtime/OAUTH.md#changing-the-login), for example from Google to your own, `labby auth identity move` lets people keep their accounts. It works only while Labby is stopped, and not over the web or MCP.

- **You approve each person** with the address they will have there. An approval lasts 30 days and is for one login only.
- **They sign in once** with that address. From then on, the new account is theirs, and the address no longer matters.
- **You can skip someone.** That takes back an earlier approval, and the sign-in it may have led to. The same happens when you give a person another address.
- Without an approval, or with an old one, a stranger is refused. Someone who already has another account here keeps that, and the log warns you. There is one exception: an account that Labby made by itself (`team-member-…`) gives way if its person loses nothing by it, or if you skipped it.
- Someone who was locked out stays locked out.
- If you remove an allowed address, what it gave to the person who was approved for it goes too.
- People's agents and chats stay where they are after any number of moves.

With an [OpenID Connect login](../runtime/OAUTH.md#openid-connect-login), Labby checks the access store at each sign-in and renewal. It refuses:

- someone whose account or sign-in is turned off
- someone with no active Team left, or no active Project if they never had a Team. An admin of Labby needs neither
- an account that belongs to another login
- an unknown person with the address of someone who is refused, unless you skipped that one
- unknown people, as long as someone who was refused at the earlier login is in none of your confirmed runs
- everyone, while the store can't be read

The last two only delay a renewal, and don't end a sign-in. With other providers, people can sign in while the store can't be read, and each request is checked. While it can't be read, chats answer `service_unavailable`, and don't show you an empty list.

For the record, these entries belong to it: `access.identity_move.prepare` (you approved or skipped), `.consume` (they signed in), `.list` (no address was known) and `access.sign_in.address` (a fingerprint of the address someone used).

## Owner recovery

- **The owner's account at the provider changed or is lost.** Labby knows the owner by that account, and not by email. Set `LABBY_AUTH_ADMIN_EMAIL` to the new confirmed email if it differs, restart, and [add the new account](#add-another-sign-in-for-the-owner). That is for Google. With another login, use [`labby auth identity move`](../runtime/OAUTH.md): skip the owner, and then name the owner with the new address.
- **You changed `LABBY_AUTH_ADMIN_EMAIL`.** The new person gets admin access in the browser, but doesn't become the owner, and can't be made one this way because there is one. Add their account as above, or let them in like anyone else.
- **The access store is damaged.** Restore `access.db` from a [backup made the right way](../access-control/MIGRATION.md#backup-and-restore). See also [Get your data back](../runtime/DISASTER_RECOVERY.md).
- **The owner was suspended in their Team.** No action can undo that: `.role.set` changes only the role, and `.add` refuses someone who was there before. Another admin can't do it either. You need a planned repair of the access store.

**Don't delete `access.db` to start over.** You would lose every Team, member, invitation, admin and key.

If the file goes missing, Labby notices: the log warns at the start, and `/ready` says `degraded` with `access_setup_pending`. Stop Labby and restore the file, or set up the owner again. Labby knows that there were accounts from the folder `first-use/` beside it, even if it is empty. If you really want to go on without accounts, remove that folder too. A Labby that never had accounts stays `ready`.

If you think that someone misused admin access, see [What to do when admin access leaked](../runtime/PRIVILEGE_EXPOSURE_RUNBOOK.md).

## The default Project

There is one Project, `bootstrap-default`. Labby uses it to decide who may use keys, loadouts, addresses and the library. You have nothing to manage there: no page or action creates, renames or archives Projects.

- `access.project.effective.list` shows your roles.
- `access.team_project.assign` gives a Team a role.

A store from an older Labby can have more. They go on working as before, and an archived one stays archived. If you want to end one, archive it before you update, because this version can't.

## Automatic Viewer membership

You can let everyone with an email at your company look at a Project:

```toml
[auth]
viewer_email_domains = ["example.com"]
viewer_project_id = "existing-project-id"
```

This is off by default, and works only with Google's sign-in. With another provider it is an error. `LABBY_AUTH_VIEWER_EMAIL_DOMAINS` replaces the list of domains. The Project has to exist and be active, and only your settings can choose it.

- The domain has to match exactly. Upper and lower case don't matter, and subdomains don't count. Google has to have confirmed the email.
- New people become Viewers. They can find, read and publish things in the Team's library, and can't run or manage anything.
- Someone who already has a role keeps it. Someone who was turned off stays off.
- Labby adds them at their first request after the sign-in. That is why the "No access yet" page asks once and then loads again. Tokens and keys don't add anyone.

## How it works inside

This part is for people who work on Labby.

**Adding someone from the list.** At the first `GET /auth/session`, `provision_allowlisted` (`crates/labby-access/src/team_provision.rs`) creates the account, Team, Project and admin role in one step, recorded as `access.allowlist.provision`. It uses only the email that the provider confirmed. It reads the list again just before it writes, and waits up to two seconds for another writer. Emails are trimmed and made lowercase in one place (`labby_auth::util::normalize_email`), and roles are checked by the code (`labby_auth::AllowedUserRole`) and by the database. `is_configured_admin` in `/auth/session` is what allows changing the list, and `is_admin` isn't.

**Removing an entry** happens in this order: end the Team, Project and admin role (`access.allowlist.revoke`), delete the entry, then end sessions and renewals. Nobody else can write until the entry is gone, so a sign-in at the same moment can't bring the person back. Losing the last Team gives an entry of its own, with the reason `no_active_team`.

**Running scripts.** A `codemode` run that goes on in the background as an MCP Task keeps the rights it started with. Labby checks the Team's key and the Project once more when it becomes a task, and stops it if they are gone. After that, a key you take back stops new requests, and not this run. It ends after `code_mode.timeout_ms` at the latest, 180 seconds by default. To close that gap, stop the task with `tasks/cancel`, or set `code_mode.task_promotion = false`.

**Version of the store.** Every new version means that people have to move their data while Labby is stopped. So it goes up only when something that ships needs the new tables. Version 8 added tables for planned tasks and container images, and both services are gone. Their tables stay, unused, until another change needs a new version. Version 9 added what Labby knows about artifacts that were handed out locally.

**Errors** are made in `crates/labby/src/dispatch/access_errors.rs`, and the owner's link in `crates/labby/src/api/services/owner_link.rs`.

## Read more

- [The exact rules](../access-control/SPEC.md) and [who may do what for whom](../access-control/MULTI_USER_AUTHORITY.md)
- [What is in the access store](../access-control/DATA_MODEL.md) and [how it is built](../access-control/ARCHITECTURE.md)
- [Sign-in with OAuth](../runtime/OAUTH.md)
- [Get in when you have no account yet](../guides/LOCAL_ACCESS_BOOTSTRAP.md)
- [Set up Labby](./SETUP.md) and [check it with doctor](./DOCTOR.md)
