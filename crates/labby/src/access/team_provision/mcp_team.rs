//! Explicit host-selected admission for newly verified, allowlisted MCP Team
//! members. No external identity claim is a local Team or Project role.

use super::{AllowlistAdmission, TeamMemberProvisionOutcome, unix_now};
use crate::access::{
    bootstrap,
    error::{AccessStoreError, AccessStoreResult},
    identity_move,
    store::map_sqlite_error,
    team,
};
use labby_auth::{AllowedUserRole, Authenticator, PrincipalLink, VerifiedIdentity};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

// Both identifiers are generated only by this admission path. Manual Team
// grants use team-member-*; manual role changes transfer the grant out of this
// namespace, so a later allowlist removal cannot revoke the manual decision.
const PRINCIPAL_PREFIX: &str = "mcp-team-onboarded-";
const MEMBERSHIP_PREFIX: &str = "mcp-team-onboarding-";

/// The namespace is reserved for server-generated onboarding IDs, including
/// local testkit fixtures that otherwise accept caller-chosen principal IDs.
pub(in crate::access) fn reserved_principal_namespace(id: &str) -> bool {
    id.starts_with(PRINCIPAL_PREFIX)
}

pub(in crate::access) fn is_onboarded_principal(id: &str) -> bool {
    id.strip_prefix(PRINCIPAL_PREFIX).is_some_and(is_digest)
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn membership_id(organization: &str, team_id: &str, principal: &str) -> String {
    format!(
        "{MEMBERSHIP_PREFIX}{}",
        hex::encode(Sha256::digest(format!(
            "{organization}\0{team_id}\0{principal}"
        )))
    )
}

pub(in crate::access) fn provision(
    connection: &mut Connection,
    identity: &VerifiedIdentity,
    email: &str,
    team_id: &str,
    admitted_by: &AllowlistAdmission,
) -> AccessStoreResult<TeamMemberProvisionOutcome> {
    if identity.authenticator() != Authenticator::BrowserSession
        || !matches!(admitted_by, AllowlistAdmission::AllowlistEntry { .. })
    {
        return Err(AccessStoreError::NotAuthorized);
    }
    let PrincipalLink::External { issuer, subject } = identity.principal_link() else {
        return Err(AccessStoreError::NotAuthorized);
    };
    let now = unix_now()?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(map_sqlite_error)?;
    // No admission into another organization, suspended/deleted Team, or an
    // elevated inherited Project role. Re-check inside the same transaction.
    let organization = bootstrap::ORGANIZATION_ID;
    let team_available: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM groups g JOIN organizations o ON o.organization_id=g.organization_id
         WHERE g.group_id=?1 AND g.organization_id=?2 AND g.kind='team' AND g.status='active'
           AND o.status='active')
         AND NOT EXISTS(SELECT 1 FROM team_project_assignments
         WHERE team_id=?1 AND organization_id=?2 AND status='active' AND role IN ('owner','admin'))",
        params![team_id, organization], |row| row.get(0),
    ).map_err(map_sqlite_error)?;
    if !team_available {
        return Err(AccessStoreError::NotAuthorized);
    }
    let existing: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM principal_links WHERE link_kind='external' AND issuer=?1 AND subject=?2)",
        params![issuer, subject], |row| row.get(0),
    ).map_err(map_sqlite_error)?;
    if existing {
        // Even a suspended/revoked or manually linked account remains untouched.
        return Err(AccessStoreError::NotAuthorized);
    }
    // The same local sign-in refusal (including suspended previous account and
    // mailbox ownership) must still hold under the transaction, not merely
    // during OAuth or the browser's earlier check.
    if identity_move::sign_in_refusal(&tx, identity, email)?.is_some() {
        return Err(AccessStoreError::NotAuthorized);
    }
    // Use the complete canonical tuple, not the shortened diagnostic fingerprint.
    let mut digest = Sha256::new();
    digest.update(b"labby.mcp-team-onboarded.v1\0");
    digest.update((issuer.len() as u64).to_be_bytes());
    digest.update(issuer.as_bytes());
    digest.update(subject.as_bytes());
    let identity_hash = hex::encode(digest.finalize());
    let principal = format!("{PRINCIPAL_PREFIX}{identity_hash}");
    let link = format!("mcp-team-onboarded-link-{identity_hash}");
    tx.execute(
        "INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at) VALUES(?1,?2,'user','active',NULL,?3,?3)",
        params![principal,organization,now],
    ).map_err(map_sqlite_error)?;
    tx.execute(
        "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES(?1,?2,'external',?3,?4,NULL,'active',1,1,?5,?5)",
        params![link,principal,issuer,subject,now],
    ).map_err(map_sqlite_error)?;
    tx.execute(
        "INSERT INTO team_memberships(membership_id,organization_id,team_id,principal_id,role,status,membership_epoch,created_by,created_at,updated_at,revoked_at)
         VALUES(?1,?2,?3,?4,'member','active',1,?4,?5,?5,NULL)",
        params![membership_id(organization,team_id,&principal),organization,team_id,principal,now],
    ).map_err(map_sqlite_error)?;
    identity_move::remember_admitted_address(&tx, identity, email)?;
    record_change(
        &tx,
        organization,
        team_id,
        &principal,
        now,
        "access.mcp_team_onboarding.provision",
        admitted_by.audit_metadata(AllowedUserRole::Member),
    )?;
    tx.commit().map_err(map_sqlite_error)?;
    Ok(TeamMemberProvisionOutcome::Created)
}

