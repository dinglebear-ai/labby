use labby_auth::{PrincipalLink, VerifiedIdentity};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use super::error::{AccessStoreError, AccessStoreResult};

pub(super) const ORGANIZATION_ID: &str = "bootstrap-local";
pub(super) const PRINCIPAL_ID: &str = "bootstrap-owner";
pub(super) const PROJECT_ID: &str = "bootstrap-default";
pub(super) const LINK_ID: &str = "bootstrap-owner-link";
pub(super) const MEMBERSHIP_ID: &str = "bootstrap-owner-membership";
pub(super) const AUDIT_ID: &str = "bootstrap-owner-audit";
const MAX_DISPLAY_NAME_LENGTH: usize = 128;

#[derive(Clone, Debug)]
pub struct BootstrapOwnerInput {
    identity: VerifiedIdentity,
    email: Option<String>,
    organization_name: String,
    project_name: String,
}

impl BootstrapOwnerInput {
    pub fn new(
        identity: VerifiedIdentity,
        organization_name: impl Into<String>,
        project_name: impl Into<String>,
    ) -> AccessStoreResult<Self> {
        let organization_name = organization_name.into().trim().to_owned();
        let project_name = project_name.into().trim().to_owned();
        if !valid_display_name(&organization_name) || !valid_display_name(&project_name) {
            return Err(AccessStoreError::InvalidBootstrapInput);
        }
        Ok(Self {
            identity,
            email: None,
            organization_name,
            project_name,
        })
    }

    /// The address the login verified for the owner.
    #[must_use]
    pub fn with_email(mut self, email: Option<&str>) -> Self {
        self.email = email.map(ToOwned::to_owned);
        self
    }
}

fn valid_display_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_DISPLAY_NAME_LENGTH
        && !value.chars().any(char::is_control)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BootstrapOutcome {
    Created,
    AlreadyApplied,
}

pub(super) fn bootstrap_owner(
    connection: &mut Connection,
    input: &BootstrapOwnerInput,
) -> AccessStoreResult<BootstrapOutcome> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(super::store::map_sqlite_error)?;
    let (generation, stored_fingerprint, global_revision): (i64, Option<String>, i64) = transaction.query_row(
        "SELECT bootstrap_generation, bootstrap_identity_fingerprint, global_revision FROM access_metadata WHERE singleton=1", [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map_err(super::store::map_sqlite_error)?;
    let fingerprint = input.identity.safe_fingerprint();
    if generation == 1 {
        super::integrity::validate_bootstrap_state(&transaction, generation)?;
        if stored_fingerprint.as_deref() == Some(&fingerprint)
            && existing_state_matches(&transaction, input)?
        {
            transaction
                .commit()
                .map_err(super::store::map_sqlite_error)?;
            return Ok(BootstrapOutcome::AlreadyApplied);
        }
        return Err(AccessStoreError::BootstrapConflict);
    }
    if generation != 0
        || stored_fingerprint.is_some()
        || global_revision != 0
        || any_business_state(&transaction)?
    {
        return Err(AccessStoreError::BootstrapConflict);
    }
    let now = unix_now()?;
    seed_bootstrap_owner(
        &transaction,
        &BootstrapSeed {
            organization_name: &input.organization_name,
            project_name: &input.project_name,
            link: input.identity.principal_link(),
            verification_generation: i64::try_from(VerifiedIdentity::VERIFICATION_SCHEMA_VERSION)
                .map_err(|_| AccessStoreError::InvalidBootstrapInput)?,
            link_generation: i64::try_from(VerifiedIdentity::LINK_SCHEMA_VERSION)
                .map_err(|_| AccessStoreError::InvalidBootstrapInput)?,
            identity_fingerprint: &fingerprint,
            now,
        },
        |_| Ok(()),
    )?;
    if let Some(email) = &input.email {
        super::identity_move::remember_admitted_address(&transaction, &input.identity, email)?;
    }
    transaction
        .commit()
        .map_err(super::store::map_sqlite_error)?;
    Ok(BootstrapOutcome::Created)
}

/// Values for the reserved owner-bootstrap rows.
pub(super) struct BootstrapSeed<'a> {
    pub(super) organization_name: &'a str,
    pub(super) project_name: &'a str,
    pub(super) link: &'a PrincipalLink,
    pub(super) verification_generation: i64,
    pub(super) link_generation: i64,
    pub(super) identity_fingerprint: &'a str,
    pub(super) now: i64,
}

