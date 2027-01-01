//! Moving people to another login without losing their accounts.
//!
//! A person is known by the issuer and subject of the login that vouched for
//! them, so the same person arrives from a new login as a stranger. The operator
//! approves, offline, that whoever proves an address at the new login owns the
//! account that address had at the old one. The first matching sign-in uses the
//! approval up and gets a link to that account, before anything is created.
//!
//! Approvals and their use are immutable audit events, like owner links
//! ([`super::owner_link`]). They name an address only by its fingerprint.
use std::collections::{BTreeMap, BTreeSet};

use labby_auth::types::KnownInboundIdentity;
use labby_auth::util::normalize_email;
use labby_auth::{PrincipalLink, VerifiedIdentity};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::error::{AccessStoreError, AccessStoreResult};
use super::store::{AccessStore, map_sqlite_error};
use super::team_provision::{ADMITTED_LINK, ADMITTED_PRINCIPAL};

const APPROVE: &str = "access.identity_move.prepare";
const USE: &str = "access.identity_move.consume";
/// The operator was told that an account has no address and went on.
const LISTED: &str = "access.identity_move.list";
const OPERATOR: &str = "explicit_operator_approval";

/// How the ids of the links that a move makes start.
const MOVED_LINK: &str = "identity-move:";

/// The address somebody signed in with, so that they are known by it if they
/// are suspended and come back with another sign-in.
const ADDRESS: &str = "access.sign_in.address";

/// How long people have to sign in at the new login. Later sign-ins are refused
/// until the operator approves again: the address may have changed hands.
const APPROVAL_TTL_SECS: i64 = 30 * 24 * 60 * 60;

#[derive(Clone)]
pub(crate) struct MoveRequest {
    pub to_issuer: String,
    /// People the old login vouched for.
    pub known: Vec<KnownInboundIdentity>,
    /// People the new login has already vouched for.
    pub arrived: Vec<KnownInboundIdentity>,
    /// Principals whose address the operator gives, instead of the known one.
    pub named: Vec<(String, String)>,
    /// Principals to leave behind; the person starts with a new account.
    pub skipped: Vec<String>,
}

impl MoveRequest {
    /// Whether the operator decides about this principal here and now.
    fn overrides(&self, principal: &str) -> bool {
        self.skipped.iter().any(|skipped| skipped == principal)
            || self.named.iter().any(|(named, _)| named == principal)
    }
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub(crate) struct PlannedMove {
    pub principal_id: String,
    pub email: String,
    /// A blocked account moves as well, so it stays blocked.
    pub blocked: bool,
    /// When the old login last vouched for the address; none when the operator
    /// gave it.
    pub verified_at: Option<i64>,
}

/// What a move will do. Nothing is written while `is_blocked`.
#[derive(Debug, Default, Eq, PartialEq, Serialize)]
pub(crate) struct MovePlan {
    pub moves: Vec<PlannedMove>,
    /// Accounts for which an earlier run already approved this.
    pub approved_earlier: Vec<String>,
    /// Accounts whose earlier sign-in at the new login was somebody else's.
    /// That person loses the account and is signed out.
    pub taken_back: Vec<String>,
    /// Accounts without a known address. Their people would start again.
    pub without_address: Vec<String>,
    /// The same for people who are suspended or removed. They would come back
    /// with a new account, so the operator has to name or skip them.
    pub blocked_without_address: Vec<String>,
    /// Addresses known to the old login that have no account to move.
    pub without_account: Vec<String>,
    /// Addresses that more than one person claims, with their accounts. A
    /// person without an account is not listed, so there can be just one.
    pub conflicts: BTreeMap<String, Vec<String>>,
    /// Principals the operator named that have no sign-in to move.
    pub unknown_principals: Vec<String>,
    /// Subjects at the new login whose sign-ins must end for this to count.
    #[serde(skip)]
    pub signed_out: Vec<String>,
}

impl MovePlan {
    pub(crate) fn is_blocked(&self) -> bool {
        !self.conflicts.is_empty()
            || !self.unknown_principals.is_empty()
            || !self.blocked_without_address.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MoveOutcome {
    /// Nobody approved a move for this address.
    NotExpected,
    Linked,
    AlreadyLinked,
    /// The person already uses another account at this login, which stays
    /// theirs; the approved one is left alone.
    KeptOwnAccount,
    Refused(MoveRefusal),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum MoveRefusal {
    #[error("the approval to move this account has expired; ask the operator to approve it again")]
    Expired,
    #[error("another sign-in with this address already took over the account; ask the operator")]
    AlreadyUsed,
    #[error("this account is suspended or was removed; ask the operator")]
    Blocked,
    #[error("new accounts are not open yet; ask the operator")]
    Undecided,
    #[error("the account could not be moved right now; try signing in again")]
    Busy,
    #[error("this sign-in cannot be told apart from another person's; ask the operator")]
    SubjectTaken,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    /// Orders approvals: a later run replaces what an earlier one said about
    /// the same source link and login.
    run: i64,
    source_link_id: String,
    to_issuer: String,
    expires_at: i64,
    /// Fingerprint of the approved address without its tag.
    mailbox: Option<String>,
}

/// Whether link `l` of principal `p` is of no use to its person: it or the
/// account is not active, or every membership ended. Somebody who was ever in a
/// Team is judged by Teams, because that is where people are suspended.
const BLOCKED: &str = "(l.status<>'active' OR p.status<>'active' OR (
    NOT EXISTS(SELECT 1 FROM platform_administrators a
      WHERE a.principal_id=p.principal_id AND a.status='active')
    AND CASE WHEN EXISTS(SELECT 1 FROM team_memberships m WHERE m.principal_id=p.principal_id)
      THEN NOT EXISTS(SELECT 1 FROM team_memberships m
        WHERE m.principal_id=p.principal_id AND m.status='active')
      ELSE EXISTS(SELECT 1 FROM project_memberships m WHERE m.principal_id=p.principal_id)
        AND NOT EXISTS(SELECT 1 FROM project_memberships m
          WHERE m.principal_id=p.principal_id AND m.status='active')
      END))";

/// Holds for approval `a` until a later run says something else about the same
/// source link at the same login. The table has no index but its key, so every
/// query here also says how the ids of the events it wants start.
const LATEST: &str = "NOT EXISTS (SELECT 1 FROM access_audit b
    WHERE b.event_id GLOB 'identity-move-prepare:*' AND b.action=?1
    AND b.metadata_json->>'$.source_link_id'=a.metadata_json->>'$.source_link_id'
    AND b.metadata_json->>'$.to_issuer'=a.metadata_json->>'$.to_issuer'
    AND b.metadata_json->>'$.run'>a.metadata_json->>'$.run')";

/// Whether the operator left link `l` behind for the login it is a link of.
fn given_up() -> String {
    format!(
        "EXISTS(SELECT 1 FROM access_audit a
         WHERE a.event_id GLOB 'identity-move-prepare:*' AND a.action=?1 AND a.decision='deny'
           AND a.metadata_json->>'$.source_link_id'=l.link_id
           AND a.actor_principal_id=l.principal_id
           AND a.metadata_json->>'$.to_issuer'=l.issuer AND {LATEST})"
    )
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Use {
    run: i64,
    source_link_id: String,
    link_id: String,
    /// The person's first link, through every move since.
    first_link_id: String,
}

struct SourceLink {
    link_id: String,
    principal_id: String,
    organization_id: String,
    issuer: String,
    subject: String,
    active: bool,
    blocked: bool,
    updated_at: i64,
}

fn person_fingerprint(issuer: &str, email: &str) -> String {
    let issuer = issuer.trim_end_matches('/');
    let email = normalize_email(email);
    hex::encode(Sha256::digest(
        format!("labby.identity-move.person.v1\0{issuer}\0{email}").as_bytes(),
    ))
}

/// `name+tag@domain` reaches the mailbox of `name@domain`.
fn mailbox_fingerprint(issuer: &str, email: &str) -> String {
    let bare = email.split_once('@').and_then(|(name, domain)| {
        let (bare, _) = name.split_once('+')?;
        (!bare.trim().is_empty()).then(|| format!("{bare}@{domain}"))
    });
    person_fingerprint(issuer, bare.as_deref().unwrap_or(email))
}

impl AccessStore {
    /// Offline operator entry point; never expose it through HTTP or MCP.
    /// With `apply` unset the same work is done and then rolled back.
    pub(crate) async fn approve_identity_moves(
        &self,
        request: MoveRequest,
        apply: bool,
    ) -> AccessStoreResult<MovePlan> {
        self.with_connection(move |connection| approve(connection, &request, apply))
            .await
    }

    /// Give a person who proved `email` at the new login the account approved
    /// for them.
    pub(crate) async fn use_identity_move(
        &self,
        identity: VerifiedIdentity,
        email: String,
    ) -> AccessStoreResult<MoveOutcome> {
        self.with_connection(move |connection| use_approval(connection, &identity, &email))
            .await
    }

    /// Whether an account still waits for whoever proves `email` at this login;
    /// none if nobody approved a move for the address.
    pub(crate) async fn identity_move_waits(
        &self,
        identity: VerifiedIdentity,
        email: String,
    ) -> AccessStoreResult<Option<bool>> {
        self.with_connection(move |connection| match identity.principal_link() {
            PrincipalLink::External { issuer, .. } => is_waiting(connection, issuer, &email),
            PrincipalLink::LocalCredential { .. } => Ok(None),
        })
        .await
    }

    /// Why this person must not sign in, whoever admitted them.
    pub(crate) async fn sign_in_refusal(
        &self,
        identity: VerifiedIdentity,
        email: String,
    ) -> AccessStoreResult<Option<MoveRefusal>> {
        self.with_connection(move |connection| sign_in_refusal(connection, &identity, &email))
            .await
    }

