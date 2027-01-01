use labby_auth::{AllowedUserRole, PrincipalLink, VerifiedIdentity};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use super::error::{AccessStoreError, AccessStoreResult};
use super::store::map_sqlite_error;

/// How the ids of the accounts and links that admission makes start; what
/// follows is the same in both.
pub(super) const ADMITTED_PRINCIPAL: &str = "team-member-";
pub(super) const ADMITTED_LINK: &str = "team-link-";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TeamMemberProvisionOutcome {
    Created,
    AlreadyActive,
}

fn scoped_fingerprint(
    identity: &VerifiedIdentity,
    organization_id: &str,
    project_id: &str,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"labby.team-membership.v1\0");
    digest.update(identity.safe_fingerprint());
    digest.update(b"\0");
    digest.update(organization_id);
    digest.update(b"\0");
    digest.update(project_id);
    hex::encode(digest.finalize())
}

pub(super) fn provision(
    connection: &mut Connection,
    identity: &VerifiedIdentity,
    email: &str,
    project_id: &str,
) -> AccessStoreResult<TeamMemberProvisionOutcome> {
    provision_with_role(
        connection,
        identity,
        Some(email),
        project_id,
        InitialRole::Member,
    )
}

/// Viewers are admitted at Google only, where noted addresses are not used.
pub(super) fn provision_viewer(
    connection: &mut Connection,
    identity: &VerifiedIdentity,
    project_id: &str,
) -> AccessStoreResult<TeamMemberProvisionOutcome> {
    provision_with_role(connection, identity, None, project_id, InitialRole::Viewer)
}

pub(super) mod mcp_team;

const INITIAL_TEAM_ID: &str = "bootstrap-initial-team";

/// Who authorized an allowlist admission. Recorded on the
/// `access.allowlist.provision` audit row so a grant can be traced back to the
/// administrator who allowed the email, or to the deployment's configured
/// admin list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AllowlistAdmission {
    /// An allowlist row, identified by the fingerprint of the provider subject
    /// that added it. The raw subject is deliberately never stored here.
    AllowlistEntry { added_by_fingerprint: String },
    /// `LABBY_AUTH_ADMIN_EMAIL`; the deployment's configuration is the
    /// authority, so there is no administrator subject to record.
    ConfiguredAdminEmail,
}

impl AllowlistAdmission {
    fn audit_metadata(&self, role: AllowedUserRole) -> serde_json::Value {
        match self {
            Self::AllowlistEntry {
                added_by_fingerprint,
            } => serde_json::json!({
                "role": role.as_str(),
                "admitted_via": "allowlist",
                "added_by_fp": added_by_fingerprint,
            }),
            Self::ConfiguredAdminEmail => serde_json::json!({
                "role": role.as_str(),
                "admitted_via": "configured_admin_email",
            }),
        }
    }
}

