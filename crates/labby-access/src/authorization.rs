use labby_auth::VerifiedIdentity;
use rusqlite::{Connection, OptionalExtension as _, Transaction, TransactionBehavior, params};

use super::domain::{Permission, ProjectRole};
use super::error::{AccessStoreError, AccessStoreResult};
use super::read::{
    resolve_principal, select_project_in_transaction, select_project_membership_in_transaction,
};
use super::store::map_sqlite_error;

/// Exact request facts for one Project-scoped authorization decision.
///
/// This deliberately does not implement `Debug`: verified identity material must not leak into
/// diagnostics.
pub struct AuthorizeProjectInput {
    identity: VerifiedIdentity,
    project_id: String,
    permission: Permission,
}

impl AuthorizeProjectInput {
    pub fn new(
        identity: VerifiedIdentity,
        project_id: impl Into<String>,
        permission: Permission,
    ) -> Self {
        Self {
            identity,
            project_id: project_id.into(),
            permission,
        }
    }
}

/// Redacted facts from one project-level permission snapshot.
///
/// This is not a reusable dispatch grant: it binds no concrete gateway action, target, or catalog
/// generation. Final dispatch must reauthorize the exact operation at its in-process boundary.
#[derive(Debug, Eq, PartialEq)]
pub struct ProjectPermissionSnapshot {
    pub principal_id: String,
    pub organization_id: String,
    pub project_id: String,
    pub role: ProjectRole,
    pub loadout_name: String,
    pub permission: Permission,
    pub global_revision: u64,
    pub membership_epoch: u64,
    pub organization_policy_epoch: u64,
    pub project_policy_epoch: u64,
    pub assignment_generation: u64,
}

impl ProjectPermissionSnapshot {
    /// Shared access-policy generation used by external policy enforcers.
    ///
    /// `membership_epoch` is the generation of this principal's membership row,
    /// so it cannot be compared with one process-wide value by a project-scoped
    /// downstream service. The project policy epoch is shared by every member of
    /// the project, while the exact membership is still revalidated before every
    /// grant is minted.
    pub fn shared_membership_policy_epoch(&self) -> u64 {
        self.project_policy_epoch
    }
}

/// One exact current membership snapshot for Labby-owned library policy.
#[derive(Debug, Eq, PartialEq)]
pub struct LibraryAccessSnapshot {
    pub principal_id: String,
    pub organization_id: String,
    pub project_id: String,
    pub role: ProjectRole,
    pub global_revision: u64,
    pub team_ids: Vec<String>,
    /// Teams where the principal holds the management capability bundle (Owner/Admin).
    pub team_management_ids: Vec<String>,
    pub is_platform_admin: bool,
}

fn epoch_u64(value: i64) -> AccessStoreResult<u64> {
    u64::try_from(value).map_err(|_| AccessStoreError::MalformedVocabulary)
}

pub(super) fn authorize(
    connection: &mut Connection,
    input: &AuthorizeProjectInput,
) -> AccessStoreResult<ProjectPermissionSnapshot> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(map_sqlite_error)?;
    let selected = select_project_in_transaction(&transaction, &input.identity, &input.project_id)
        .map_err(collapse_denial)?;
    if !selected.role.permissions().contains(&input.permission) {
        return Err(AccessStoreError::NotAuthorized);
    }

    let snapshot = ProjectPermissionSnapshot {
        principal_id: selected.principal_id,
        organization_id: selected.organization_id,
        project_id: selected.project_id,
        role: selected.role,
        loadout_name: selected.loadout_name,
        permission: input.permission,
        global_revision: selected.global_revision,
        membership_epoch: selected.membership_epoch,
        organization_policy_epoch: selected.organization_policy_epoch,
        project_policy_epoch: selected.project_policy_epoch,
        assignment_generation: selected.assignment_generation,
    };
    transaction.commit().map_err(map_sqlite_error)?;
    Ok(snapshot)
}

pub(super) fn authorize_library(
    connection: &mut Connection,
    identity: &VerifiedIdentity,
    project_id: &str,
    permission: Permission,
) -> AccessStoreResult<LibraryAccessSnapshot> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(map_sqlite_error)?;
    let snapshot =
        authorize_library_in_transaction(&transaction, identity, project_id, permission)?;
    transaction.commit().map_err(map_sqlite_error)?;
    Ok(snapshot)
}