    /// The subject a moved person signed in with first. What Labby filed under
    /// that subject alone stays theirs.
    pub(crate) async fn first_subject(
        &self,
        identity: VerifiedIdentity,
    ) -> AccessStoreResult<Option<String>> {
        self.with_connection(move |connection| first_subject(connection, &identity))
            .await
    }
}

/// The links people could move from, or with `at_issuer` the ones they already
/// have there.
fn person_links(
    connection: &Connection,
    to_issuer: &str,
    at_issuer: bool,
) -> AccessStoreResult<Vec<SourceLink>> {
    links_where(
        connection,
        "(l.issuer=?1)=?2",
        params![to_issuer, at_issuer],
    )
}

/// The sign-ins of people for which `condition` holds.
fn links_where(
    connection: &Connection,
    condition: &str,
    params: impl rusqlite::Params,
) -> AccessStoreResult<Vec<SourceLink>> {
    let mut statement = connection
        .prepare(&format!(
            "SELECT l.link_id,l.principal_id,p.organization_id,l.issuer,l.subject,
                    l.status='active' AND p.status='active',{BLOCKED},l.updated_at
             FROM principal_links l JOIN principals p ON p.principal_id=l.principal_id
             WHERE l.link_kind='external' AND p.kind='user' AND {condition}
             ORDER BY l.principal_id,l.link_id"
        ))
        .map_err(map_sqlite_error)?;
    statement
        .query_map(params, |row| {
            Ok(SourceLink {
                link_id: row.get(0)?,
                principal_id: row.get(1)?,
                organization_id: row.get(2)?,
                issuer: row.get(3)?,
                subject: row.get(4)?,
                active: row.get(5)?,
                blocked: row.get(6)?,
                updated_at: row.get(7)?,
            })
        })
        .map_err(map_sqlite_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(map_sqlite_error)
}

fn approve(
    connection: &mut Connection,
    request: &MoveRequest,
    apply: bool,
) -> AccessStoreResult<MovePlan> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(map_sqlite_error)?;
    let mut plan = MovePlan::default();
    // Suspended people that this run leaves behind keep their sign-in here,
    // because that is what refuses them.
    let kept: BTreeSet<_> = person_links(&transaction, &request.to_issuer, true)?
        .into_iter()
        .filter(|link| link.blocked && request.skipped.contains(&link.principal_id))
        .map(|link| link.principal_id)
        .collect();
    // First, so that everything below sees the accounts as they should be.
    take_back(&transaction, request, &kept, &mut plan)?;
    let (request, moved) = &still_to_decide(&transaction, request, &mut plan)?;
    let links = person_links(&transaction, &request.to_issuer, false)?;
    // Accounts of the new login that the operator gives up for older ones.
    let mut given_up = person_links(&transaction, &request.to_issuer, true)?;
    given_up.retain(|link| {
        request.skipped.contains(&link.principal_id)
            && (kept.contains(&link.principal_id)
                || latest_link(&links, &link.principal_id).is_none())
    });
    let settled = settled_principals(&transaction, &request.to_issuer)?;
    let decided = decided_principals(&transaction, &request.to_issuer)?;
    let is_settled =
        |principal: &str| settled.contains(principal) || decided.contains_key(principal);
    let chosen = choose_links(
        &transaction,
        request,
        &links,
        &given_up,
        &mut plan,
        &is_settled,
    )?;
    plan.approved_earlier.extend(
        decided
            .iter()
            .filter(|(principal, allowed)| {
                **allowed && !settled.contains(*principal) && !request.overrides(principal)
            })
            .map(|(principal, _)| principal.clone()),
    );
    let undecided = undecided_principals(&transaction, &request.to_issuer)?;
    let principals: BTreeSet<_> = links.iter().map(|link| &link.principal_id).collect();
    for principal in principals {
        let accounted_for = request.overrides(principal)
            || is_settled(principal)
            || chosen
                .values()
                .any(|(link, _)| link.principal_id == *principal)
            || plan
                .conflicts
                .values()
                .any(|claims| claims.contains(principal));
        if accounted_for {
            continue;
        }
        if undecided.contains(principal) {
            plan.blocked_without_address.push(principal.clone());
        } else {
            plan.without_address.push(principal.clone());
        }
    }
    plan.moves = chosen
        .iter()
        .map(|(email, (link, verified_at))| PlannedMove {
            principal_id: link.principal_id.clone(),
            email: email.clone(),
            blocked: link.blocked,
            verified_at: *verified_at,
        })
        .collect();
    if !apply || plan.is_blocked() {
        return Ok(plan);
    }
    let superseded = superseded_links(&transaction, &request.to_issuer, moved)?;
    let run = next_revision(&transaction)?;
    for (index, (email, (link, _))) in chosen.iter().enumerate() {
        let fingerprint = person_fingerprint(&request.to_issuer, email);
        let approval = Approval {
            mailbox: Some(mailbox_fingerprint(&request.to_issuer, email)),
            ..approval(&transaction, run, link, &request.to_issuer)?
        };
        record_approval(&transaction, index, link, "allow", &fingerprint, &approval)?;
    }
    let skipped = links.iter().filter(|link| {
        // Everything an earlier run said about this account, whichever of its
        // links it was about, unless this run approves that link again.
        superseded.contains(&link.link_id)
            || request.overrides(&link.principal_id)
                && !chosen
                    .values()
                    .any(|(moved, _)| moved.link_id == link.link_id)
    });
    for (index, link) in skipped.chain(&given_up).enumerate() {
        let fingerprint = hex::encode(Sha256::digest(&link.link_id));
        let approval = approval(&transaction, run, link, &request.to_issuer)?;
        let index = chosen.len() + index;
        record_approval(&transaction, index, link, "deny", &fingerprint, &approval)?;
    }
    let without_address = links
        .iter()
        .filter(|link| plan.without_address.contains(&link.principal_id));
    for (index, link) in without_address.enumerate() {
        let approval = approval(&transaction, run, link, &request.to_issuer)?;
        record(
            &transaction,
            &format!("identity-move-list:{run}:{index}"),
            LISTED,
            link,
            "deny",
            OPERATOR,
            &hex::encode(Sha256::digest(&link.link_id)),
            &approval,
        )?;
    }
    transaction.commit().map_err(map_sqlite_error)?;
    Ok(plan)
}

/// `request` without the moves that already happened, and the link each of those
/// people moved from. The same address approved again would let a second sign-in
/// have the account.
fn still_to_decide(
    transaction: &Transaction<'_>,
    request: &MoveRequest,
    plan: &mut MovePlan,
) -> AccessStoreResult<(MoveRequest, BTreeMap<String, String>)> {
    let mut remaining = request.clone();
    let mut moved = BTreeMap::new();
    remaining.named.clear();
    for (principal, email) in &request.named {
        let fingerprint = person_fingerprint(&request.to_issuer, email);
        let source: Option<String> = transaction
            .query_row(
                "SELECT a.metadata_json->>'$.source_link_id' FROM access_audit a
                 JOIN principal_links l ON l.link_id=a.metadata_json->>'$.link_id'
                 WHERE a.event_id GLOB 'identity-move-consume:*' AND a.action=?1
                   AND a.target_fingerprint=?2 AND a.actor_principal_id=?3
                   AND l.principal_id=?3 AND l.issuer=?4
                 ORDER BY a.metadata_json->>'$.run' DESC LIMIT 1",
                [USE, &fingerprint, principal, &request.to_issuer],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        if let Some(source) = source {
            plan.approved_earlier.push(principal.clone());
            moved.insert(principal.clone(), source);
        } else {
            remaining.named.push((principal.clone(), email.clone()));
        }
    }
    Ok((remaining, moved))
}

/// Links from which somebody else could still get the account of a person who
/// already moved: the operator named the address they came with, so an approval
/// for another address of theirs no longer counts.
fn superseded_links(
    transaction: &Transaction<'_>,
    issuer: &str,
    moved: &BTreeMap<String, String>,
) -> AccessStoreResult<BTreeSet<String>> {
    let mut statement = transaction
        .prepare(&format!(
            "SELECT l.link_id FROM access_audit a
             JOIN principal_links l ON l.link_id=a.metadata_json->>'$.source_link_id'
             WHERE a.event_id GLOB 'identity-move-prepare:*' AND a.action=?1
               AND a.decision='allow' AND a.metadata_json->>'$.to_issuer'=?2
               AND l.principal_id=?3 AND l.link_id<>?4 AND {LATEST}"
        ))
        .map_err(map_sqlite_error)?;
    let mut superseded = BTreeSet::new();
    for (principal, source) in moved {
        let links = statement
            .query_map([APPROVE, issuer, principal, source], |row| row.get(0))
            .map_err(map_sqlite_error)?;
        for link in links {
            superseded.insert(link.map_err(map_sqlite_error)?);
        }
    }
    Ok(superseded)
}

/// One source link for each address, so one sign-in gets one account. The date
/// is when the old login vouched for the address; none for the operator's word.
type Chosen<'a> = BTreeMap<String, (&'a SourceLink, Option<i64>)>;

fn choose_links<'a>(
    transaction: &Transaction<'_>,
    request: &MoveRequest,
    links: &'a [SourceLink],
    given_up: &[SourceLink],
    plan: &mut MovePlan,
    is_settled: &dyn Fn(&str) -> bool,
) -> AccessStoreResult<Chosen<'a>> {
    let mut chosen = Chosen::new();
    for person in &request.known {
        let Some(link) = links
            .iter()
            .find(|link| link.issuer == person.issuer && link.subject == person.subject)
        else {
            if link_of(transaction, &person.issuer, &person.subject)?.is_none() {
                plan.without_account.push(normalize_email(&person.email));
            }
            continue;
        };
        if !request.overrides(&link.principal_id) && !is_settled(&link.principal_id) {
            choose(
                &mut chosen,
                plan,
                &person.email,
                link,
                Some(person.verified_at),
            );
        }
    }
    // The address was also somebody's who has no account: whose is it now?
    for email in &plan.without_account {
        if let Some((link, _)) = chosen.remove(email) {
            plan.conflicts
                .insert(email.clone(), vec![link.principal_id.clone()]);
        }
    }
    for (principal, email) in &request.named {
        match latest_link(links, principal) {
            Some(link) => choose(&mut chosen, plan, email, link, None),
            None => plan.unknown_principals.push(principal.clone()),
        }
    }
    for principal in &request.skipped {
        if latest_link(links, principal)
            .or_else(|| latest_link(given_up, principal))
            .is_none()
        {
            plan.unknown_principals.push(principal.clone());
        }
    }
    let mut rivals = Vec::new();
    for (email, (link, _)) in &chosen {
        if let Some(rival) = approved_for_other(transaction, request, email, link)? {
            rivals.push((email.clone(), link.principal_id.clone(), rival));
        }
        for person in &request.arrived {
            if normalize_email(&person.email) != *email {
                continue;
            }
            match link_of(transaction, &person.issuer, &person.subject)? {
                Some((_, principal)) if principal == link.principal_id => {}
                Some((link_id, principal))
                    if !given_up.iter().any(|own| own.link_id == link_id)
                        && !is_replaceable(transaction, &link_id, &principal, link)? =>
                {
                    rivals.push((email.clone(), link.principal_id.clone(), principal));
                }
                _ => plan.signed_out.push(person.subject.clone()),
            }
        }
    }
    for (email, principal, rival) in rivals {
        chosen.remove(&email);
        let claims = plan
            .conflicts
            .entry(email)
            .or_insert_with(|| vec![principal]);
        if !claims.contains(&rival) {
            claims.push(rival);
        }
    }
    Ok(chosen)
}

/// Another account that an earlier run gave this address to, unless this run
/// decides about that account as well.
fn approved_for_other(
    transaction: &Transaction<'_>,
    request: &MoveRequest,
    email: &str,
    link: &SourceLink,
) -> AccessStoreResult<Option<String>> {
    let fingerprint = person_fingerprint(&request.to_issuer, email);
    let Some((approval_id, approval)) = approval_in_force(transaction, &fingerprint)? else {
        return Ok(None);
    };
    if approval.expires_at <= unix_now(transaction)? && !is_used(transaction, &approval_id)? {
        return Ok(None);
    }
    let principal: String = transaction
        .query_row(
            "SELECT principal_id FROM principal_links WHERE link_id=?1",
            [&approval.source_link_id],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    Ok(Some(principal)
        .filter(|principal| *principal != link.principal_id && !request.overrides(principal)))
}

/// Undo what earlier moves gave to the wrong person: links of an account this
/// run leaves behind, or gives to another address.
fn take_back(
    transaction: &Transaction<'_>,
    request: &MoveRequest,
    kept: &BTreeSet<String>,
    plan: &mut MovePlan,
) -> AccessStoreResult<()> {
    let mut statement = transaction
        .prepare(
            "SELECT l.link_id,l.subject,a.target_fingerprint
             FROM access_audit a
             JOIN principal_links l ON l.link_id=a.metadata_json->>'$.link_id'
             WHERE a.event_id GLOB 'identity-move-consume:*' AND a.action=?1
               AND l.issuer=?2 AND l.principal_id=?3 AND a.actor_principal_id=?3
             ORDER BY a.metadata_json->>'$.run' DESC",
        )
        .map_err(map_sqlite_error)?;
    let decisions = request
        .named
        .iter()
        .map(|(principal, email)| {
            let person = person_fingerprint(&request.to_issuer, email);
            (principal, Some(person))
        })
        .chain(
            request
                .skipped
                .iter()
                .filter(|principal| !kept.contains(*principal))
                .map(|principal| (principal, None)),
        );
    for (principal, person) in decisions {
        let uses: Vec<(String, String, String)> = statement
            .query_map([USE, &request.to_issuer, principal], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(map_sqlite_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(map_sqlite_error)?;
        let mut seen = BTreeSet::new();
        for (link_id, subject, used_by) in uses {
            // The latest use says whose link it is by now.
            if !seen.insert(link_id.clone()) || person.as_ref() == Some(&used_by) {
                continue;
            }
            // The account that automatic admission had made for this sign-in.
            let replaced = link_id
                .strip_prefix(ADMITTED_LINK)
                .map(|id| format!("{ADMITTED_PRINCIPAL}{id}"));
            if link_id.starts_with(MOVED_LINK) {
                transaction
                    .execute("DELETE FROM principal_links WHERE link_id=?1", [&link_id])
                    .map_err(map_sqlite_error)?;
            } else if let Some(replaced) = replaced.filter(|replaced| replaced != principal) {
                transaction
                    .execute(
                        "UPDATE principal_links SET principal_id=?1,status='active',
                            link_generation=link_generation+1,updated_at=unixepoch()
                         WHERE link_id=?2",
                        [&replaced, &link_id],
                    )
                    .map_err(map_sqlite_error)?;
                transaction
                    .execute(
                        "UPDATE principals SET status='active',updated_at=unixepoch()
                         WHERE principal_id=?1 AND status='disabled'",
                        [&replaced],
                    )
                    .map_err(map_sqlite_error)?;
            } else {
                // A sign-in this person had before any move.
                continue;
            }
            plan.signed_out.push(subject);
            if !plan.taken_back.contains(principal) {
                plan.taken_back.push(principal.clone());
            }
        }
    }
    Ok(())
}

/// Pick `link` for `email`, or note that two accounts claim the address.
fn choose<'a>(
    chosen: &mut Chosen<'a>,
    plan: &mut MovePlan,
    email: &str,
    link: &'a SourceLink,
    verified_at: Option<i64>,
) {
    let email = normalize_email(email);
    if let Some(principals) = plan.conflicts.get_mut(&email) {
        if !principals.contains(&link.principal_id) {
            principals.push(link.principal_id.clone());
        }
        return;
    }
    match chosen.get(&email) {
        Some((other, _)) if other.principal_id != link.principal_id => {
            let principals = vec![other.principal_id.clone(), link.principal_id.clone()];
            chosen.remove(&email);
            plan.conflicts.insert(email, principals);
        }
        // The same person signed in under two subjects: the usable and most
        // recent one is where their work is.
        Some((other, at)) if (other.active, *at) >= (link.active, verified_at) => {}
        _ => {
            chosen.insert(email, (link, verified_at));
        }
    }
}

fn latest_link<'a>(links: &'a [SourceLink], principal: &str) -> Option<&'a SourceLink> {
    links
        .iter()
        .filter(|link| link.principal_id == principal)
        .max_by_key(|link| (link.active, link.updated_at, &link.link_id))
}