/// Admit an allowlisted identity: a Principal (if missing), an Initial Team
/// membership, a default-Project membership, and for `Admin` a platform
/// administrator grant — one transaction, idempotent. Either an existing active
/// default-Project membership or an existing Initial Team membership (in any
/// status) means the identity was already admitted; nothing is upgraded and
/// `AlreadyActive` is returned.
pub(super) fn provision_allowlisted(
    connection: &mut Connection,
    identity: &VerifiedIdentity,
    email: &str,
    role: AllowedUserRole,
    admitted_by: AllowlistAdmission,
) -> AccessStoreResult<TeamMemberProvisionOutcome> {
    let project_id = super::bootstrap::PROJECT_ID;
    let now = unix_now()?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(map_sqlite_error)?;
    // An identity that already holds an Initial Team membership was admitted
    // before. Admitting it again must never rewrite that membership's role or
    // grant platform administration, so the gate runs before any write.
    if existing_initial_team_member(&transaction, identity)? {
        transaction.commit().map_err(map_sqlite_error)?;
        return Ok(TeamMemberProvisionOutcome::AlreadyActive);
    }
    let (outcome, principal_id, organization_id, organization_epoch) = provision_in_transaction(
        &transaction,
        identity,
        project_id,
        match role {
            AllowedUserRole::Member => InitialRole::Member,
            AllowedUserRole::Admin => InitialRole::Admin,
        },
        now,
    )?;
    if outcome == TeamMemberProvisionOutcome::AlreadyActive {
        // The helper wrote nothing on this path, so committing only releases
        // the transaction.
        transaction.commit().map_err(map_sqlite_error)?;
        return Ok(outcome);
    }
    transaction
        .execute(
            "INSERT INTO team_memberships(membership_id,organization_id,team_id,principal_id,role,status,membership_epoch,created_by,created_at,updated_at,revoked_at)
             VALUES(?1,?2,?3,?4,?5,'active',1,?4,?6,?6,NULL)",
            params![
                format!("team-member-{INITIAL_TEAM_ID}-{principal_id}"),
                organization_id,
                INITIAL_TEAM_ID,
                principal_id,
                role.as_str(),
                now
            ],
        )
        .map_err(map_sqlite_error)?;
    // Mirrors `team::advance_team_membership_epoch`: a missing or deleted team
    // must fail the whole admission rather than silently skip the epoch bump.
    let epoch_updates = transaction
        .execute(
            "UPDATE groups SET membership_epoch=membership_epoch+1,updated_at=?1
             WHERE organization_id=?2 AND group_id=?3 AND status!='deleted'",
            params![now, organization_id, INITIAL_TEAM_ID],
        )
        .map_err(map_sqlite_error)?;
    if epoch_updates != 1 {
        return Err(AccessStoreError::TeamUnavailable);
    }
    if role == AllowedUserRole::Admin {
        transaction
            .execute(
                "INSERT INTO platform_administrators(principal_id,status,authority_epoch,granted_by,created_at,updated_at,revoked_at)
                 VALUES(?1,'active',1,?1,?2,?2,NULL)
                 ON CONFLICT(principal_id) DO UPDATE SET status='active',authority_epoch=platform_administrators.authority_epoch+1,updated_at=excluded.updated_at,revoked_at=NULL",
                params![principal_id, now],
            )
            .map_err(map_sqlite_error)?;
    }
    let revision: i64 = transaction
        .query_row(
            "UPDATE access_metadata SET global_revision=global_revision+1,updated_at=?1
             WHERE singleton=1 RETURNING global_revision",
            [now],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    // Keyed by revision like `team::audit`, so a re-admission after a hard
    // delete never collides with the earlier admission's audit row.
    let target_fingerprint = hex::encode(Sha256::digest(format!(
        "team_membership\0{INITIAL_TEAM_ID}\0{principal_id}"
    )));
    transaction
        .execute(
            "INSERT INTO access_audit(event_id,occurred_at,correlation_id,actor_principal_id,organization_id,project_id,action,target_kind,target_fingerprint,decision,reason_code,policy_epoch,metadata_json)
             VALUES(?1,?2,NULL,?3,?4,?5,'access.allowlist.provision','team_membership',?6,'allow','allowlist_admission',?7,?8)",
            params![
                format!("allowlist-provision-{revision}-{}", &target_fingerprint[..16]),
                now,
                principal_id,
                organization_id,
                project_id,
                target_fingerprint,
                organization_epoch,
                admitted_by.audit_metadata(role).to_string()
            ],
        )
        .map_err(map_sqlite_error)?;
    super::identity_move::remember_admitted_address(&transaction, identity, email)?;
    transaction.commit().map_err(map_sqlite_error)?;
    Ok(TeamMemberProvisionOutcome::Created)
}

/// What allowlist removal revoked for one identity.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AllowlistRevocationOutcome {
    /// The Initial Team membership, or the automatic Member grant from MCP Team
    /// onboarding, is now `revoked`.
    pub team_membership: bool,
    /// The default-Project membership is now `disabled`.
    pub project_membership: bool,
    /// The platform administrator grant is now `revoked`.
    pub platform_administrator: bool,
}

