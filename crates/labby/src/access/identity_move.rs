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
use std::collections::BTreeMap;

use labby_auth::util::normalize_email;
use labby_auth::{PrincipalLink, VerifiedIdentity};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::error::{AccessStoreError, AccessStoreResult};
use super::store::{AccessStore, map_sqlite_error};

const APPROVE: &str = "access.identity_move.prepare";
const USE: &str = "access.identity_move.consume";

/// How long people have to sign in at the new login. Later sign-ins are refused
/// until the operator approves again: the address may have changed hands.
const APPROVAL_TTL_SECS: i64 = 30 * 24 * 60 * 60;

/// Someone the old login vouched for.
pub(crate) struct KnownPerson {
    pub issuer: String,
    pub subject: String,
    pub email: String,
    pub verified_at: i64,
}

pub(crate) struct MoveRequest {
    pub to_issuer: String,
    pub known: Vec<KnownPerson>,
    /// Principals whose address the operator gives, instead of the known one.
    pub named: Vec<(String, String)>,
    /// Principals to leave behind; the person starts with a new account.
    pub skipped: Vec<String>,
    /// Whether `known` is everyone the old login had, so that whoever is
    /// missing from it is worth reporting.
    pub complete: bool,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub(crate) struct PlannedMove {
    pub principal_id: String,
    pub email: String,
    /// A blocked account moves as well, so it stays blocked.
    pub blocked: bool,
}

/// What a move will do. Nothing is written while `is_blocked`.
#[derive(Debug, Default, Eq, PartialEq, Serialize)]
pub(crate) struct MovePlan {
    pub moves: Vec<PlannedMove>,
    /// Accounts without a known address. Their people would start again.
    pub without_address: Vec<String>,
    /// Addresses known to the old login that have no account to move.
    pub without_account: Vec<String>,
    /// Addresses that more than one account claims.
    pub conflicts: BTreeMap<String, Vec<String>>,
    /// Principals the operator named that have no sign-in to move.
    pub unknown_principals: Vec<String>,
}

impl MovePlan {
    pub(crate) fn is_blocked(&self) -> bool {
        !self.conflicts.is_empty() || !self.unknown_principals.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MoveOutcome {
    /// Nobody approved a move for this address.
    NotExpected,
    Linked,
    AlreadyLinked,
    Refused(MoveRefusal),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum MoveRefusal {
    #[error("the approval to move this account has expired; ask the operator to approve it again")]
    Expired,
    #[error("another sign-in with this address already took over the account; ask the operator")]
    AlreadyUsed,
    #[error("this sign-in already has another account that is in use; ask the operator")]
    AccountInUse,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    /// Orders approvals: a later run replaces what an earlier one said about
    /// the same source link.
    run: i64,
    source_link_id: String,
    to_issuer: String,
    expires_at: i64,
}

/// Holds for approval `a` until a later run says something else about the same
/// source link.
const LATEST: &str = "NOT EXISTS (SELECT 1 FROM access_audit b WHERE b.action=?1
    AND b.metadata_json->>'$.source_link_id'=a.metadata_json->>'$.source_link_id'
    AND b.metadata_json->>'$.run'>a.metadata_json->>'$.run')";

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
    updated_at: i64,
}

fn person_fingerprint(issuer: &str, email: &str) -> String {
    let issuer = issuer.trim_end_matches('/');
    let email = normalize_email(email);
    hex::encode(Sha256::digest(
        format!("labby.identity-move.person.v1\0{issuer}\0{email}").as_bytes(),
    ))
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

fn source_links(connection: &Connection, to_issuer: &str) -> AccessStoreResult<Vec<SourceLink>> {
    let mut statement = connection
        .prepare(
            "SELECT l.link_id,l.principal_id,p.organization_id,l.issuer,l.subject,
                    l.status='active' AND p.status='active',l.updated_at
             FROM principal_links l JOIN principals p ON p.principal_id=l.principal_id
             WHERE l.link_kind='external' AND l.issuer<>?1 AND p.kind='user'
             ORDER BY l.principal_id,l.link_id",
        )
        .map_err(map_sqlite_error)?;
    statement
        .query_map([to_issuer], |row| {
            Ok(SourceLink {
                link_id: row.get(0)?,
                principal_id: row.get(1)?,
                organization_id: row.get(2)?,
                issuer: row.get(3)?,
                subject: row.get(4)?,
                active: row.get(5)?,
                updated_at: row.get(6)?,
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
    let links = source_links(&transaction, &request.to_issuer)?;
    let settled = settled_principals(&transaction, &request.to_issuer)?;
    let is_overridden = |principal: &str| {
        request.skipped.iter().any(|skipped| skipped == principal)
            || request.named.iter().any(|(named, _)| named == principal)
    };
    let mut plan = MovePlan::default();
    // One source link for each address, so one sign-in gets one account.
    let mut chosen: BTreeMap<String, (&SourceLink, i64)> = BTreeMap::new();
    for person in &request.known {
        let Some(link) = links
            .iter()
            .find(|link| link.issuer == person.issuer && link.subject == person.subject)
        else {
            if !has_link(&transaction, &person.issuer, &person.subject)? {
                plan.without_account.push(normalize_email(&person.email));
            }
            continue;
        };
        if is_overridden(&link.principal_id) || settled.contains(&link.principal_id) {
            continue;
        }
        choose(
            &mut chosen,
            &mut plan,
            &person.email,
            link,
            person.verified_at,
        );
    }
    for (principal, email) in &request.named {
        match latest_link(&links, principal) {
            Some(link) => choose(&mut chosen, &mut plan, email, link, i64::MAX),
            None => plan.unknown_principals.push(principal.clone()),
        }
    }
    for principal in &request.skipped {
        if latest_link(&links, principal).is_none() {
            plan.unknown_principals.push(principal.clone());
        }
    }
    if request.complete {
        let approved = approved_principals(&transaction, &request.to_issuer)?;
        for link in &links {
            if !is_overridden(&link.principal_id)
                && !approved.contains(&link.principal_id)
                && !settled.contains(&link.principal_id)
                && !chosen
                    .values()
                    .any(|(moved, _)| moved.principal_id == link.principal_id)
                && !plan
                    .conflicts
                    .values()
                    .any(|principals| principals.contains(&link.principal_id))
                && !plan.without_address.contains(&link.principal_id)
            {
                plan.without_address.push(link.principal_id.clone());
            }
        }
    }
    plan.moves = chosen
        .iter()
        .map(|(email, (link, _))| PlannedMove {
            principal_id: link.principal_id.clone(),
            email: email.clone(),
            blocked: !link.active,
        })
        .collect();
    if !apply || plan.is_blocked() {
        return Ok(plan);
    }
    let run = next_revision(&transaction)?;
    for (index, (email, (link, _))) in chosen.iter().enumerate() {
        let fingerprint = person_fingerprint(&request.to_issuer, email);
        let approval = approval(&transaction, run, link, &request.to_issuer)?;
        record_approval(&transaction, index, link, "allow", &fingerprint, &approval)?;
    }
    let skipped = links.iter().filter(|link| {
        // Everything an earlier run said about this account, whichever of its
        // links it was about, unless this run approves that link again.
        is_overridden(&link.principal_id)
            && !chosen
                .values()
                .any(|(moved, _)| moved.link_id == link.link_id)
    });
    for (index, link) in skipped.enumerate() {
        let fingerprint = hex::encode(Sha256::digest(&link.link_id));
        let approval = approval(&transaction, run, link, &request.to_issuer)?;
        let index = chosen.len() + index;
        record_approval(&transaction, index, link, "deny", &fingerprint, &approval)?;
    }
    transaction.commit().map_err(map_sqlite_error)?;
    Ok(plan)
}

/// Pick `link` for `email`, or note that two accounts claim the address.
fn choose<'a>(
    chosen: &mut BTreeMap<String, (&'a SourceLink, i64)>,
    plan: &mut MovePlan,
    email: &str,
    link: &'a SourceLink,
    verified_at: i64,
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
) -> AccessStoreResult<Vec<String>> {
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

/// Principals an earlier run approved for `issuer`, while that still counts.
fn approved_principals(
    transaction: &Transaction<'_>,
    issuer: &str,
) -> AccessStoreResult<Vec<String>> {
    let mut statement = transaction
        .prepare(&format!(
            "SELECT l.principal_id FROM access_audit a
             JOIN principal_links l ON l.link_id=a.metadata_json->>'$.source_link_id'
             WHERE a.action=?1 AND a.decision='allow' AND a.metadata_json->>'$.to_issuer'=?2
               AND a.metadata_json->>'$.expires_at'>unixepoch() AND {LATEST}"
        ))
        .map_err(map_sqlite_error)?;
    statement
        .query_map([APPROVE, issuer], |row| row.get(0))
        .map_err(map_sqlite_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(map_sqlite_error)
}

fn has_link(transaction: &Transaction<'_>, issuer: &str, subject: &str) -> AccessStoreResult<bool> {
    transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM principal_links
             WHERE link_kind='external' AND issuer=?1 AND subject=?2)",
            [issuer, subject],
            |row| row.get(0),
        )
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
        fingerprint,
        approval,
    )
}

fn record(
    transaction: &Transaction<'_>,
    event_id: &str,
    action: &str,
    link: &SourceLink,
    decision: &str,
    fingerprint: &str,
    metadata: &impl Serialize,
) -> AccessStoreResult<()> {
    let metadata =
        serde_json::to_string(metadata).map_err(|_| AccessStoreError::MalformedVocabulary)?;
    transaction
        .execute(
            "INSERT INTO access_audit(event_id,occurred_at,actor_principal_id,organization_id,
                action,target_kind,target_fingerprint,decision,reason_code,policy_epoch,metadata_json)
             SELECT ?1,unixepoch(),?2,?3,?4,'principal_link',?5,?6,'explicit_operator_approval',
                policy_epoch,?7 FROM organizations WHERE organization_id=?3",
            params![
                event_id,
                link.principal_id,
                link.organization_id,
                action,
                fingerprint,
                decision,
                metadata
            ],
        )
        .map_err(map_sqlite_error)
        .map(drop)
}

fn from_json<T: serde::de::DeserializeOwned>(metadata: &str) -> AccessStoreResult<T> {
    serde_json::from_str(metadata).map_err(|_| AccessStoreError::MalformedVocabulary)
}

/// The approval in force for an address: its latest one that no later run
/// replaced for the same source link.
fn approval_in_force(
    transaction: &Transaction<'_>,
    fingerprint: &str,
) -> AccessStoreResult<Option<(String, Approval)>> {
    transaction
        .query_row(
            &format!(
                "SELECT a.event_id,a.metadata_json FROM access_audit a
                 WHERE a.action=?1 AND a.decision='allow' AND a.target_fingerprint=?2 AND {LATEST}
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
    let source = source_links(&transaction, issuer)?
        .into_iter()
        .find(|link| link.link_id == approval.source_link_id)
        .ok_or(AccessStoreError::MalformedVocabulary)?;
    let existing: Option<(String, String)> = transaction
        .query_row(
            "SELECT link_id,principal_id FROM principal_links
             WHERE link_kind='external' AND issuer=?1 AND subject=?2",
            [issuer, subject],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(map_sqlite_error)?;
    let use_id = approval_id.replacen("prepare", "consume", 1);
    let used: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM access_audit WHERE event_id=?1)",
            [&use_id],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    let (link_id, outcome) = match existing {
        Some((_, principal)) if principal == source.principal_id && used => {
            return Ok(MoveOutcome::AlreadyLinked);
        }
        Some((link_id, principal)) if principal == source.principal_id => {
            (link_id, MoveOutcome::AlreadyLinked)
        }
        _ if used => return Ok(MoveOutcome::Refused(MoveRefusal::AlreadyUsed)),
        _ if approval.expires_at <= unix_now(&transaction)? => {
            return Ok(MoveOutcome::Refused(MoveRefusal::Expired));
        }
        Some((link_id, principal)) => {
            if !take_over_link(&transaction, &link_id, &principal, &source)? {
                return Ok(MoveOutcome::Refused(MoveRefusal::AccountInUse));
            }
            (link_id, MoveOutcome::Linked)
        }
        None => {
            let link_id = approval_id.replacen("-prepare", "", 1);
            transaction
                .execute(
                    "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,
                        credential_id,status,verification_generation,link_generation,created_at,updated_at)
                     SELECT ?1,principal_id,'external',?2,?3,NULL,status,1,1,unixepoch(),unixepoch()
                     FROM principal_links WHERE link_id=?4",
                    [&link_id, issuer, subject, &source.link_id],
                )
                .map_err(map_sqlite_error)?;
            (link_id, MoveOutcome::Linked)
        }
    };
    let first_link_id =
        first_link(&transaction, &source.link_id)?.unwrap_or_else(|| source.link_id.clone());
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
        &fingerprint,
        &metadata,
    )?;
    next_revision(&transaction)?;
    transaction.commit().map_err(map_sqlite_error)?;
    Ok(outcome)
}

/// Point the link of an account that automatic admission made for this person
/// at the approved one, and retire that account. `false` when it is any other
/// account, or one that someone already changed or relies on.
fn take_over_link(
    transaction: &Transaction<'_>,
    link_id: &str,
    principal: &str,
    source: &SourceLink,
) -> AccessStoreResult<bool> {
    let replaceable: bool = transaction
        .query_row(
            "SELECT p.principal_id LIKE 'team-member-%' AND l.link_id LIKE 'team-link-%'
                AND p.status='active' AND l.status='active'
                AND (SELECT count(*) FROM principal_links WHERE principal_id=p.principal_id)=1
                AND NOT EXISTS(SELECT 1 FROM team_memberships m
                  WHERE m.principal_id=p.principal_id AND (m.role='owner' OR m.status<>'active'))
                AND NOT EXISTS(SELECT 1 FROM project_memberships m
                  WHERE m.principal_id=p.principal_id AND (m.role='owner' OR m.status<>'active'))
             FROM principals p JOIN principal_links l ON l.principal_id=p.principal_id
             WHERE p.principal_id=?1 AND l.link_id=?2",
            [principal, link_id],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    if !replaceable {
        return Ok(false);
    }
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
    Ok(true)
}

/// The link a moved link goes back to, through every move.
fn first_link(connection: &Connection, link_id: &str) -> AccessStoreResult<Option<String>> {
    connection
        .query_row(
            "SELECT metadata_json FROM access_audit
             WHERE action=?1 AND metadata_json->>'$.link_id'=?2
             ORDER BY metadata_json->>'$.run' LIMIT 1",
            [USE, link_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(map_sqlite_error)?
        .map(|metadata| Ok(from_json::<Use>(&metadata)?.first_link_id))
        .transpose()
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

    fn known(subject: &str, email: &str) -> KnownPerson {
        KnownPerson {
            issuer: OLD.into(),
            subject: subject.into(),
            email: email.into(),
            verified_at: 1,
        }
    }

    fn everyone(known: Vec<KnownPerson>) -> MoveRequest {
        MoveRequest {
            to_issuer: NEW.into(),
            known,
            named: Vec::new(),
            skipped: Vec::new(),
            complete: true,
        }
    }

    fn only_named(principal: &str, email: &str) -> MoveRequest {
        MoveRequest {
            named: vec![(principal.into(), email.into())],
            complete: false,
            ..everyone(Vec::new())
        }
    }

    async fn join(store: &AccessStore, identity: VerifiedIdentity) -> AccessStoreResult<String> {
        store
            .provision_allowlisted(
                identity.clone(),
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
        assert_eq!(again, MovePlan::default());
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
                assert!(join(&store, at(NEW, "ana-new")).await.is_err(), "{block}");
                assert!(principal(&store, at(NEW, "ana-new")).await.is_err());
                assert_eq!(count(&store, "principals").await, 2);
            }
        }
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
        let (left, right) = tokio::join!(
            store.use_identity_move(at(NEW, "ana-new"), "ana@corp.example".into()),
            store.use_identity_move(at(NEW, "ana-new"), "ana@corp.example".into())
        );
        let outcomes = [left, right];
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
                MoveOutcome::Refused(MoveRefusal::AccountInUse),
            ),
            (
                "UPDATE principals SET status='suspended' WHERE principal_id IN (SELECT principal_id FROM principal_links WHERE subject='ana-new')",
                MoveOutcome::Refused(MoveRefusal::AccountInUse),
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
            MoveOutcome::Refused(MoveRefusal::AccountInUse)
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
        skip.complete = false;
        skip.skipped = vec![member];
        assert!(
            store
                .approve_identity_moves(skip, true)
                .await
                .unwrap()
                .moves
                .is_empty()
        );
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
                    known: vec![KnownPerson {
                        issuer: NEW.into(),
                        ..known("ana-new", "ana@corp.example")
                    }],
                    complete: false,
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
                    known: vec![KnownPerson {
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
}