/// Principals that can already sign in at `issuer`.
fn settled_principals(
    transaction: &Transaction<'_>,
    issuer: &str,
) -> AccessStoreResult<BTreeSet<String>> {
    let mut statement = transaction
        .prepare(
            "SELECT principal_id FROM principal_links WHERE link_kind='external' AND issuer=?1",
        )
        .map_err(map_sqlite_error)?;
    statement
        .query_map([issuer], |row| row.get(0))
        .map_err(map_sqlite_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(map_sqlite_error)
}

/// What an earlier run decided about principals for `issuer`, while that still
/// counts: `true` when it approved a move, `false` when it left them behind.
fn decided_principals(
    transaction: &Transaction<'_>,
    issuer: &str,
) -> AccessStoreResult<BTreeMap<String, bool>> {
    let mut statement = transaction
        .prepare(&format!(
            "SELECT principal_id,max(allowed AND current) FROM (
               SELECT l.principal_id,a.decision='allow' AS allowed,
                      a.metadata_json->>'$.expires_at'>unixepoch() AS current
               FROM access_audit a
               JOIN principal_links l ON l.link_id=a.metadata_json->>'$.source_link_id'
               WHERE a.event_id GLOB 'identity-move-prepare:*' AND a.action=?1
                 AND a.metadata_json->>'$.to_issuer'=?2 AND {LATEST})
             GROUP BY principal_id HAVING max(allowed AND current) OR NOT max(allowed)"
        ))
        .map_err(map_sqlite_error)?;
    statement
        .query_map([APPROVE, issuer], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(map_sqlite_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(map_sqlite_error)
}

/// People who are of no use to anybody at the earlier logins, have no sign-in
/// at `issuer`, and who were in no run that went ahead. An approval that ran out
/// still counts: its address is refused.
fn undecided_principals(
    connection: &Connection,
    issuer: &str,
) -> AccessStoreResult<BTreeSet<String>> {
    // Neither subquery may depend on `p`: reading every approval again for each
    // account takes seconds at some thousands of accounts.
    let mut statement = connection
        .prepare(&format!(
            "SELECT p.principal_id FROM principals p
             JOIN principal_links l ON l.principal_id=p.principal_id
             WHERE p.kind='user' AND l.link_kind='external'
               AND p.principal_id NOT IN (SELECT n.principal_id FROM principal_links n
                 WHERE n.link_kind='external' AND n.issuer=?1)
               AND p.principal_id NOT IN (SELECT s.principal_id FROM access_audit a
                 JOIN principal_links s ON s.link_id=a.metadata_json->>'$.source_link_id'
                 WHERE a.event_id GLOB 'identity-move-*' AND a.action IN (?2,?3)
                   AND a.metadata_json->>'$.to_issuer'=?1)
             GROUP BY p.principal_id HAVING min({BLOCKED})"
        ))
        .map_err(map_sqlite_error)?;
    statement
        .query_map([issuer, APPROVE, LISTED], |row| row.get(0))
        .map_err(map_sqlite_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(map_sqlite_error)
}

/// The link and principal of one sign-in.
fn link_of(
    connection: &Connection,
    issuer: &str,
    subject: &str,
) -> AccessStoreResult<Option<(String, String)>> {
    connection
        .query_row(
            "SELECT link_id,principal_id FROM principal_links
             WHERE link_kind='external' AND issuer=?1 AND subject=?2",
            [issuer, subject],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(map_sqlite_error)
}

fn next_revision(transaction: &Transaction<'_>) -> AccessStoreResult<i64> {
    transaction
        .query_row(
            "UPDATE access_metadata SET global_revision=global_revision+1,updated_at=unixepoch()
             WHERE singleton=1 RETURNING global_revision",
            [],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)
}

fn unix_now(transaction: &Transaction<'_>) -> AccessStoreResult<i64> {
    transaction
        .query_row("SELECT unixepoch()", [], |row| row.get(0))
        .map_err(map_sqlite_error)
}

fn approval(
    transaction: &Transaction<'_>,
    run: i64,
    link: &SourceLink,
    to_issuer: &str,
) -> AccessStoreResult<Approval> {
    Ok(Approval {
        run,
        source_link_id: link.link_id.clone(),
        to_issuer: to_issuer.to_owned(),
        expires_at: unix_now(transaction)?.saturating_add(APPROVAL_TTL_SECS),
        mailbox: None,
    })
}

fn record_approval(
    transaction: &Transaction<'_>,
    index: usize,
    link: &SourceLink,
    decision: &str,
    fingerprint: &str,
    approval: &Approval,
) -> AccessStoreResult<()> {
    record(
        transaction,
        &format!("identity-move-prepare:{}:{index}", approval.run),
        APPROVE,
        link,
        decision,
        OPERATOR,
        fingerprint,
        approval,
    )
}

#[expect(clippy::too_many_arguments, reason = "one per column of the audit row")]
fn record(
    connection: &Connection,
    event_id: &str,
    action: &str,
    link: &SourceLink,
    decision: &str,
    reason: &str,
    fingerprint: &str,
    metadata: &impl Serialize,
) -> AccessStoreResult<()> {
    let metadata =
        serde_json::to_string(metadata).map_err(|_| AccessStoreError::MalformedVocabulary)?;
    connection
        .execute(
            "INSERT INTO access_audit(event_id,occurred_at,actor_principal_id,organization_id,
                action,target_kind,target_fingerprint,decision,reason_code,policy_epoch,metadata_json)
             SELECT ?1,unixepoch(),?2,?3,?4,'principal_link',?5,?6,?8,
                policy_epoch,?7 FROM organizations WHERE organization_id=?3",
            params![
                event_id,
                link.principal_id,
                link.organization_id,
                action,
                fingerprint,
                decision,
                metadata,
                reason
            ],
        )
        .map_err(map_sqlite_error)
        .map(drop)
}

fn from_json<T: serde::de::DeserializeOwned>(metadata: &str) -> AccessStoreResult<T> {
    serde_json::from_str(metadata).map_err(|_| AccessStoreError::MalformedVocabulary)
}

/// The approval in force for an address: its latest one that no later run
/// replaced for the same source link, while that is still a link of the person
/// it was given to.
fn approval_in_force(
    connection: &Connection,
    fingerprint: &str,
) -> AccessStoreResult<Option<(String, Approval)>> {
    connection
        .query_row(
            &format!(
                "SELECT a.event_id,a.metadata_json FROM access_audit a
                 JOIN principal_links s ON s.link_id=a.metadata_json->>'$.source_link_id'
                 WHERE a.event_id GLOB 'identity-move-prepare:*' AND a.action=?1
                   AND a.decision='allow' AND a.target_fingerprint=?2 AND {LATEST}
                   AND s.principal_id=a.actor_principal_id
                 ORDER BY a.metadata_json->>'$.run' DESC LIMIT 1"
            ),
            [APPROVE, fingerprint],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(map_sqlite_error)?
        .map(|(event_id, metadata)| Ok((event_id, from_json(&metadata)?)))
        .transpose()
}

fn use_id(approval_id: &str) -> String {
    approval_id.replacen("prepare", "consume", 1)
}

/// The link that using an approval creates.
fn moved_link_id(use_id: &str) -> String {
    use_id.replacen("-consume", "", 1)
}

fn event_exists(connection: &Connection, event_id: &str) -> AccessStoreResult<bool> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM access_audit WHERE event_id=?1)",
            [event_id],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)
}

fn is_used(connection: &Connection, approval_id: &str) -> AccessStoreResult<bool> {
    event_exists(connection, &use_id(approval_id))
}

/// Whether the approval for this address is still unused, if there is one.
fn is_waiting(
    connection: &Connection,
    issuer: &str,
    email: &str,
) -> AccessStoreResult<Option<bool>> {
    approval_in_force(connection, &person_fingerprint(issuer, email))?
        .map(|(approval_id, _)| Ok(!is_used(connection, &approval_id)?))
        .transpose()
}

fn use_approval(
    connection: &mut Connection,
    identity: &VerifiedIdentity,
    email: &str,
) -> AccessStoreResult<MoveOutcome> {
    let PrincipalLink::External { issuer, subject } = identity.principal_link() else {
        return Ok(MoveOutcome::NotExpected);
    };
    let fingerprint = person_fingerprint(issuer, email);
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(map_sqlite_error)?;
    let Some((approval_id, approval)) = approval_in_force(&transaction, &fingerprint)? else {
        return Ok(MoveOutcome::NotExpected);
    };
    let source = links_where(
        &transaction,
        "l.issuer<>?1 AND l.link_id=?2",
        [issuer, &approval.source_link_id],
    )?
    .pop()
    .ok_or(AccessStoreError::MalformedVocabulary)?;
    let existing = link_of(&transaction, issuer, subject)?;
    let used = is_used(&transaction, &approval_id)?;
    let usable = !used && approval.expires_at > unix_now(&transaction)?;
    let use_id = use_id(&approval_id);
    // Whoever has a sign-in here already is never turned away over an approval.
    let (link_id, work_of, outcome) = match existing {
        Some((link_id, principal)) if principal == source.principal_id => {
            if used {
                return Ok(MoveOutcome::AlreadyLinked);
            }
            (link_id.clone(), link_id, MoveOutcome::AlreadyLinked)
        }
        Some((link_id, principal)) => {
            if !usable || !is_replaceable(&transaction, &link_id, &principal, &source)? {
                return Ok(MoveOutcome::KeptOwnAccount);
            }
            take_over_link(&transaction, &link_id, &principal, &source)?;
            (link_id, source.link_id.clone(), MoveOutcome::Linked)
        }
        None if used => return Ok(MoveOutcome::Refused(MoveRefusal::AlreadyUsed)),
        None if !usable => return Ok(MoveOutcome::Refused(MoveRefusal::Expired)),
        // What is filed under the bare subject would be open to both of them.
        None if subject_of_another(&transaction, subject, &source.principal_id)? => {
            return Ok(MoveOutcome::Refused(MoveRefusal::SubjectTaken));
        }
        None => {
            let link_id = moved_link_id(&use_id);
            transaction
                .execute(
                    "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,
                        credential_id,status,verification_generation,link_generation,created_at,updated_at)
                     SELECT ?1,principal_id,'external',?2,?3,NULL,status,1,1,unixepoch(),unixepoch()
                     FROM principal_links WHERE link_id=?4",
                    [&link_id, issuer, subject, &source.link_id],
                )
                .map_err(map_sqlite_error)?;
            (link_id, source.link_id.clone(), MoveOutcome::Linked)
        }
    };
    let first_link_id = first_link(&transaction, &work_of)?.unwrap_or(work_of);
    let metadata = Use {
        run: approval.run,
        source_link_id: source.link_id.clone(),
        link_id,
        first_link_id,
    };
    record(
        &transaction,
        &use_id,
        USE,
        &source,
        "allow",
        OPERATOR,
        &fingerprint,
        &metadata,
    )?;
    next_revision(&transaction)?;
    transaction.commit().map_err(map_sqlite_error)?;
    Ok(outcome)
}

/// Whether a person other than `principal` signs in with this subject at any login.
fn subject_of_another(
    connection: &Connection,
    subject: &str,
    principal: &str,
) -> AccessStoreResult<bool> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM principal_links
             WHERE link_kind='external' AND subject=?1 AND principal_id<>?2)",
            [subject, principal],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)
}