impl AllowlistRevocationOutcome {
    pub const fn revoked_anything(self) -> bool {
        self.team_membership || self.project_membership || self.platform_administrator
    }
}

/// Revoke what allowlist admission granted: the Initial Team membership, the
/// default-Project membership, and platform administrator status — one
/// transaction, idempotent, audited. The Principal row and its identity link
/// are kept so history stays attributable, and re-admission through the
/// allowlist stays blocked by the revoked Initial Team membership. Team
/// `owner` authority is never touched: allowlist admission cannot grant it, so
/// it was granted elsewhere and is removed only through `access` actions.
pub(super) fn revoke_allowlisted(
    connection: &mut Connection,
    identity: &VerifiedIdentity,
    revoked_by_fingerprint: &str,
) -> AccessStoreResult<AllowlistRevocationOutcome> {
    let PrincipalLink::External { issuer, subject } = identity.principal_link() else {
        return Err(AccessStoreError::NotAuthorized);
    };
    revoke_sign_in(connection, issuer, subject, revoked_by_fingerprint)
}

pub(super) fn revoke_sign_in(
    connection: &mut Connection,
    issuer: &str,
    subject: &str,
    revoked_by_fingerprint: &str,
) -> AccessStoreResult<AllowlistRevocationOutcome> {
    let project_id = super::bootstrap::PROJECT_ID;
    let now = unix_now()?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(map_sqlite_error)?;
    // Any link or Principal status qualifies: a suspended identity still names
    // the Principal whose allowlist grants must go.
    let principal: Option<(String, String)> = transaction
        .query_row(
            "SELECT p.principal_id,p.organization_id
             FROM principal_links l JOIN principals p ON p.principal_id=l.principal_id
             WHERE l.link_kind='external' AND l.issuer=?1 AND l.subject=?2",
            params![issuer, subject],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(map_sqlite_error)?;
    let Some((principal_id, organization_id)) = principal else {
        transaction.commit().map_err(map_sqlite_error)?;
        return Ok(AllowlistRevocationOutcome::default());
    };
    // Opt-in onboarding grants a Member role on its own Team. It goes first;
    // then the grants below end as they do for everyone else, whoever made
    // them. An administrator grant that stayed would also pass the sign-in gate.
    let onboarded_team_membership = mcp_team::is_onboarded_principal(&principal_id)
        && mcp_team::revoke(
            &transaction,
            &organization_id,
            &principal_id,
            revoked_by_fingerprint,
            now,
        )?;
    let team_owner: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM team_memberships
             WHERE organization_id=?1 AND team_id=?2 AND principal_id=?3 AND role='owner')",
            params![organization_id, INITIAL_TEAM_ID, principal_id],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    if team_owner {
        transaction.commit().map_err(map_sqlite_error)?;
        return Ok(AllowlistRevocationOutcome {
            team_membership: onboarded_team_membership,
            ..Default::default()
        });
    }
    let team_membership = transaction
        .execute(
            "UPDATE team_memberships SET status='revoked',membership_epoch=membership_epoch+1,updated_at=?1,revoked_at=?1
             WHERE organization_id=?2 AND team_id=?3 AND principal_id=?4 AND status!='revoked'",
            params![now, organization_id, INITIAL_TEAM_ID, principal_id],
        )
        .map_err(map_sqlite_error)?
        == 1;
    let project_membership = transaction
        .execute(
            "UPDATE project_memberships SET status='disabled',updated_at=?1
             WHERE organization_id=?2 AND project_id=?3 AND principal_id=?4
               AND status!='disabled' AND role!='owner'",
            params![now, organization_id, project_id, principal_id],
        )
        .map_err(map_sqlite_error)?
        == 1;
    let platform_administrator = transaction
        .execute(
            "UPDATE platform_administrators SET status='revoked',authority_epoch=authority_epoch+1,updated_at=?1,revoked_at=?1
             WHERE principal_id=?2 AND status!='revoked'",
            params![now, principal_id],
        )
        .map_err(map_sqlite_error)?
        == 1;
    let outcome = AllowlistRevocationOutcome {
        team_membership,
        project_membership,
        platform_administrator,
    };
    if !outcome.revoked_anything() {
        transaction.commit().map_err(map_sqlite_error)?;
        return Ok(AllowlistRevocationOutcome {
            team_membership: onboarded_team_membership,
            ..outcome
        });
    }
    if team_membership {
        // Mirrors `team::advance_team_membership_epoch`: a missing or deleted
        // team fails the whole revocation rather than skipping the epoch bump.
        let epoch_updates = transaction
            .execute(
                "UPDATE groups SET membership_epoch=membership_epoch+1,updated_at=?1
                 WHERE organization_id=?2 AND group_id=?3 AND status!='deleted'",
                params![now, organization_id, INITIAL_TEAM_ID],
            )
            .map_err(map_sqlite_error)?;
        if epoch_updates != 1 {
            return Err(AccessStoreError::TeamUnavailable);
        }
    }
    let revision: i64 = transaction
        .query_row(
            "UPDATE access_metadata SET global_revision=global_revision+1,updated_at=?1
             WHERE singleton=1 RETURNING global_revision",
            [now],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    let organization_epoch: i64 = transaction
        .query_row(
            "SELECT policy_epoch FROM organizations WHERE organization_id=?1",
            [&organization_id],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    let target_fingerprint = hex::encode(Sha256::digest(format!(
        "team_membership\0{INITIAL_TEAM_ID}\0{principal_id}"
    )));
    transaction
        .execute(
            "INSERT INTO access_audit(event_id,occurred_at,correlation_id,actor_principal_id,organization_id,project_id,action,target_kind,target_fingerprint,decision,reason_code,policy_epoch,metadata_json)
             VALUES(?1,?2,NULL,?3,?4,?5,'access.allowlist.revoke','team_membership',?6,'allow','allowlist_removal',?7,?8)",
            params![
                format!("allowlist-revoke-{revision}-{}", &target_fingerprint[..16]),
                now,
                principal_id,
                organization_id,
                project_id,
                target_fingerprint,
                organization_epoch,
                serde_json::json!({
                    "revoked_by_fp": revoked_by_fingerprint,
                    "team_membership": team_membership,
                    "project_membership": project_membership,
                    "platform_administrator": platform_administrator,
                })
                .to_string()
            ],
        )
        .map_err(map_sqlite_error)?;
    transaction.commit().map_err(map_sqlite_error)?;
    Ok(AllowlistRevocationOutcome {
        team_membership: team_membership || onboarded_team_membership,
        ..outcome
    })
}

/// End the default-Project membership that came with allowlist admission once
/// its Principal has no active Team membership left, so suspending or removing
/// somebody from every Team ends their access. Returns whether it changed.
///
/// Only a Principal that was ever in the Initial Team qualifies: a manager of
/// another Team must not be able to end access that Team never carried, such
/// as an automatic Viewer membership. Project `owner` authority stays, as in
/// [`revoke_allowlisted`].
pub(super) fn end_project_access_without_team(
    transaction: &rusqlite::Transaction<'_>,
    organization_id: &str,
    principal_id: &str,
    now: i64,
) -> AccessStoreResult<bool> {
    // The opt-in team path did not create any direct project grant.
    if mcp_team::is_onboarded_principal(principal_id) {
        return Ok(false);
    }
    transaction
        .execute(
            "UPDATE project_memberships SET status='disabled',updated_at=?1
             WHERE organization_id=?2 AND project_id=?3 AND principal_id=?4
               AND status='active' AND role!='owner'
               AND EXISTS(SELECT 1 FROM team_memberships
                 WHERE organization_id=?2 AND team_id=?5 AND principal_id=?4)
               AND NOT EXISTS(SELECT 1 FROM team_memberships
                 WHERE organization_id=?2 AND principal_id=?4 AND status='active')",
            params![
                now,
                organization_id,
                super::bootstrap::PROJECT_ID,
                principal_id,
                INITIAL_TEAM_ID
            ],
        )
        .map(|changed| changed == 1)
        .map_err(map_sqlite_error)
}

/// Only product-owned admission paths select an initial role; callers cannot
/// request administrative roles or replace an existing membership's role.
#[derive(Clone, Copy)]
enum InitialRole {
    Member,
    Viewer,
    Admin,
}

impl InitialRole {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Member => "member",
            Self::Viewer => "viewer",
            Self::Admin => "admin",
        }
    }
}