pub(super) fn authorize_library_in_transaction(
    transaction: &Transaction<'_>,
    identity: &VerifiedIdentity,
    project_id: &str,
    permission: Permission,
) -> AccessStoreResult<LibraryAccessSnapshot> {
    let principal = resolve_principal(transaction, identity).map_err(collapse_denial)?;
    let is_platform_admin = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM platform_administrators
             WHERE principal_id=?1 AND status='active')",
            params![principal.id],
            |row| row.get(0),
        )
        .map_err(map_sqlite_error)?;
    let selected = if is_platform_admin {
        let (organization_id, global_revision) = transaction
            .query_row(
                "SELECT p.organization_id,m.global_revision FROM projects p
                 JOIN organizations o ON o.organization_id=p.organization_id
                 JOIN access_metadata m ON m.singleton=1
                 WHERE p.project_id=?1 AND p.status='active' AND o.status='active'",
                [project_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or(AccessStoreError::ProjectAccessUnavailable)?;
        super::read::ProjectMembershipSnapshot {
            principal_id: principal.id,
            organization_id,
            project_id: project_id.to_owned(),
            role: ProjectRole::Owner,
            global_revision: epoch_u64(global_revision)?,
        }
    } else {
        let selected = select_project_membership_in_transaction(transaction, identity, project_id)
            .map_err(collapse_denial)?;
        if !selected.role.permissions().contains(&permission) {
            return Err(AccessStoreError::NotAuthorized);
        }
        selected
    };
    let (team_ids, team_management_ids) = {
        let mut statement = transaction
            .prepare(if is_platform_admin {
                "SELECT assignment.team_id, 'owner'
                 FROM team_project_assignments assignment
                 JOIN groups g ON g.organization_id=assignment.organization_id
                   AND g.group_id=assignment.team_id
                 WHERE assignment.organization_id=?1 AND assignment.status='active'
                   AND assignment.project_id=?3 AND g.status='active'
                 ORDER BY assignment.team_id"
            } else {
                "SELECT tm.team_id, tm.role
                 FROM team_memberships tm
                 JOIN groups g
                   ON g.organization_id=tm.organization_id AND g.group_id=tm.team_id
                 JOIN team_project_assignments assignment
                   ON assignment.organization_id=tm.organization_id
                  AND assignment.team_id=tm.team_id
                 WHERE tm.organization_id=?1 AND tm.principal_id=?2
                   AND tm.status='active' AND g.status='active'
                   AND assignment.status='active' AND assignment.project_id=?3
                 ORDER BY tm.team_id"
            })
            .map_err(map_sqlite_error)?;
        statement
            .query_map(
                params![
                    selected.organization_id,
                    selected.principal_id,
                    selected.project_id
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(map_sqlite_error)?
            .collect::<Result<Vec<(String, String)>, _>>()
            .map_err(map_sqlite_error)?
            .into_iter()
            .fold(
                (Vec::new(), Vec::new()),
                |(mut all, mut management), (id, role)| {
                    all.push(id.clone());
                    if matches!(role.as_str(), "owner" | "admin") {
                        management.push(id);
                    }
                    (all, management)
                },
            )
    };
    let snapshot = LibraryAccessSnapshot {
        principal_id: selected.principal_id,
        organization_id: selected.organization_id,
        project_id: selected.project_id,
        role: selected.role,
        global_revision: selected.global_revision,
        team_ids,
        team_management_ids,
        is_platform_admin,
    };
    Ok(snapshot)
}

/// Authorizes management of a Project without consulting its Loadout mapping.
///
/// This narrow preflight exists for the operation that creates that mapping. It deliberately
/// returns no reusable grant; the mutation reauthorizes in its own immediate transaction.
pub(super) fn authorize_management_without_loadout(
    connection: &mut Connection,
    identity: &VerifiedIdentity,
    project_id: &str,
) -> AccessStoreResult<()> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(map_sqlite_error)?;
    super::loadout::resolve_project_manager(&transaction, identity, project_id)?;
    transaction.commit().map_err(map_sqlite_error)?;
    Ok(())
}

fn collapse_denial(error: AccessStoreError) -> AccessStoreError {
    match error {
        AccessStoreError::IdentityUnavailable | AccessStoreError::ProjectAccessUnavailable => {
            AccessStoreError::NotAuthorized
        }
        other => other,
    }
}

#[cfg(test)]
mod tests;