pub(in crate::access) fn revoke(
    tx: &Transaction<'_>,
    organization: &str,
    principal: &str,
    revoked_by: &str,
    now: i64,
) -> AccessStoreResult<bool> {
    // Only the exact server-generated grant, still a Member. Never revoke a
    // manually promoted/demoted grant or another Team. The caller ends the
    // Initial Team, default Project, and platform grants.
    let candidate: Option<(String, String)> = tx
        .query_row(
            "SELECT membership_id,team_id FROM team_memberships
         WHERE organization_id=?1 AND principal_id=?2 AND role='member'
           AND status!='revoked' AND membership_id LIKE 'mcp-team-onboarding-%'",
            params![organization, principal],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(map_sqlite_error)?;
    let Some((id, team_id)) = candidate else {
        return Ok(false);
    };
    if id != membership_id(organization, &team_id, principal) {
        return Err(AccessStoreError::NotAuthorized);
    }
    let changed = tx.execute(
        "UPDATE team_memberships SET status='revoked',membership_epoch=membership_epoch+1,updated_at=?1,revoked_at=?1
         WHERE membership_id=?2 AND organization_id=?3 AND principal_id=?4 AND role='member' AND status!='revoked'",
        params![now,id,organization,principal],
    ).map_err(map_sqlite_error)?;
    if changed != 1 {
        return Err(AccessStoreError::NotAuthorized);
    }
    record_change(
        tx,
        organization,
        &team_id,
        principal,
        now,
        "access.mcp_team_onboarding.revoke",
        serde_json::json!({"revoked_by_fp":revoked_by}),
    )?;
    Ok(true)
}

fn record_change(
    tx: &Transaction<'_>,
    organization: &str,
    team_id: &str,
    principal: &str,
    now: i64,
    action: &str,
    metadata: serde_json::Value,
) -> AccessStoreResult<()> {
    let epoch = team::advance_team_membership_epoch(tx, organization, team_id, now)?;
    let revision = team::advance_global_revision(tx, now)?;
    let target = hex::encode(Sha256::digest(format!(
        "team_membership\0{team_id}\0{principal}"
    )));
    tx.execute(
        "INSERT INTO access_audit(event_id,occurred_at,correlation_id,actor_principal_id,organization_id,project_id,action,target_kind,target_fingerprint,decision,reason_code,policy_epoch,metadata_json)
         VALUES(?1,?2,NULL,?3,?4,NULL,?5,'team_membership',?6,'allow','host_selected_mcp_team',?7,?8)",
        params![format!("mcp-team-onboarding-{revision}-{}",&target[..16]), now, principal,organization,action,target,i64::try_from(epoch).map_err(|_|AccessStoreError::MalformedVocabulary)?,metadata.to_string()],
    ).map_err(map_sqlite_error)?;
    Ok(())
}

#[cfg(test)]
#[path = "mcp_team_tests.rs"]
mod tests;