/// Whether the account behind a sign-in may give way to the approved one: only
/// one that automatic admission made for it, and only if the operator gave it
/// up or its person loses nothing, because nobody changed it or relies on it.
fn is_replaceable(
    transaction: &Transaction<'_>,
    link_id: &str,
    principal: &str,
    source: &SourceLink,
) -> AccessStoreResult<bool> {
    if !principal.starts_with(ADMITTED_PRINCIPAL) || !link_id.starts_with(ADMITTED_LINK) {
        return Ok(false);
    }
    let given_up: bool = transaction
        .query_row(
            &format!(
                "SELECT {} AND NOT {BLOCKED} FROM principal_links l
                 JOIN principals p ON p.principal_id=l.principal_id WHERE l.link_id=?2",
                given_up()
            ),
            [APPROVE, link_id],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    if given_up {
        return Ok(true);
    }
    // Admission makes people members of the Team by their own name, and of the
    // Project under an id of its own. Its admin role is lost on nobody who is an
    // administrator already.
    let untouched: bool = transaction
        .query_row(
            "WITH source AS (SELECT EXISTS(SELECT 1 FROM platform_administrators
               WHERE principal_id=?3 AND status='active') AS admin),
             memberships AS (
               SELECT role,status,created_by FROM team_memberships WHERE principal_id=?1
               UNION ALL
               SELECT role,status,
                 CASE WHEN membership_id GLOB 'team-membership-*' THEN ?1 ELSE created_by END
               FROM project_memberships WHERE principal_id=?1)
             SELECT p.status='active' AND l.status='active'
               AND (SELECT count(*) FROM principal_links WHERE principal_id=?1)=1
               AND NOT EXISTS(SELECT 1 FROM memberships WHERE status<>'active' OR created_by<>?1
                 OR role='owner' OR (role='admin' AND NOT source.admin))
               AND (source.admin
                 OR NOT EXISTS(SELECT 1 FROM platform_administrators WHERE principal_id=?1))
             FROM principals p JOIN principal_links l ON l.principal_id=p.principal_id, source
             WHERE p.principal_id=?1 AND l.link_id=?2",
            [principal, link_id, &source.principal_id],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    Ok(untouched && !owns_something(transaction, principal)?)
}