fn unix_now() -> AccessStoreResult<i64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .map_err(|_| AccessStoreError::MalformedVocabulary)
}

/// True when the identity already resolves to an active Principal that holds an
/// Initial Team membership in any status.
fn existing_initial_team_member(
    transaction: &rusqlite::Transaction<'_>,
    identity: &VerifiedIdentity,
) -> AccessStoreResult<bool> {
    let PrincipalLink::External { issuer, subject } = identity.principal_link() else {
        return Err(AccessStoreError::NotAuthorized);
    };
    let principal_id: Option<String> = transaction
        .query_row(
            "SELECT l.principal_id
             FROM principal_links l JOIN principals p ON p.principal_id=l.principal_id
             WHERE l.link_kind='external' AND l.issuer=?1 AND l.subject=?2
               AND l.status='active' AND p.status='active'",
            params![issuer, subject],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sqlite_error)?;
    let Some(principal_id) = principal_id else {
        return Ok(false);
    };
    let existing: Option<i64> = transaction
        .query_row(
            "SELECT 1 FROM team_memberships WHERE team_id=?1 AND principal_id=?2",
            params![INITIAL_TEAM_ID, principal_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sqlite_error)?;
    Ok(existing.is_some())
}

fn provision_with_role(
    connection: &mut Connection,
    identity: &VerifiedIdentity,
    email: Option<&str>,
    project_id: &str,
    initial_role: InitialRole,
) -> AccessStoreResult<TeamMemberProvisionOutcome> {
    let now = unix_now()?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(map_sqlite_error)?;
    let (outcome, _, _, _) =
        provision_in_transaction(&transaction, identity, project_id, initial_role, now)?;
    if let (TeamMemberProvisionOutcome::Created, Some(email)) = (outcome, email) {
        super::identity_move::remember_admitted_address(&transaction, identity, email)?;
    }
    transaction.commit().map_err(map_sqlite_error)?;
    Ok(outcome)
}

/// Creates the Principal (if missing) and the default-Project membership on the
/// caller's transaction, so admission paths that add more state stay atomic.
/// Returns the outcome plus the resolved principal, organization, and the
/// organization's policy epoch.
fn provision_in_transaction(
    transaction: &rusqlite::Transaction<'_>,
    identity: &VerifiedIdentity,
    project_id: &str,
    initial_role: InitialRole,
    now: i64,
) -> AccessStoreResult<(TeamMemberProvisionOutcome, String, String, i64)> {
    let PrincipalLink::External { issuer, subject } = identity.principal_link() else {
        return Err(AccessStoreError::NotAuthorized);
    };
    let (organization_id, project_status, organization_status, organization_epoch, creator): (String, String, String, i64, String) =
        transaction
            .query_row(
                "SELECT p.organization_id,p.status,o.status,o.policy_epoch,m.principal_id
                 FROM projects p
                 JOIN organizations o ON o.organization_id=p.organization_id
                 JOIN project_memberships m ON m.organization_id=p.organization_id AND m.project_id=p.project_id
                 JOIN principals actor ON actor.organization_id=m.organization_id AND actor.principal_id=m.principal_id
                 WHERE p.project_id=?1 AND m.status='active' AND actor.status='active'
                   AND m.role IN ('owner','admin')
                 ORDER BY CASE m.role WHEN 'owner' THEN 0 ELSE 1 END,m.principal_id LIMIT 1",
                [project_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or(AccessStoreError::NotAuthorized)?;
    if project_status != "active" || organization_status != "active" {
        return Err(AccessStoreError::NotAuthorized);
    }

    let existing: Option<(String, String, String)> = transaction
        .query_row(
            "SELECT l.principal_id,l.status,p.status
             FROM principal_links l JOIN principals p ON p.principal_id=l.principal_id
             WHERE l.link_kind='external' AND l.issuer=?1 AND l.subject=?2",
            params![issuer, subject],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(map_sqlite_error)?;
    let identity_fingerprint = identity.safe_fingerprint().replace(':', "-");
    let principal_id = match existing {
        Some((principal_id, link_status, principal_status)) => {
            if link_status != "active" || principal_status != "active" {
                return Err(AccessStoreError::NotAuthorized);
            }
            let principal_org: String = transaction
                .query_row(
                    "SELECT organization_id FROM principals WHERE principal_id=?1",
                    [&principal_id],
                    |row| row.get(0),
                )
                .map_err(map_sqlite_error)?;
            if principal_org != organization_id {
                return Err(AccessStoreError::NotAuthorized);
            }
            principal_id
        }
        None => {
            let principal_id = format!("{ADMITTED_PRINCIPAL}{identity_fingerprint}");
            let link_id = format!("{ADMITTED_LINK}{identity_fingerprint}");
            transaction.execute(
                "INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at) VALUES(?1,?2,'user','active',NULL,?3,?3)",
                params![principal_id, organization_id, now],
            ).map_err(map_sqlite_error)?;
            transaction.execute(
                "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES(?1,?2,'external',?3,?4,NULL,'active',1,1,?5,?5)",
                params![link_id, principal_id, issuer, subject, now],
            ).map_err(map_sqlite_error)?;
            principal_id
        }
    };

    let membership: Option<(String, String)> = transaction
        .query_row(
            "SELECT role,status FROM project_memberships WHERE organization_id=?1 AND project_id=?2 AND principal_id=?3",
            params![organization_id, project_id, principal_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(map_sqlite_error)?;
    match membership {
        Some((role, status))
            if status == "active"
                && matches!(role.as_str(), "viewer" | "member" | "admin" | "owner") =>
        {
            Ok((
                TeamMemberProvisionOutcome::AlreadyActive,
                principal_id,
                organization_id,
                organization_epoch,
            ))
        }
        Some(_) => Err(AccessStoreError::NotAuthorized),
        None => {
            let role = initial_role.as_str();
            let scoped_fingerprint = scoped_fingerprint(identity, &organization_id, project_id);
            let membership_id = format!("team-membership-{scoped_fingerprint}");
            transaction.execute(
                "INSERT INTO project_memberships(membership_id,organization_id,project_id,principal_id,role,status,created_by,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,'active',?6,?7,?7)",
                params![membership_id, organization_id, project_id, principal_id, role, creator, now],
            ).map_err(map_sqlite_error)?;
            let revision: i64 = transaction.query_row(
                "UPDATE access_metadata SET global_revision=global_revision+1,updated_at=?1 WHERE singleton=1 RETURNING global_revision",
                [now],
                |row| row.get(0),
            ).map_err(map_sqlite_error)?;
            // Keyed by revision like `team::audit`, so re-admission after a
            // membership clean-up never collides on the audit PRIMARY KEY.
            transaction.execute(
                "INSERT INTO access_audit(event_id,occurred_at,correlation_id,actor_principal_id,organization_id,project_id,action,target_kind,target_fingerprint,decision,reason_code,policy_epoch,metadata_json) VALUES(?1,?2,NULL,?3,?4,?5,'access.team_member.provision','project_membership',?6,'allow','verified_team_admission',?7,?8)",
                params![format!("team-provision-{revision}-{}", &scoped_fingerprint[..16]), now, principal_id, organization_id, project_id, scoped_fingerprint, organization_epoch, serde_json::json!({"role": role}).to_string()],
            ).map_err(map_sqlite_error)?;
            Ok((
                TeamMemberProvisionOutcome::Created,
                principal_id,
                organization_id,
                organization_epoch,
            ))
        }
    }
}

#[cfg(test)]
mod tests;