/// The only writer of the reserved owner-bootstrap rows.
///
/// Both lifecycle entry points (browser owner bootstrap and proof consumption)
/// call this inside their own `IMMEDIATE` transaction after proving the store is
/// pristine. It inserts the reserved organization, owner principal, owner link,
/// default project, owner membership, and owner audit row, then flips
/// `access_metadata` with a compare-and-swap that requires a pristine
/// generation-0, revision-0 row and exactly one changed row. The
/// `seed_bootstrap_team_authority` trigger fires on that flip.
///
/// `extra` runs after the membership and before the audit row, so a caller can
/// add its own rows (proof bootstrap adds its loadout, credential, and
/// credential link) without a second writer of the reserved rows.
pub(super) fn seed_bootstrap_owner(
    transaction: &Transaction<'_>,
    seed: &BootstrapSeed<'_>,
    extra: impl FnOnce(&Transaction<'_>) -> AccessStoreResult<()>,
) -> AccessStoreResult<()> {
    let map = super::store::map_sqlite_error;
    let now = seed.now;
    transaction.execute("INSERT INTO organizations(organization_id,name,status,policy_epoch,created_at,updated_at) VALUES(?1,?2,'active',0,?3,?3)", params![ORGANIZATION_ID,seed.organization_name,now]).map_err(map)?;
    let owner_label = format!("{} owner", seed.organization_name.trim());
    transaction.execute("INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at) VALUES(?1,?2,'user','active',?3,?4,?4)", params![PRINCIPAL_ID,ORGANIZATION_ID,owner_label,now]).map_err(map)?;
    match seed.link {
        PrincipalLink::External { issuer, subject } => transaction.execute("INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES(?1,?2,'external',?3,?4,NULL,'active',?5,?6,?7,?7)", params![LINK_ID,PRINCIPAL_ID,issuer,subject,seed.verification_generation,seed.link_generation,now]),
        PrincipalLink::LocalCredential { credential_id } => transaction.execute("INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES(?1,?2,'local_credential',NULL,NULL,?3,'active',?4,?5,?6,?6)", params![LINK_ID,PRINCIPAL_ID,credential_id,seed.verification_generation,seed.link_generation,now]),
    }.map_err(map)?;
    transaction.execute("INSERT INTO projects(project_id,organization_id,name,status,project_policy_epoch,created_at,updated_at) VALUES(?1,?2,?3,'active',0,?4,?4)", params![PROJECT_ID,ORGANIZATION_ID,seed.project_name,now]).map_err(map)?;
    transaction.execute("INSERT INTO project_memberships(membership_id,organization_id,project_id,principal_id,role,status,created_by,created_at,updated_at) VALUES(?1,?2,?3,?4,'owner','active',?4,?5,?5)", params![MEMBERSHIP_ID,ORGANIZATION_ID,PROJECT_ID,PRINCIPAL_ID,now]).map_err(map)?;
    extra(transaction)?;
    transaction.execute("INSERT INTO access_audit(event_id,occurred_at,correlation_id,actor_principal_id,organization_id,project_id,action,target_kind,target_fingerprint,decision,reason_code,policy_epoch,metadata_json) VALUES(?1,?2,NULL,?3,?4,?5,'access.bootstrap_owner','project',?6,'allow','explicit_owner_bootstrap',0,'{}')", params![AUDIT_ID,now,PRINCIPAL_ID,ORGANIZATION_ID,PROJECT_ID,seed.identity_fingerprint]).map_err(map)?;
    let changed = transaction.execute("UPDATE access_metadata SET global_revision=global_revision+1, bootstrap_generation=1, bootstrap_identity_fingerprint=?1, updated_at=?2 WHERE singleton=1 AND bootstrap_generation=0 AND bootstrap_identity_fingerprint IS NULL AND global_revision=0", params![seed.identity_fingerprint,now]).map_err(map)?;
    if changed != 1 {
        return Err(AccessStoreError::BootstrapConflict);
    }
    Ok(())
}

fn any_business_state(connection: &Connection) -> AccessStoreResult<bool> {
    connection.query_row("SELECT EXISTS(SELECT 1 FROM organizations) OR EXISTS(SELECT 1 FROM principals) OR EXISTS(SELECT 1 FROM principal_links) OR EXISTS(SELECT 1 FROM projects) OR EXISTS(SELECT 1 FROM project_memberships) OR EXISTS(SELECT 1 FROM project_loadouts) OR EXISTS(SELECT 1 FROM platform_administrators) OR EXISTS(SELECT 1 FROM groups) OR EXISTS(SELECT 1 FROM team_memberships) OR EXISTS(SELECT 1 FROM access_audit)", [], |r| r.get(0)).map_err(super::store::map_sqlite_error)
}

fn existing_state_matches(
    connection: &Connection,
    input: &BootstrapOwnerInput,
) -> AccessStoreResult<bool> {
    let identity_matches = match input.identity.principal_link() {
        PrincipalLink::External { issuer, subject } => connection.query_row("SELECT count(*)=1 FROM principal_links WHERE link_id='bootstrap-owner-link' AND principal_id=?1 AND link_kind='external' AND issuer=?2 AND subject=?3 AND credential_id IS NULL AND status='active'", params![PRINCIPAL_ID,issuer,subject], |r| r.get(0)),
        PrincipalLink::LocalCredential { credential_id } => connection.query_row("SELECT count(*)=1 FROM principal_links WHERE link_id='bootstrap-owner-link' AND principal_id=?1 AND link_kind='local_credential' AND credential_id=?2 AND issuer IS NULL AND subject IS NULL AND status='active'", params![PRINCIPAL_ID,credential_id], |r| r.get(0)),
    }.map_err(super::store::map_sqlite_error)?;
    let shape: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM organizations WHERE organization_id=?1 AND name=?2 AND status='active') AND EXISTS(SELECT 1 FROM principals WHERE principal_id=?3 AND organization_id=?1 AND kind='user' AND status='active') AND EXISTS(SELECT 1 FROM projects WHERE project_id=?4 AND organization_id=?1 AND name=?5 AND status='active') AND EXISTS(SELECT 1 FROM project_memberships WHERE membership_id='bootstrap-owner-membership' AND organization_id=?1 AND project_id=?4 AND principal_id=?3 AND role='owner' AND status='active') AND EXISTS(SELECT 1 FROM platform_administrators WHERE principal_id=?3 AND status='active' AND authority_epoch=1 AND granted_by=?3) AND EXISTS(SELECT 1 FROM groups WHERE group_id='bootstrap-initial-team' AND organization_id=?1 AND kind='team' AND status='active') AND EXISTS(SELECT 1 FROM team_memberships WHERE membership_id='bootstrap-initial-team-owner' AND organization_id=?1 AND team_id='bootstrap-initial-team' AND principal_id=?3 AND role='owner' AND status='active') AND EXISTS(SELECT 1 FROM access_audit WHERE event_id='bootstrap-owner-audit' AND actor_principal_id=?3 AND organization_id=?1 AND project_id=?4 AND action='access.bootstrap_owner' AND decision='allow' AND reason_code='explicit_owner_bootstrap') AND EXISTS(SELECT 1 FROM access_audit WHERE event_id='bootstrap-platform-admin-audit' AND actor_principal_id=?3 AND organization_id=?1 AND action='access.platform_admin.bootstrap') AND EXISTS(SELECT 1 FROM access_audit WHERE event_id='bootstrap-initial-team-audit' AND actor_principal_id=?3 AND organization_id=?1 AND action='access.team.bootstrap')", params![ORGANIZATION_ID,input.organization_name,PRINCIPAL_ID,PROJECT_ID,input.project_name], |r| r.get(0)).map_err(super::store::map_sqlite_error)?;
    Ok(identity_matches && shape)
}

fn unix_now() -> AccessStoreResult<i64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .map_err(|e| AccessStoreError::Unavailable(e.to_string()))
}

#[cfg(test)]
mod tests;