/// Whether any table names the principal beyond what admission itself writes.
/// The tables are asked for, so a new kind of property counts from the start.
fn owns_something(transaction: &Transaction<'_>, principal: &str) -> AccessStoreResult<bool> {
    let mut statement = transaction
        .prepare(
            "SELECT t.name,c.name FROM sqlite_schema t JOIN pragma_table_info(t.name) c
             WHERE t.type='table'
               AND (c.name='owner_id' OR c.name GLOB '*principal_id' OR c.name GLOB '*_by')
               AND t.name NOT IN ('principals','principal_links','principal_epochs',
                 'team_memberships','project_memberships','project_membership_epochs',
                 'platform_administrators','access_audit')",
        )
        .map_err(map_sqlite_error)?;
    let columns: Vec<(String, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(map_sqlite_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(map_sqlite_error)?;
    for (table, column) in columns {
        let named: bool = transaction
            .query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM \"{table}\" WHERE \"{column}\"=?1)"),
                [principal],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        if named {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Point the link of a replaceable account at the approved one, and retire that
/// account.
fn take_over_link(
    transaction: &Transaction<'_>,
    link_id: &str,
    principal: &str,
    source: &SourceLink,
) -> AccessStoreResult<()> {
    transaction
        .execute(
            "UPDATE principal_links SET principal_id=?1,link_generation=link_generation+1,
                status=(SELECT status FROM principal_links WHERE link_id=?2),updated_at=unixepoch()
             WHERE link_id=?3",
            [&source.principal_id, &source.link_id, link_id],
        )
        .map_err(map_sqlite_error)?;
    transaction
        .execute(
            "UPDATE principals SET status='disabled',updated_at=unixepoch() WHERE principal_id=?1",
            [principal],
        )
        .map_err(map_sqlite_error)?;
    Ok(())
}

/// The link a moved link goes back to, through every move. A move counts while
/// the link is still that person's, so one that was taken back does not.
fn first_link(connection: &Connection, link_id: &str) -> AccessStoreResult<Option<String>> {
    connection
        .query_row(
            "SELECT a.metadata_json FROM access_audit a
             JOIN principal_links l ON l.link_id=a.metadata_json->>'$.link_id'
             WHERE a.event_id GLOB 'identity-move-consume:*' AND a.action=?1
               AND l.link_id=?2 AND l.principal_id=a.actor_principal_id
             ORDER BY a.metadata_json->>'$.run' LIMIT 1",
            [USE, link_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(map_sqlite_error)?
        .map(|metadata| Ok(from_json::<Use>(&metadata)?.first_link_id))
        .transpose()
}

pub(super) fn sign_in_refusal(
    connection: &Connection,
    identity: &VerifiedIdentity,
    email: &str,
) -> AccessStoreResult<Option<MoveRefusal>> {
    let PrincipalLink::External { issuer, subject } = identity.principal_link() else {
        return Ok(None);
    };
    let mailbox = mailbox_fingerprint(issuer, email);
    let own = links_where(
        connection,
        "l.issuer=?1 AND l.subject=?2",
        [issuer, subject],
    )?;
    if let Some(own) = own.first() {
        remember_address(connection, own, &mailbox)?;
        return Ok(own.blocked.then_some(MoveRefusal::Blocked));
    }
    // By the link, because a move can give it to another account.
    let blocked: bool = connection
        .query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM access_audit noted
                 JOIN principal_links l ON l.link_id=noted.metadata_json->>'$.link_id'
                 JOIN principals p ON p.principal_id=l.principal_id
                 WHERE noted.event_id GLOB 'sign-in-address:*' AND noted.action=?2
                   AND noted.target_fingerprint=?3 AND {BLOCKED} AND NOT {})
                 OR EXISTS(SELECT 1 FROM access_audit a
                 JOIN principal_links l ON l.link_id=a.metadata_json->>'$.source_link_id'
                 JOIN principals p ON p.principal_id=l.principal_id
                 WHERE a.event_id GLOB 'identity-move-prepare:*' AND a.action=?1
                   AND a.decision='allow' AND a.metadata_json->>'$.mailbox'=?3
                   AND l.principal_id=a.actor_principal_id AND {LATEST} AND {BLOCKED})",
                given_up()
            ),
            [APPROVE, ADDRESS, &mailbox],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    if blocked {
        return Ok(Some(MoveRefusal::Blocked));
    }
    let taken: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM principal_links WHERE link_kind='external' AND subject=?1)",
            [subject],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    if taken {
        return Ok(Some(MoveRefusal::SubjectTaken));
    }
    let undecided = undecided_principals(connection, issuer)?;
    Ok((!undecided.is_empty()).then_some(MoveRefusal::Undecided))
}

/// Note the address a new account was admitted with, so a suspension holds even
/// if its person never signed in a second time.
pub(super) fn remember_admitted_address(
    connection: &Connection,
    identity: &VerifiedIdentity,
    email: &str,
) -> AccessStoreResult<()> {
    let PrincipalLink::External { issuer, subject } = identity.principal_link() else {
        return Ok(());
    };
    let own = links_where(
        connection,
        "l.issuer=?1 AND l.subject=?2",
        [issuer, subject],
    )?;
    let own = own.first().ok_or(AccessStoreError::MalformedVocabulary)?;
    remember_address(connection, own, &mailbox_fingerprint(issuer, email))
}

fn remember_address(
    connection: &Connection,
    link: &SourceLink,
    mailbox: &str,
) -> AccessStoreResult<()> {
    let event = hex::encode(Sha256::digest(format!("{}\0{mailbox}", link.link_id)));
    let event = format!("sign-in-address:{event}");
    if event_exists(connection, &event)? {
        return Ok(());
    }
    let metadata = serde_json::json!({"link_id": link.link_id});
    record(
        connection,
        &event,
        ADDRESS,
        link,
        "allow",
        "verified_by_login",
        mailbox,
        &metadata,
    )
}

/// The old sign-in of the account that waits for a person. Once they have it,
/// their new sign-in says who they are, whatever their address is by then.
pub(super) fn approved_sign_in(
    connection: &Connection,
    issuer: &str,
    email: &str,
) -> AccessStoreResult<Option<(String, String)>> {
    let approval = approval_in_force(connection, &person_fingerprint(issuer, email))?;
    let Some((approval_id, approval)) = approval else {
        return Ok(None);
    };
    if is_used(connection, &approval_id)? {
        return Ok(None);
    }
    connection
        .query_row(
            "SELECT issuer,subject FROM principal_links WHERE link_id=?1",
            [&approval.source_link_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(map_sqlite_error)
}

fn first_subject(
    connection: &Connection,
    identity: &VerifiedIdentity,
) -> AccessStoreResult<Option<String>> {
    let PrincipalLink::External { issuer, subject } = identity.principal_link() else {
        return Ok(None);
    };
    let link: Option<String> = connection
        .query_row(
            "SELECT l.link_id FROM principal_links l
             JOIN principals p ON p.principal_id=l.principal_id
             WHERE l.link_kind='external' AND l.issuer=?1 AND l.subject=?2
               AND l.status='active' AND p.status='active'",
            [issuer, subject],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sqlite_error)?;
    let Some(first) = link
        .map(|link| first_link(connection, &link))
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    connection
        .query_row(
            "SELECT subject FROM principal_links WHERE link_id=?1",
            [first],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sqlite_error)
}

#[cfg(test)]
mod tests {
    use labby_auth::AllowedUserRole;

    use super::*;
    use crate::access::AllowlistAdmission;
    use crate::access::test_support::{browser, fixture, signed_in_at as at};

    const OLD: &str = "https://accounts.google.com";
    const NEW: &str = "https://login.example.test";

    fn known(subject: &str, email: &str) -> KnownInboundIdentity {
        KnownInboundIdentity {
            issuer: OLD.into(),
            subject: subject.into(),
            email: email.into(),
            verified_at: 1,
        }
    }

    fn everyone(known: Vec<KnownInboundIdentity>) -> MoveRequest {
        MoveRequest {
            to_issuer: NEW.into(),
            known,
            arrived: Vec::new(),
            named: Vec::new(),
            skipped: Vec::new(),
        }
    }

    fn only_named(principal: &str, email: &str) -> MoveRequest {
        MoveRequest {
            named: vec![(principal.into(), email.into())],
            ..everyone(Vec::new())
        }
    }

    async fn join(store: &AccessStore, identity: VerifiedIdentity) -> AccessStoreResult<String> {
        // An address of its own, which no test signs in with.
        let PrincipalLink::External { subject, .. } = identity.principal_link() else {
            panic!("only people from a login join");
        };
        let email = format!("{subject}@joined.example");
        join_as(store, identity, &email).await
    }

    async fn join_as(
        store: &AccessStore,
        identity: VerifiedIdentity,
        email: &str,
    ) -> AccessStoreResult<String> {
        store
            .provision_allowlisted(
                identity.clone(),
                email.into(),
                AllowedUserRole::Member,
                AllowlistAdmission::ConfiguredAdminEmail,
            )
            .await?;
        principal(store, identity).await
    }

    async fn principal(
        store: &AccessStore,
        identity: VerifiedIdentity,
    ) -> AccessStoreResult<String> {
        Ok(store.session_authority(identity).await?.principal_id)
    }

    async fn sign_in(store: &AccessStore, subject: &str, email: &str) -> MoveOutcome {
        store
            .use_identity_move(at(NEW, subject), email.into())
            .await
            .unwrap()
    }

    async fn refusal(
        store: &AccessStore,
        identity: VerifiedIdentity,
        email: &str,
    ) -> Option<MoveRefusal> {
        store.sign_in_refusal(identity, email.into()).await.unwrap()
    }

    fn skipped(principal: &str) -> MoveRequest {
        MoveRequest {
            skipped: vec![principal.into()],
            ..everyone(Vec::new())
        }
    }

    async fn apply(store: &AccessStore, request: MoveRequest) -> MovePlan {
        store.approve_identity_moves(request, true).await.unwrap()
    }

    async fn count(store: &AccessStore, what: &'static str) -> i64 {
        store
            .with_connection(move |connection| {
                connection
                    .query_row(&format!("SELECT count(*) FROM {what}"), [], |row| {
                        row.get(0)
                    })
                    .map_err(map_sqlite_error)
            })
            .await
            .unwrap()
    }

    /// The owner and a member, both approved to move to the new login.
    async fn approved() -> (tempfile::TempDir, AccessStore, String) {
        let (directory, store, _) = fixture().await;
        let member = join(&store, browser("ana-old")).await.unwrap();
        let plan = store
            .approve_identity_moves(
                everyone(vec![
                    known("owner-subject", "owner@corp.example"),
                    known("ana-old", "ana@corp.example"),
                ]),
                true,
            )
            .await
            .unwrap();
        assert_eq!(plan.moves.len(), 2);
        assert!(!plan.is_blocked());
        (directory, store, member)
    }

    #[tokio::test]
    async fn people_keep_their_account_teams_and_rights_at_the_new_login() {
        let (directory, store, member) = approved().await;
        let before = store
            .session_authority(browser("owner-subject"))
            .await
            .unwrap();

        assert_eq!(
            sign_in(&store, "owner-new", "owner@corp.example").await,
            MoveOutcome::Linked
        );
        // The login may write the same address differently.
        assert_eq!(
            sign_in(&store, "ana-new", " Ana@Corp.example").await,
            MoveOutcome::Linked
        );

        let after = store.session_authority(at(NEW, "owner-new")).await.unwrap();
        assert_eq!(after.principal_id, "bootstrap-owner");
        assert!(after.platform_administrator);
        assert_eq!(after.teams, before.teams);
        assert_eq!(after.projects, before.projects);
        assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), member);
        // Joining again finds the account instead of making a second one.
        assert_eq!(join(&store, at(NEW, "ana-new")).await.unwrap(), member);
        assert_eq!(count(&store, "principals").await, 2);
        // The way back stays open and the store passes its integrity check.
        assert_eq!(principal(&store, browser("ana-old")).await.unwrap(), member);
        AccessStore::open_existing_current(directory.path().join("access.db"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_address_nobody_approved_changes_nothing() {
        let (_directory, store, _) = approved().await;
        let audits = count(&store, "access_audit").await;
        assert_eq!(
            sign_in(&store, "stranger", "stranger@corp.example").await,
            MoveOutcome::NotExpected
        );
        // Approved for the new login only.
        assert_eq!(
            store
                .use_identity_move(
                    at("https://other.example.test", "x"),
                    "owner@corp.example".into()
                )
                .await
                .unwrap(),
            MoveOutcome::NotExpected
        );
        assert_eq!(count(&store, "access_audit").await, audits);
        assert_eq!(count(&store, "principal_links").await, 2);
    }

    #[tokio::test]
    async fn a_dry_run_reports_the_same_plan_and_writes_nothing() {
        let (_directory, store, _) = fixture().await;
        let request = || everyone(vec![known("owner-subject", "owner@corp.example")]);
        let audits = count(&store, "access_audit").await;
        let dry = store
            .approve_identity_moves(request(), false)
            .await
            .unwrap();
        assert_eq!(count(&store, "access_audit").await, audits);
        assert_eq!(
            sign_in(&store, "owner-new", "owner@corp.example").await,
            MoveOutcome::NotExpected
        );
        let applied = store.approve_identity_moves(request(), true).await.unwrap();
        assert_eq!(dry, applied);
        assert_eq!(
            dry.moves,
            [PlannedMove {
                principal_id: "bootstrap-owner".into(),
                email: "owner@corp.example".into(),
                blocked: false,
                verified_at: Some(1),
            }]
        );
    }

    /// The old login's addresses are gone once its sign-ins ended, so a second
    /// run must not call the people it already approved lost.
    #[tokio::test]
    async fn a_second_run_remembers_who_is_already_approved() {
        let (_directory, store, member) = approved().await;
        let again = store
            .approve_identity_moves(everyone(Vec::new()), true)
            .await
            .unwrap();
        assert_eq!(
            again,
            MovePlan {
                approved_earlier: vec!["bootstrap-owner".into(), member.clone()],
                ..MovePlan::default()
            }
        );
        // Nor does a run that still knows them change what was decided.
        let known_again = store
            .approve_identity_moves(everyone(vec![known("ana-old", "ana@corp.example")]), true)
            .await
            .unwrap();
        assert_eq!(known_again, again);
        assert_eq!(
            sign_in(&store, "owner-new", "owner@corp.example").await,
            MoveOutcome::Linked
        );
        // An approval for one login says nothing about another.
        let elsewhere = MoveRequest {
            to_issuer: "https://other.example.test".into(),
            ..everyone(Vec::new())
        };
        let plan = store
            .approve_identity_moves(elsewhere, false)
            .await
            .unwrap();
        assert_eq!(
            plan.without_address,
            ["bootstrap-owner".to_owned(), member.clone()]
        );
        // Nor does one that ran out.
        store
            .execute_test_statement(
                "UPDATE access_audit SET metadata_json=json_set(metadata_json,'$.expires_at',1)
                 WHERE action='access.identity_move.prepare'",
            )
            .await
            .unwrap();
        let plan = store
            .approve_identity_moves(everyone(Vec::new()), false)
            .await
            .unwrap();
        assert_eq!(plan.without_address, [member]);
    }

    /// A new login must not be a way around a suspension.
    #[tokio::test]
    async fn blocked_people_stay_blocked() {
        for block in [
            "UPDATE principals SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
            "UPDATE principal_links SET status='revoked' WHERE link_id LIKE 'team-link-%'",
            // How the Team page suspends and removes people.
            "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
            "UPDATE team_memberships SET status='revoked',revoked_at=1 WHERE principal_id LIKE 'team-member-%'",
        ] {
            for before_approval in [true, false] {
                let (_directory, store, _) = fixture().await;
                join(&store, browser("ana-old")).await.unwrap();
                if before_approval {
                    store.execute_test_statement(block).await.unwrap();
                }
                let plan = store
                    .approve_identity_moves(
                        everyone(vec![known("ana-old", "ana@corp.example")]),
                        true,
                    )
                    .await
                    .unwrap();
                assert_eq!(plan.moves[0].blocked, before_approval);
                if !before_approval {
                    store.execute_test_statement(block).await.unwrap();
                }
                assert_eq!(
                    sign_in(&store, "ana-new", "ana@corp.example").await,
                    MoveOutcome::Linked
                );
                assert_eq!(
                    refusal(&store, at(NEW, "ana-new"), "someone@corp.example").await,
                    Some(MoveRefusal::Blocked),
                    "{block}"
                );
                assert_eq!(count(&store, "principals").await, 2);
            }
        }
    }

    /// Give the person behind `ana-old` a second sign-in at the old login.
    async fn also_signs_in_as_old(store: &AccessStore) {
        store
            .execute_test_statement(
                "INSERT INTO principal_links SELECT 'second',principal_id,'external',issuer,'ana-old-2',NULL,'active',1,1,1,1 FROM principal_links WHERE subject='ana-old'",
            )
            .await
            .unwrap();
    }

    async fn expire(store: &AccessStore) {
        store
            .execute_test_statement(
                "UPDATE access_audit SET metadata_json=json_set(metadata_json,'$.expires_at',1)
                 WHERE action='access.identity_move.prepare'",
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_expired_approval_refuses_until_it_is_given_again() {
        let (_directory, store, member) = approved().await;
        expire(&store).await;
        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            MoveOutcome::Refused(MoveRefusal::Expired)
        );
        assert_eq!(count(&store, "principal_links").await, 2);
        store
            .approve_identity_moves(only_named(&member, "ana@corp.example"), true)
            .await
            .unwrap();
        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            MoveOutcome::Linked
        );
        // Once moved, the approval's age no longer matters.
        expire(&store).await;
        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            MoveOutcome::AlreadyLinked
        );
    }

    #[tokio::test]
    async fn an_approval_works_for_one_sign_in_only() {
        let (_directory, store, _) = approved().await;
        let outcomes: [_; 2] = tokio::join!(
            store.use_identity_move(at(NEW, "ana-new"), "ana@corp.example".into()),
            store.use_identity_move(at(NEW, "ana-second"), "ana@corp.example".into())
        )
        .into();
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, Ok(MoveOutcome::Linked)))
                .count(),
            1,
            "{outcomes:?}"
        );
        assert_eq!(count(&store, "principal_links").await, 3);
        assert_eq!(
            sign_in(&store, "someone-else", "ana@corp.example").await,
            MoveOutcome::Refused(MoveRefusal::AlreadyUsed)
        );
        assert_eq!(count(&store, "principal_links").await, 3);
    }

    /// Someone who signed in before the operator approved their move already
    /// got a new account. It gives way, unless it matters by now.
    #[tokio::test]
    async fn an_account_made_by_mistake_gives_way_to_the_approved_one() {
        for (state, outcome) in [
            ("", MoveOutcome::Linked),
            (
                "UPDATE team_memberships SET role='owner' WHERE principal_id LIKE 'team-member-%' AND role='member' AND principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
                MoveOutcome::KeptOwnAccount,
            ),
            (
                "UPDATE principals SET status='suspended' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
                MoveOutcome::KeptOwnAccount,
            ),
            (
                "INSERT INTO platform_administrators SELECT principal_id,'active',1,principal_id,1,1,NULL FROM principal_links WHERE subject='ana-new'",
                MoveOutcome::KeptOwnAccount,
            ),
            (
                "UPDATE team_memberships SET created_by='bootstrap-owner' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
                MoveOutcome::KeptOwnAccount,
            ),
            (
                "UPDATE team_memberships SET role='admin' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
                MoveOutcome::KeptOwnAccount,
            ),
            (
                "INSERT INTO dev_container_owner_quotas SELECT 'personal',principal_id,1,1,1 FROM principal_links WHERE subject='ana-new'",
                MoveOutcome::KeptOwnAccount,
            ),
        ] {
            let (_directory, store, _) = fixture().await;
            let member = join(&store, browser("ana-old")).await.unwrap();
            let mistake = join(&store, at(NEW, "ana-new")).await.unwrap();
            assert_ne!(mistake, member);
            if !state.is_empty() {
                store.execute_test_statement(state).await.unwrap();
            }
            store
                .approve_identity_moves(only_named(&member, "ana@corp.example"), true)
                .await
                .unwrap();
            assert_eq!(
                sign_in(&store, "ana-new", "ana@corp.example").await,
                outcome,
                "{state}"
            );
            if outcome == MoveOutcome::Linked {
                assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), member);
                assert_eq!(count(&store, "principals WHERE status='disabled'").await, 1);
                assert_eq!(
                    sign_in(&store, "ana-new", "ana@corp.example").await,
                    MoveOutcome::AlreadyLinked
                );
            }
        }
    }

    #[tokio::test]
    async fn an_owner_or_moved_person_never_takes_over_a_second_account() {
        let (_directory, store, member) = approved().await;
        sign_in(&store, "owner-new", "owner@corp.example").await;
        store
            .approve_identity_moves(only_named(&member, "both@corp.example"), true)
            .await
            .unwrap();
        assert_eq!(
            sign_in(&store, "owner-new", "both@corp.example").await,
            MoveOutcome::KeptOwnAccount
        );
        assert_eq!(
            principal(&store, at(NEW, "owner-new")).await.unwrap(),
            "bootstrap-owner"
        );
    }

    #[tokio::test]
    async fn the_plan_names_everyone_who_would_be_lost() {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        let plan = store
            .approve_identity_moves(
                everyone(vec![
                    known("owner-subject", "owner@corp.example"),
                    known("never-joined", "guest@corp.example"),
                ]),
                true,
            )
            .await
            .unwrap();
        assert_eq!(plan.without_address, [ana]);
        assert_eq!(plan.without_account, ["guest@corp.example"]);
        assert!(!plan.is_blocked());
    }

    #[tokio::test]
    async fn an_address_two_accounts_claim_stops_the_move_until_it_is_settled() {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        let audits = count(&store, "access_audit").await;
        let shared = || {
            everyone(vec![
                known("owner-subject", "shared@corp.example"),
                known("ana-old", "Shared@corp.example"),
            ])
        };
        let plan = store.approve_identity_moves(shared(), true).await.unwrap();
        assert!(plan.is_blocked());
        assert_eq!(
            plan.conflicts["shared@corp.example"],
            ["bootstrap-owner".to_owned(), ana.clone()]
        );
        let unknown = store
            .approve_identity_moves(only_named("nobody", "x@corp.example"), true)
            .await
            .unwrap();
        assert!(unknown.is_blocked());
        assert_eq!(unknown.unknown_principals, ["nobody"]);
        assert_eq!(count(&store, "access_audit").await, audits);

        let mut settled = shared();
        settled.named = vec![(ana.clone(), "ana@corp.example".into())];
        assert!(
            !store
                .approve_identity_moves(settled, true)
                .await
                .unwrap()
                .is_blocked()
        );
        sign_in(&store, "ana-new", "ana@corp.example").await;
        assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), ana);
    }

    #[tokio::test]
    async fn a_later_run_replaces_what_was_approved_before() {
        let (_directory, store, member) = approved().await;
        store
            .approve_identity_moves(only_named(&member, "ana.b@corp.example"), true)
            .await
            .unwrap();
        assert_eq!(
            sign_in(&store, "x", "ana@corp.example").await,
            MoveOutcome::NotExpected
        );
        assert_eq!(
            sign_in(&store, "ana-new", "ana.b@corp.example").await,
            MoveOutcome::Linked
        );

        let (_directory, store, member) = approved().await;
        let mut skip = everyone(Vec::new());
        skip.skipped = vec![member];
        let plan = store.approve_identity_moves(skip, true).await.unwrap();
        assert_eq!(plan.moves, []);
        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            MoveOutcome::NotExpected
        );
        // The owner's approval is untouched.
        assert_eq!(
            sign_in(&store, "owner-new", "owner@corp.example").await,
            MoveOutcome::Linked
        );
    }

    /// Claude and Codex accounts and chats are filed under the first subject.
    #[tokio::test]
    async fn the_first_subject_survives_several_moves_and_the_way_back() {
        let (_directory, store, member) = approved().await;
        let first = async |identity| store.first_subject(identity).await.unwrap();
        assert_eq!(first(browser("ana-old")).await, None);
        assert_eq!(first(at(NEW, "ana-new")).await, None);
        sign_in(&store, "ana-new", "ana@corp.example").await;
        assert_eq!(first(at(NEW, "ana-new")).await.as_deref(), Some("ana-old"));

        let third = "https://third.example.test";
        store
            .approve_identity_moves(
                MoveRequest {
                    to_issuer: third.into(),
                    known: vec![KnownInboundIdentity {
                        issuer: NEW.into(),
                        ..known("ana-new", "ana@corp.example")
                    }],
                    ..everyone(Vec::new())
                },
                true,
            )
            .await
            .unwrap();
        store
            .use_identity_move(at(third, "ana-3"), "ana@corp.example".into())
            .await
            .unwrap();
        assert_eq!(principal(&store, at(third, "ana-3")).await.unwrap(), member);
        assert_eq!(first(at(third, "ana-3")).await.as_deref(), Some("ana-old"));

        // Back at the first login: nothing to approve, and still the same person.
        let back = store
            .approve_identity_moves(
                MoveRequest {
                    to_issuer: OLD.into(),
                    known: vec![KnownInboundIdentity {
                        issuer: third.into(),
                        ..known("ana-3", "ana@corp.example")
                    }],
                    ..everyone(Vec::new())
                },
                true,
            )
            .await
            .unwrap();
        assert_eq!(back, MovePlan::default());
        assert_eq!(first(browser("ana-old")).await, None);
    }

    /// Suspended or removed, and nothing says at which address. Left alone they
    /// would come back as somebody new.
    #[tokio::test]
    async fn a_blocked_person_without_an_address_stops_the_move() {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        store
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
            )
            .await
            .unwrap();
        let request = || everyone(vec![known("owner-subject", "owner@corp.example")]);
        let plan = store.approve_identity_moves(request(), true).await.unwrap();
        assert!(plan.is_blocked());
        assert_eq!(plan.blocked_without_address, [ana.clone()]);
        assert_eq!(plan.without_address, Vec::<String>::new());
        assert_eq!(
            sign_in(&store, "owner-new", "owner@corp.example").await,
            MoveOutcome::NotExpected
        );
        for settle in [true, false] {
            let mut request = request();
            if settle {
                request.skipped = vec![ana.clone()];
            }
            // A later run does not ask again.
            let plan = store.approve_identity_moves(request, true).await.unwrap();
            assert!(!plan.is_blocked(), "{plan:?}");
        }
    }

    /// Being out of one Team is not being out of Labby.
    #[tokio::test]
    async fn only_people_without_any_active_membership_are_refused() {
        let (_directory, store, _) = fixture().await;
        join(&store, browser("ana")).await.unwrap();
        let refused = async || refusal(&store, browser("ana"), "ana@corp.example").await;
        assert_eq!(refused().await, None);
        for (change, expected) in [
            (
                "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
                Some(MoveRefusal::Blocked),
            ),
            (
                "INSERT INTO platform_administrators SELECT principal_id,'active',1,principal_id,1,1,NULL FROM principal_links WHERE subject='ana'",
                None,
            ),
            (
                "UPDATE platform_administrators SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
                Some(MoveRefusal::Blocked),
            ),
            (
                "UPDATE team_memberships SET status='active' WHERE principal_id LIKE 'team-member-%'",
                None,
            ),
        ] {
            store.execute_test_statement(change).await.unwrap();
            assert_eq!(refused().await, expected, "{change}");
        }
        // Somebody new is no concern of this.
        assert_eq!(
            refusal(&store, at(NEW, "somebody"), "someone@corp.example").await,
            None
        );
    }

    /// A protected route admits people to a Project and to no Team.
    #[tokio::test]
    async fn people_known_by_a_project_alone_are_refused_once_it_ends() {
        let (_directory, store, _) = fixture().await;
        store
            .provision_team_member(
                at(NEW, "route"),
                "first@corp.example".into(),
                "bootstrap-default".into(),
            )
            .await
            .unwrap();
        let refused = async || refusal(&store, at(NEW, "route"), "route@corp.example").await;
        assert_eq!(refused().await, None);
        for (change, expected) in [
            (
                "UPDATE project_memberships SET status='disabled' WHERE principal_id LIKE 'team-member-%'",
                Some(MoveRefusal::Blocked),
            ),
            (
                "UPDATE project_memberships SET status='active' WHERE principal_id LIKE 'team-member-%'",
                None,
            ),
        ] {
            store.execute_test_statement(change).await.unwrap();
            assert_eq!(refused().await, expected, "{change}");
            let again = refusal(&store, at(NEW, "route-2"), "first@corp.example").await;
            assert_eq!(again, expected, "a second account: {change}");
        }
    }

    /// The old login's own record says which address a Viewer has.
    #[tokio::test]
    async fn a_viewer_admitted_by_their_domain_moves_by_address() {
        let (_directory, store, _) = fixture().await;
        store
            .provision_team_viewer(browser("vic-old"), "bootstrap-default".into())
            .await
            .unwrap();
        let viewer = principal(&store, browser("vic-old")).await.unwrap();
        let plan = apply(&store, everyone(vec![known("vic-old", "vic@corp.example")])).await;
        assert_eq!(plan.moves[0].principal_id, viewer);
        assert_eq!(
            sign_in(&store, "vic-new", "vic@corp.example").await,
            MoveOutcome::Linked
        );
        assert_eq!(principal(&store, at(NEW, "vic-new")).await.unwrap(), viewer);
    }

    /// Agent accounts are filed under the bare subject, so the same one from
    /// another login would open somebody else's.
    #[tokio::test]
    async fn a_subject_that_belongs_to_somebody_at_another_login_is_refused() {
        let (_directory, store, _) = fixture().await;
        assert_eq!(
            refusal(&store, at(NEW, "owner-subject"), "someone@corp.example").await,
            Some(MoveRefusal::SubjectTaken)
        );
        // Unless it is that somebody.
        store
            .approve_identity_moves(
                everyone(vec![known("owner-subject", "owner@corp.example")]),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            sign_in(&store, "owner-subject", "owner@corp.example").await,
            MoveOutcome::Linked
        );
        assert_eq!(
            refusal(&store, at(NEW, "owner-subject"), "someone@corp.example").await,
            None
        );
    }

    /// Removing an allowed person has to reach the account waiting for them. Once
    /// they have it, their sign-in says who they are and an old address does not.
    #[tokio::test]
    async fn removing_an_address_reaches_only_the_account_that_waits_for_it() {
        for signed_in in [false, true] {
            let (_directory, store, _) = approved().await;
            if signed_in {
                sign_in(&store, "ana-new", "ana@corp.example").await;
            }
            for (address, reached) in [
                ("guest@corp.example", false),
                ("Ana@corp.example", !signed_in),
            ] {
                let outcome = store
                    .revoke_moving(NEW.into(), address.into(), "fp".into())
                    .await
                    .unwrap();
                assert_eq!(outcome.team_membership, reached);
                assert_eq!(outcome.project_membership, reached);
            }
            sign_in(&store, "ana-new", "ana@corp.example").await;
            assert_eq!(
                refusal(&store, at(NEW, "ana-new"), "ana@corp.example").await,
                (!signed_in).then_some(MoveRefusal::Blocked)
            );
        }
    }

    /// A wrong address gave the account to somebody else, who is signed in.
    #[tokio::test]
    async fn a_used_wrong_approval_can_be_put_right() {
        for joined_before in [false, true] {
            let (_directory, store, _) = fixture().await;
            let ana = join(&store, browser("ana-old")).await.unwrap();
            let own = if joined_before {
                Some(join(&store, at(NEW, "ben-new")).await.unwrap())
            } else {
                None
            };
            store
                .approve_identity_moves(only_named(&ana, "ben@corp.example"), true)
                .await
                .unwrap();
            assert_eq!(
                sign_in(&store, "ben-new", "ben@corp.example").await,
                MoveOutcome::Linked
            );
            assert_eq!(principal(&store, at(NEW, "ben-new")).await.unwrap(), ana);

            let right = || only_named(&ana, "ana@corp.example");
            let dry = store.approve_identity_moves(right(), false).await.unwrap();
            assert_eq!(dry.taken_back, [ana.clone()]);
            assert_eq!(principal(&store, at(NEW, "ben-new")).await.unwrap(), ana);
            let plan = store.approve_identity_moves(right(), true).await.unwrap();
            assert_eq!(plan, dry);
            assert_eq!(plan.signed_out, ["ben-new"]);

            assert_eq!(
                sign_in(&store, "ana-new", "ana@corp.example").await,
                MoveOutcome::Linked
            );
            assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), ana);
            // The other person gets what was theirs and nothing of hers.
            assert_eq!(
                sign_in(&store, "ben-new", "ben@corp.example").await,
                MoveOutcome::NotExpected
            );
            assert_eq!(
                refusal(&store, at(NEW, "ben-new"), "someone@corp.example").await,
                None
            );
            let ben = join(&store, at(NEW, "ben-new")).await.unwrap();
            assert_ne!(ben, ana);
            if let Some(own) = own {
                assert_eq!(ben, own);
            }
            assert_eq!(store.first_subject(at(NEW, "ben-new")).await.unwrap(), None);
            // Running it once more finds nothing left to put right.
            let again = store.approve_identity_moves(right(), true).await.unwrap();
            assert!(again.taken_back.is_empty(), "{again:?}");
        }
    }

    #[tokio::test]
    async fn leaving_someone_behind_takes_back_what_a_move_gave() {
        let (_directory, store, member) = approved().await;
        sign_in(&store, "ana-new", "ana@corp.example").await;
        let skip = MoveRequest {
            skipped: vec![member.clone()],
            ..everyone(Vec::new())
        };
        let plan = store.approve_identity_moves(skip, true).await.unwrap();
        assert_eq!(plan.taken_back, [member.clone()]);
        assert_ne!(join(&store, at(NEW, "ana-new")).await.unwrap(), member);
        assert_eq!(principal(&store, browser("ana-old")).await.unwrap(), member);
    }

    /// A sign-in a person already had at that login is theirs, whatever address
    /// an approval named.
    #[tokio::test]
    async fn going_back_to_an_earlier_login_never_costs_the_link_there() {
        let (_directory, store, member) = approved().await;
        sign_in(&store, "ana-new", "ana@corp.example").await;
        let back = |email: &str| MoveRequest {
            to_issuer: OLD.into(),
            ..only_named(&member, email)
        };
        for email in ["ana@corp.example", "other@corp.example"] {
            let plan = store
                .approve_identity_moves(back(email), true)
                .await
                .unwrap();
            assert!(plan.taken_back.is_empty(), "{plan:?}");
            assert_eq!(
                store
                    .use_identity_move(browser("ana-old"), email.into())
                    .await
                    .unwrap(),
                MoveOutcome::AlreadyLinked
            );
            assert_eq!(principal(&store, browser("ana-old")).await.unwrap(), member);
            assert_eq!(
                store
                    .first_subject(browser("ana-old"))
                    .await
                    .unwrap()
                    .as_deref()
                    .unwrap_or("ana-old"),
                "ana-old"
            );
        }
    }

    /// Someone who has two separate sign-ins filed work under each.
    #[tokio::test]
    async fn an_approval_for_a_known_sign_in_changes_nothing_about_its_work() {
        let (_directory, store, member) = approved().await;
        store
            .execute_test_statement(
                "INSERT INTO principal_links SELECT 'second',principal_id,'external','https://login.example.test','ana-own',NULL,'active',1,1,1,1 FROM principal_links WHERE subject='ana-old'",
            )
            .await
            .unwrap();
        store
            .approve_identity_moves(only_named(&member, "ana@corp.example"), true)
            .await
            .unwrap();
        assert_eq!(
            sign_in(&store, "ana-own", "ana@corp.example").await,
            MoveOutcome::AlreadyLinked
        );
        let first = store.first_subject(at(NEW, "ana-own")).await.unwrap();
        assert_eq!(first.as_deref().unwrap_or("ana-own"), "ana-own");
    }

    /// The address moved on to a new colleague, who never got an account.
    #[tokio::test]
    async fn an_address_two_people_had_is_never_guessed() {
        let (_directory, store, _) = fixture().await;
        let request = || {
            everyone(vec![
                known("owner-subject", "shared@corp.example"),
                known("without-account", "shared@corp.example"),
            ])
        };
        let plan = store.approve_identity_moves(request(), true).await.unwrap();
        assert!(plan.is_blocked());
        assert_eq!(plan.conflicts["shared@corp.example"], ["bootstrap-owner"]);
        let mut named = request();
        named.named = vec![("bootstrap-owner".into(), "shared@corp.example".into())];
        let plan = store.approve_identity_moves(named, true).await.unwrap();
        assert!(!plan.is_blocked());
        assert_eq!(plan.moves[0].verified_at, None);
    }

    /// One run after another must not quietly hand an address to someone else.
    #[tokio::test]
    async fn an_address_an_earlier_run_gave_away_is_a_conflict() {
        for used in [false, true] {
            let (_directory, store, member) = approved().await;
            if used {
                sign_in(&store, "ana-new", "ana@corp.example").await;
            }
            let plan = store
                .approve_identity_moves(only_named("bootstrap-owner", "ana@corp.example"), true)
                .await
                .unwrap();
            assert_eq!(
                plan.conflicts["ana@corp.example"],
                ["bootstrap-owner".to_owned(), member.clone()]
            );
            let mut settled = only_named("bootstrap-owner", "ana@corp.example");
            settled.skipped = vec![member];
            let plan = store.approve_identity_moves(settled, true).await.unwrap();
            assert!(!plan.is_blocked(), "{plan:?}");
        }
    }

    /// People who are signed in already keep what they have until their next
    /// sign-in, so that has to come.
    #[tokio::test]
    async fn people_who_already_arrived_are_signed_out_or_reported() {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        join(&store, at(NEW, "ana-new")).await.unwrap();
        let request = || MoveRequest {
            arrived: vec![KnownInboundIdentity {
                issuer: NEW.into(),
                ..known("ana-new", "ana@corp.example")
            }],
            ..only_named(&ana, "ana@corp.example")
        };
        let plan = store
            .approve_identity_moves(request(), false)
            .await
            .unwrap();
        assert!(!plan.is_blocked());
        assert_eq!(plan.signed_out, ["ana-new"]);
        store
            .execute_test_statement(
                "UPDATE team_memberships SET role='owner' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
            )
            .await
            .unwrap();
        let plan = store.approve_identity_moves(request(), true).await.unwrap();
        assert!(plan.is_blocked());
        assert_eq!(plan.conflicts["ana@corp.example"].len(), 2);
    }

    /// What an approval says never locks out someone who has an account.
    #[tokio::test]
    async fn an_established_person_is_let_in_as_themselves() {
        let (_directory, store, member) = approved().await;
        let own = join(&store, at(NEW, "ben-new")).await.unwrap();
        expire(&store).await;
        assert_eq!(
            sign_in(&store, "ben-new", "ana@corp.example").await,
            MoveOutcome::KeptOwnAccount
        );
        store
            .approve_identity_moves(only_named(&member, "ana@corp.example"), true)
            .await
            .unwrap();
        sign_in(&store, "ana-new", "ana@corp.example").await;
        assert_eq!(
            sign_in(&store, "ben-new", "ana@corp.example").await,
            MoveOutcome::KeptOwnAccount
        );
        assert_eq!(principal(&store, at(NEW, "ben-new")).await.unwrap(), own);
    }

    /// The same command again, say to add one more person, must not let a second
    /// sign-in with the address in, and must not hide who has to go.
    #[tokio::test]
    async fn approving_the_same_address_again_changes_nothing() {
        let (_directory, store, member) = approved().await;
        sign_in(&store, "ben-new", "ana@corp.example").await;
        let audits = count(&store, "access_audit").await;
        let again = apply(&store, only_named(&member, "Ana@corp.example")).await;
        assert_eq!(again.moves, []);
        assert_eq!(again.taken_back, Vec::<String>::new());
        assert!(again.approved_earlier.contains(&member), "{again:?}");
        assert_eq!(count(&store, "access_audit").await, audits);
        assert_eq!(
            sign_in(&store, "someone-else", "ana@corp.example").await,
            MoveOutcome::Refused(MoveRefusal::AlreadyUsed)
        );
        sign_in(&store, "ben-new", "ana@corp.example").await;
        let right = apply(&store, only_named(&member, "ana.b@corp.example")).await;
        assert_eq!(right.taken_back, [member.clone()]);
        assert_eq!(right.signed_out, ["ben-new"]);
    }

    /// The owner arrived before their move was approved and already made
    /// something, so the operator has to say which account to keep.
    #[tokio::test]
    async fn an_account_made_at_the_new_login_can_be_left_behind() {
        let (_directory, store, _) = fixture().await;
        let new = join(&store, at(NEW, "owner-new")).await.unwrap();
        store
            .execute_test_statement(
                "INSERT INTO dev_container_owner_quotas SELECT 'personal',principal_id,1,1,1 FROM principal_links WHERE subject='owner-new'",
            )
            .await
            .unwrap();
        let request = || MoveRequest {
            arrived: vec![KnownInboundIdentity {
                issuer: NEW.into(),
                ..known("owner-new", "owner@corp.example")
            }],
            ..only_named("bootstrap-owner", "owner@corp.example")
        };
        let plan = apply(&store, request()).await;
        assert_eq!(
            plan.conflicts["owner@corp.example"],
            ["bootstrap-owner".to_owned(), new.clone()]
        );
        let settled = MoveRequest {
            skipped: vec![new.clone()],
            ..request()
        };
        let plan = apply(&store, settled).await;
        assert!(!plan.is_blocked(), "{plan:?}");
        assert_eq!(plan.signed_out, ["owner-new"]);
        assert_eq!(
            sign_in(&store, "owner-new", "owner@corp.example").await,
            MoveOutcome::Linked
        );
        assert_eq!(
            principal(&store, at(NEW, "owner-new")).await.unwrap(),
            "bootstrap-owner"
        );
        // Undone, the other account is back as it was.
        apply(&store, skipped("bootstrap-owner")).await;
        assert_eq!(principal(&store, at(NEW, "owner-new")).await.unwrap(), new);
    }

    /// Usually the administrator tries a new login first, and is admitted there
    /// as an administrator before their own account was approved.
    #[tokio::test]
    async fn an_administrators_account_made_by_mistake_gives_way_to_their_own() {
        let (_directory, store, _) = fixture().await;
        store
            .provision_allowlisted(
                at(NEW, "owner-new"),
                "owner@corp.example".into(),
                AllowedUserRole::Admin,
                AllowlistAdmission::ConfiguredAdminEmail,
            )
            .await
            .unwrap();
        let request = MoveRequest {
            arrived: vec![KnownInboundIdentity {
                issuer: NEW.into(),
                ..known("owner-new", "owner@corp.example")
            }],
            ..only_named("bootstrap-owner", "owner@corp.example")
        };
        let plan = apply(&store, request).await;
        assert!(!plan.is_blocked(), "{plan:?}");
        assert_eq!(plan.signed_out, ["owner-new"]);
        assert_eq!(
            sign_in(&store, "owner-new", "owner@corp.example").await,
            MoveOutcome::Linked
        );
        assert_eq!(
            principal(&store, at(NEW, "owner-new")).await.unwrap(),
            "bootstrap-owner"
        );
    }

    /// Whoever suspended the replaced account meant it.
    #[tokio::test]
    async fn taking_a_move_back_does_not_lift_a_suspension() {
        for (status, after) in [
            ("disabled", None),
            ("suspended", Some(MoveRefusal::Blocked)),
        ] {
            let (_directory, store, _) = fixture().await;
            let ana = join(&store, browser("ana-old")).await.unwrap();
            join(&store, at(NEW, "ben-new")).await.unwrap();
            apply(&store, only_named(&ana, "ben@corp.example")).await;
            sign_in(&store, "ben-new", "ben@corp.example").await;
            store
                .execute_test_statement(match status {
                    "suspended" => {
                        "UPDATE principals SET status='suspended' WHERE status='disabled'"
                    }
                    _ => "SELECT 1",
                })
                .await
                .unwrap();
            apply(&store, only_named(&ana, "ana@corp.example")).await;
            assert_eq!(
                refusal(&store, at(NEW, "ben-new"), "ben@corp.example").await,
                after,
                "{status}"
            );
        }
    }

    /// Taking back a move in the middle must not cut people off from what is
    /// filed under their first sign-in, nor break the logins that came later.
    #[tokio::test]
    async fn a_move_taken_back_leaves_the_later_ones_whole() {
        let (_directory, store, member) = approved().await;
        sign_in(&store, "ana-new", "ana@corp.example").await;
        let third = "https://third.example.test";
        let to_third = || MoveRequest {
            to_issuer: third.into(),
            ..everyone(vec![KnownInboundIdentity {
                issuer: NEW.into(),
                ..known("ana-new", "ana@corp.example")
            }])
        };
        apply(&store, to_third()).await;
        store
            .use_identity_move(at(third, "ana-3"), "ana@corp.example".into())
            .await
            .unwrap();

        let back = apply(&store, only_named(&member, "ana.b@corp.example")).await;
        assert_eq!(back.taken_back, [member.clone()]);
        sign_in(&store, "ana-newer", "ana.b@corp.example").await;
        for identity in [at(third, "ana-3"), at(NEW, "ana-newer")] {
            assert_eq!(
                store.first_subject(identity).await.unwrap().as_deref(),
                Some("ana-old")
            );
        }
        store
            .use_identity_move(at(third, "ana-3"), "ana@corp.example".into())
            .await
            .unwrap();
        apply(&store, to_third()).await;
    }

    const SUSPEND_MEMBERS: &str =
        "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'";

    /// Where anyone can have an account, making another one is no way back in.
    #[tokio::test]
    async fn a_suspended_person_does_not_get_in_with_a_second_sign_in() {
        let (_directory, store, _) = fixture().await;
        join(&store, at(NEW, "ana")).await.unwrap();
        assert_eq!(
            refusal(&store, at(NEW, "ana"), "ana@corp.example").await,
            None
        );
        assert_eq!(
            refusal(&store, at(NEW, "ana-2"), "ana@corp.example").await,
            None
        );
        store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
        for (address, expected) in [
            ("ana@corp.example", Some(MoveRefusal::Blocked)),
            ("Ana+again@corp.example", Some(MoveRefusal::Blocked)),
            ("anabel@corp.example", None),
        ] {
            assert_eq!(
                refusal(&store, at(NEW, "ana-2"), address).await,
                expected,
                "{address}"
            );
        }
    }

    /// The address went to a new colleague, and only the operator can know.
    #[tokio::test]
    async fn leaving_a_suspended_account_behind_frees_its_address() {
        let (_directory, store, _) = fixture().await;
        let carl = join(&store, at(NEW, "carl")).await.unwrap();
        refusal(&store, at(NEW, "carl"), "carl@corp.example").await;
        store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
        let hire = async || refusal(&store, at(NEW, "hire"), "carl@corp.example").await;
        assert_eq!(hire().await, Some(MoveRefusal::Blocked));
        let plan = apply(&store, skipped(&carl)).await;
        assert!(!plan.is_blocked(), "{plan:?}");
        assert_eq!(hire().await, None);
        // The account itself stays suspended.
        assert_eq!(
            refusal(&store, at(NEW, "carl"), "carl@corp.example").await,
            Some(MoveRefusal::Blocked)
        );
    }

    /// Nor is leaving them behind a way back in for those a move brought here.
    #[tokio::test]
    async fn a_suspended_account_left_behind_keeps_its_sign_in() {
        for joined_before in [false, true] {
            let (_directory, store, _) = fixture().await;
            let ana = join(&store, browser("ana-old")).await.unwrap();
            if joined_before {
                join(&store, at(NEW, "ana-new")).await.unwrap();
            }
            apply(&store, only_named(&ana, "ana@corp.example")).await;
            assert_eq!(
                sign_in(&store, "ana-new", "ana@corp.example").await,
                MoveOutcome::Linked
            );
            refusal(&store, at(NEW, "ana-new"), "ana@corp.example").await;
            store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
            let plan = apply(&store, skipped(&ana)).await;
            assert_eq!(plan.taken_back, Vec::<String>::new());
            assert_eq!(
                refusal(&store, at(NEW, "ana-new"), "ana@corp.example").await,
                Some(MoveRefusal::Blocked),
                "{joined_before}"
            );
            assert_eq!(
                refusal(&store, at(NEW, "hire"), "ana@corp.example").await,
                None
            );
        }
    }

    /// Going back to an earlier login, both of a person's sign-ins count.
    #[tokio::test]
    async fn leaving_a_suspended_account_behind_frees_its_address_at_an_earlier_login() {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, at(NEW, "ana")).await.unwrap();
        refusal(&store, at(NEW, "ana"), "ana@corp.example").await;
        store
            .execute_test_statement(
                "INSERT INTO principal_links SELECT 'identity-move:9:0',principal_id,'external','https://other.example.test','ana-other',NULL,'active',1,1,1,1 FROM principal_links WHERE subject='ana'",
            )
            .await
            .unwrap();
        store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
        apply(&store, skipped(&ana)).await;
        assert_eq!(
            refusal(&store, at(NEW, "hire"), "ana@corp.example").await,
            None
        );
    }

    /// The account they are left behind with is no way into somebody else's.
    #[tokio::test]
    async fn a_suspended_person_does_not_take_what_their_old_address_gets() {
        let (_directory, store, _) = fixture().await;
        let hire = join(&store, browser("hire-old")).await.unwrap();
        let ana = join(&store, at(NEW, "ana")).await.unwrap();
        store
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana')",
            )
            .await
            .unwrap();
        let request = MoveRequest {
            skipped: vec![ana.clone()],
            ..only_named(&hire, "ana@corp.example")
        };
        assert!(!apply(&store, request).await.is_blocked());
        assert_eq!(
            sign_in(&store, "ana", "ana@corp.example").await,
            MoveOutcome::KeptOwnAccount
        );
        assert_eq!(
            refusal(&store, at(NEW, "ana"), "ana@corp.example").await,
            Some(MoveRefusal::Blocked)
        );
        assert_eq!(
            sign_in(&store, "hire-new", "ana@corp.example").await,
            MoveOutcome::Linked
        );
    }

    /// The approved address stands for the mailbox, before and after its use.
    #[tokio::test]
    async fn a_suspended_person_does_not_get_in_with_a_form_of_the_approved_address() {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
        apply(&store, only_named(&ana, "ana+work@corp.example")).await;
        let other = async || refusal(&store, at(NEW, "other"), "Ana+2@corp.example").await;
        assert_eq!(other().await, Some(MoveRefusal::Blocked));
        assert_eq!(
            sign_in(&store, "ana-new", "ana+work@corp.example").await,
            MoveOutcome::Linked
        );
        assert_eq!(other().await, Some(MoveRefusal::Blocked));
        // A later decision replaces it.
        apply(&store, only_named(&ana, "ana.b@corp.example")).await;
        assert_eq!(other().await, None);
    }

    /// Being refused is a sign-in too.
    #[tokio::test]
    async fn a_refused_person_is_known_by_the_address_they_came_with() {
        let (_directory, store, _) = fixture().await;
        join(&store, at(NEW, "ana")).await.unwrap();
        store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
        for subject in ["ana", "ana-2"] {
            assert_eq!(
                refusal(&store, at(NEW, subject), "ana@corp.example").await,
                Some(MoveRefusal::Blocked),
                "{subject}"
            );
        }
    }

    /// Somebody suspended before they signed in a second time.
    #[tokio::test]
    async fn an_account_is_known_by_its_address_from_the_start() {
        let (_directory, store, _) = fixture().await;
        join_as(&store, at(NEW, "ana"), "ana@corp.example")
            .await
            .unwrap();
        store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
        assert_eq!(
            refusal(&store, at(NEW, "ana-2"), "ana@corp.example").await,
            Some(MoveRefusal::Blocked)
        );
    }

    /// Upstream credentials and agent accounts are filed under the bare subject.
    #[tokio::test]
    async fn a_move_never_links_a_subject_that_is_somebody_elses() {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        apply(&store, only_named(&ana, "ana@corp.example")).await;
        assert_eq!(
            sign_in(&store, "owner-subject", "ana@corp.example").await,
            MoveOutcome::Refused(MoveRefusal::SubjectTaken)
        );
        // The approval is not used up.
        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            MoveOutcome::Linked
        );
    }

    /// What was noted about a sign-in goes with it to the approved account.
    #[tokio::test]
    async fn an_address_noted_before_a_move_follows_the_person() {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        join(&store, at(NEW, "ana-new")).await.unwrap();
        refusal(&store, at(NEW, "ana-new"), "ana.b@corp.example").await;
        apply(&store, only_named(&ana, "ana@corp.example")).await;
        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            MoveOutcome::Linked
        );
        let other = async || refusal(&store, at(NEW, "other"), "ana.b@corp.example").await;
        assert_eq!(other().await, None);
        store
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-old')",
            )
            .await
            .unwrap();
        assert_eq!(other().await, Some(MoveRefusal::Blocked));
    }

    /// The operator saw that this account has no address and went on, so what
    /// happens to it later is no reason to keep everybody else out.
    #[tokio::test]
    async fn an_account_the_operator_let_go_closes_the_login_to_nobody() {
        let (_directory, store, _) = fixture().await;
        let ben = join(&store, browser("ben-old")).await.unwrap();
        let listed = ["bootstrap-owner".to_owned(), ben];
        let plan = apply(&store, everyone(Vec::new())).await;
        assert_eq!(plan.without_address, listed);
        store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
        assert_eq!(
            refusal(&store, at(NEW, "new"), "new@corp.example").await,
            None
        );
        // They can still be named, so they are still listed.
        let plan = apply(&store, everyone(Vec::new())).await;
        assert!(!plan.is_blocked(), "{plan:?}");
        assert_eq!(plan.without_address, listed);
    }

    /// A gateway can come up with a new login without anybody running the move,
    /// and then nothing connects a suspended person to who arrives.
    #[tokio::test]
    async fn newcomers_wait_until_suspended_people_of_the_old_login_are_decided() {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        let ben = join(&store, at(NEW, "ben")).await.unwrap();
        let newcomer = async || refusal(&store, at(NEW, "new"), "new@corp.example").await;
        assert_eq!(newcomer().await, None);
        store
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-old')",
            )
            .await
            .unwrap();
        assert_eq!(newcomer().await, Some(MoveRefusal::Undecided));
        // Nobody who has an account here is affected.
        assert_eq!(
            refusal(&store, at(NEW, "ben"), "ben@corp.example").await,
            None
        );

        // The command says who it is about, also when the login is in use.
        let plan = apply(&store, everyone(Vec::new())).await;
        assert_eq!(plan.blocked_without_address, [ana.clone()]);
        assert_eq!(plan.without_address, ["bootstrap-owner"]);
        assert!(!plan.without_address.contains(&ben));
        apply(&store, only_named(&ana, "ana@corp.example")).await;
        assert_eq!(newcomer().await, None);
        // An approval that ran out still refuses that address, so it is still
        // a decision.
        expire(&store).await;
        assert_eq!(newcomer().await, None);
        assert!(!apply(&store, everyone(Vec::new())).await.is_blocked());
        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            MoveOutcome::Refused(MoveRefusal::Expired)
        );
    }

    /// What a later run says about one login is not about another, or somebody
    /// suspended could come back as new at the login they were expected at.
    #[tokio::test]
    async fn a_decision_for_one_login_leaves_the_others_as_they_were() {
        let (_directory, store, member) = approved().await;
        store.execute_test_statement(SUSPEND_MEMBERS).await.unwrap();
        let elsewhere = || MoveRequest {
            to_issuer: "https://third.example.test".into(),
            ..only_named(&member, "ana@corp.example")
        };
        assert!(!apply(&store, elsewhere()).await.is_blocked());
        let left_behind = MoveRequest {
            named: Vec::new(),
            skipped: vec![member.clone()],
            ..elsewhere()
        };
        apply(&store, left_behind).await;
        assert_eq!(
            refusal(&store, at(NEW, "other"), "ana@corp.example").await,
            Some(MoveRefusal::Blocked)
        );
        assert_eq!(
            sign_in(&store, "ana-new", "ana@corp.example").await,
            MoveOutcome::Linked
        );
    }

    /// Both addresses of a person with two old sign-ins are approved. Once the
    /// operator says which is theirs, the other opens nothing and locks nobody
    /// out.
    #[tokio::test]
    async fn naming_the_address_somebody_came_with_ends_their_other_approvals() {
        for other_used in [false, true] {
            let (_directory, store, _) = fixture().await;
            let ana = join(&store, browser("ana-old")).await.unwrap();
            also_signs_in_as_old(&store).await;
            let both = everyone(vec![
                known("ana-old", "ana@corp.example"),
                known("ana-old-2", "old@corp.example"),
            ]);
            assert_eq!(apply(&store, both).await.moves.len(), 2);
            sign_in(&store, "ana-new", "ana@corp.example").await;
            if other_used {
                assert_eq!(
                    sign_in(&store, "ben-new", "old@corp.example").await,
                    MoveOutcome::Linked
                );
            }
            let right = || only_named(&ana, "ana@corp.example");
            let plan = apply(&store, right()).await;
            assert_eq!(plan.taken_back.len(), usize::from(other_used), "{plan:?}");
            assert_eq!(
                sign_in(&store, "ben-new", "old@corp.example").await,
                MoveOutcome::NotExpected
            );
            assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), ana);
            assert_eq!(
                sign_in(&store, "someone-else", "ana@corp.example").await,
                MoveOutcome::Refused(MoveRefusal::AlreadyUsed)
            );
            // Every run also lists the owner, whose address nobody knows.
            let decisions = async || {
                count(
                    &store,
                    "access_audit WHERE action='access.identity_move.prepare'",
                )
                .await
            };
            let audits = decisions().await;
            apply(&store, right()).await;
            assert_eq!(decisions().await, audits);
        }
    }

    /// One person, two old sign-ins, one address: the latest usable one moves.
    #[tokio::test]
    async fn two_sign_ins_with_one_address_make_one_move() {
        let (_directory, store, _) = fixture().await;
        let ana = join(&store, browser("ana-old")).await.unwrap();
        also_signs_in_as_old(&store).await;
        let mut later = known("ana-old-2", "ana@corp.example");
        later.verified_at = 2;
        let plan = apply(
            &store,
            everyone(vec![later, known("ana-old", "ana@corp.example")]),
        )
        .await;
        assert_eq!(plan.moves.len(), 1, "{plan:?}");
        assert_eq!(plan.moves[0].verified_at, Some(2));
        sign_in(&store, "ana-new", "ana@corp.example").await;
        assert_eq!(principal(&store, at(NEW, "ana-new")).await.unwrap(), ana);
        assert_eq!(
            store
                .first_subject(at(NEW, "ana-new"))
                .await
                .unwrap()
                .as_deref(),
            Some("ana-old-2")
        );
    }

    #[tokio::test]
    async fn an_approval_lasts_thirty_days() {
        let (_directory, store, _) = approved().await;
        assert_eq!(
            count(
                &store,
                "access_audit WHERE action='access.identity_move.prepare'
                   AND metadata_json->>'$.expires_at'-occurred_at=2592000"
            )
            .await,
            2
        );
    }
}
