use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(any(test, feature = "testkit"))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use rusqlite::TransactionBehavior;
#[cfg(any(test, feature = "testkit"))]
use rusqlite::types::Value;
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension};

use super::authorization::{
    AuthorizeProjectInput, LibraryAccessSnapshot, ProjectPermissionSnapshot,
};
use super::bootstrap::{BootstrapOutcome, BootstrapOwnerInput, bootstrap_owner};
use super::error::{AccessStoreError, AccessStoreResult};
use super::loadout::{AssignProjectLoadoutInput, AssignProjectLoadoutOutcome};
use super::read::{AccessibleProjectSnapshot, ProjectAccessSnapshot, SessionAuthoritySnapshot};
use super::team::{
    AcceptTeamInvitationInput, AddTeamMemberInput, AssignTeamProjectInput, CreateTeamInput,
    CreateTeamInvitationInput, EffectiveProjectRoleSnapshot, PlatformAdministratorInput,
    TeamInvitationSnapshot, TeamMembershipInput, TeamMembershipSnapshot,
    TeamProjectAssignmentSnapshot, TeamSnapshot,
};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
#[derive(Clone)]
pub struct AccessStore {
    connection: Arc<Mutex<Connection>>,
    connection_admission: Arc<tokio::sync::Semaphore>,
    file_stash_principal_gates: Arc<Mutex<HashMap<String, Weak<tokio::sync::RwLock<()>>>>>,
    path: Arc<PathBuf>,
    #[cfg(any(test, feature = "testkit"))]
    skill_library_authorizations: Arc<AtomicUsize>,
    #[cfg(any(test, feature = "testkit"))]
    authorization_transactions: Arc<AtomicUsize>,
}

impl std::fmt::Debug for AccessStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AccessStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl AccessStore {
    /// Directory that owns durable files associated with this access store.
    /// Product subsystems use this rather than process-global HOME so test and
    /// multi-installation stores remain isolated from one another.
    pub fn storage_dir(&self) -> PathBuf {
        self.path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    }

    pub async fn installation_id(&self) -> AccessStoreResult<Option<String>> {
        self.with_connection(|connection| {
            connection
                .query_row(
                    "SELECT installation_id FROM access_installations WHERE singleton=1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)
        })
        .await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn authorization_transaction_count(&self) -> usize {
        self.authorization_transactions.load(Ordering::Relaxed)
    }
    pub async fn get_team_gateway_credential_binding(
        &self,
        team_id: String,
        upstream_name: String,
    ) -> AccessStoreResult<Option<labby_runtime::gateway_authority::TeamCredentialBinding>> {
        self.with_connection(move |connection| {
            super::gateway_credential::get(connection, &team_id, &upstream_name)
        })
        .await
    }

    pub async fn put_team_gateway_credential_binding(
        &self,
        input: super::gateway_credential::PutTeamCredentialBinding,
    ) -> AccessStoreResult<labby_runtime::gateway_authority::TeamCredentialBinding> {
        self.with_connection(move |connection| super::gateway_credential::put(connection, &input))
            .await
    }

    pub async fn put_team_gateway_credential_binding_authorized(
        &self,
        request: super::AuthorityRequest,
        input: super::gateway_credential::PutTeamCredentialBinding,
    ) -> AccessStoreResult<labby_runtime::gateway_authority::TeamCredentialBinding> {
        self.with_connection(move |connection| {
            super::gateway_credential::put_authorized(connection, request, &input)
        })
        .await
    }

    pub async fn list_team_gateway_credential_bindings(
        &self,
        team_id: String,
    ) -> AccessStoreResult<Vec<labby_runtime::gateway_authority::TeamCredentialBinding>> {
        self.with_connection(move |connection| {
            super::gateway_credential::list(connection, &team_id)
        })
        .await
    }

    pub async fn revoke_team_gateway_credential_binding_authorized(
        &self,
        request: super::AuthorityRequest,
        team_id: String,
        upstream_name: String,
        now_millis: u64,
    ) -> AccessStoreResult<labby_runtime::gateway_authority::TeamCredentialBinding> {
        self.with_connection(move |connection| {
            super::gateway_credential::revoke_authorized(
                connection,
                request,
                &team_id,
                &upstream_name,
                now_millis,
            )
        })
        .await
    }

    pub async fn revoke_team_gateway_credential_binding(
        &self,
        team_id: String,
        upstream_name: String,
        now_millis: u64,
    ) -> AccessStoreResult<Option<labby_runtime::gateway_authority::TeamCredentialBinding>> {
        // Revoking a missing or already-revoked binding is
        // `TeamCredentialBindingUnavailable`; the `Option` wrapper is retained
        // for the adapter signature and is always `Some` on success.
        self.with_connection(move |connection| {
            super::gateway_credential::revoke(connection, &team_id, &upstream_name, now_millis)
                .map(Some)
        })
        .await
    }

    fn file_stash_principal_gate(&self, principal: &str) -> Arc<tokio::sync::RwLock<()>> {
        let mut gates = self
            .file_stash_principal_gates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        gates.retain(|_, gate| gate.strong_count() > 0);
        if let Some(gate) = gates.get(principal).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(tokio::sync::RwLock::new(()));
        gates.insert(principal.to_owned(), Arc::downgrade(&gate));
        gate
    }

    pub async fn open(path: PathBuf) -> AccessStoreResult<Self> {
        Self::open_with_migration_evidence(
            path,
            super::migrations::MigrationEvidenceSource::Environment,
        )
        .await
    }

    /// Open (creating or migrating) with an explicit migration approval
    /// source. Ordinary startup uses [`Self::open`], which reads
    /// `LABBY_ACCESS_MIGRATION_EVIDENCE`; tooling and tests inject a path.
    pub async fn open_with_migration_evidence(
        path: PathBuf,
        evidence: super::migrations::MigrationEvidenceSource,
    ) -> AccessStoreResult<Self> {
        let path = validated_access_path(&path)
            .map_err(|()| AccessStoreError::InsecurePath { path: path.clone() })?;
        let open_path = path.clone();
        let connection =
            tokio::task::spawn_blocking(move || open_connection(&open_path, &evidence))
                .await
                .map_err(|error| AccessStoreError::Unavailable(error.to_string()))??;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            connection_admission: Arc::new(tokio::sync::Semaphore::new(1)),
            file_stash_principal_gates: Arc::new(Mutex::new(HashMap::new())),
            path: Arc::new(path),
            #[cfg(any(test, feature = "testkit"))]
            skill_library_authorizations: Arc::new(AtomicUsize::new(0)),
            #[cfg(any(test, feature = "testkit"))]
            authorization_transactions: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// Opens an already-bootstrapped store at the exact current schema without creating or
    /// migrating any persistent state.
    pub async fn open_existing_current(path: PathBuf) -> AccessStoreResult<Self> {
        let path = validated_access_path(&path)
            .map_err(|()| AccessStoreError::InsecurePath { path: path.clone() })?;
        let open_path = path.clone();
        let connection =
            tokio::task::spawn_blocking(move || open_existing_current_connection(&open_path))
                .await
                .map_err(|error| AccessStoreError::Unavailable(error.to_string()))??;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            connection_admission: Arc::new(tokio::sync::Semaphore::new(1)),
            file_stash_principal_gates: Arc::new(Mutex::new(HashMap::new())),
            path: Arc::new(path),
            #[cfg(any(test, feature = "testkit"))]
            skill_library_authorizations: Arc::new(AtomicUsize::new(0)),
            #[cfg(any(test, feature = "testkit"))]
            authorization_transactions: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub(super) async fn with_connection<T, F>(&self, operation: F) -> AccessStoreResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> AccessStoreResult<T> + Send + 'static,
    {
        // Admit only work that can immediately own the single SQLite connection.
        // Otherwise every concurrent caller occupies a blocking-pool worker while
        // waiting on the std mutex, which can starve unrelated blocking work.
        let permit = Arc::clone(&self.connection_admission)
            .acquire_owned()
            .await
            .map_err(|_| AccessStoreError::Unavailable("connection admission closed".into()))?;
        let connection = Arc::clone(&self.connection);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            // Recover from poisoning rather than wedging the store for the
            // process lifetime. Callers now run arbitrary executor closures under
            // this lock (`authorize_skill_library_and_execute`), so one panic must
            // not make every subsequent authorization permanently unavailable. An
            // unwind drops any open `Transaction`, which rolls back, so the
            // connection is left consistent.
            let mut connection = connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            operation(&mut connection)
        })
        .await
        .map_err(|error| AccessStoreError::Unavailable(error.to_string()))?
    }

    pub async fn bootstrap_owner(
        &self,
        input: BootstrapOwnerInput,
    ) -> AccessStoreResult<BootstrapOutcome> {
        self.with_connection(move |connection| bootstrap_owner(connection, &input))
            .await
    }

    pub async fn create_team(&self, input: CreateTeamInput) -> AccessStoreResult<TeamSnapshot> {
        self.with_connection(move |connection| super::team::create_team(connection, &input))
            .await
    }
    pub async fn list_teams(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> AccessStoreResult<Vec<TeamSnapshot>> {
        self.with_connection(move |connection| super::team::list_teams(connection, &identity))
            .await
    }
    pub async fn add_team_member(
        &self,
        input: AddTeamMemberInput,
    ) -> AccessStoreResult<TeamMembershipSnapshot> {
        self.with_connection(move |connection| super::team::add_member(connection, &input))
            .await
    }
    pub async fn set_team_member_role(&self, input: AddTeamMemberInput) -> AccessStoreResult<()> {
        self.with_connection(move |connection| super::team::set_member_role(connection, &input))
            .await
    }
    pub async fn suspend_team_member(&self, input: TeamMembershipInput) -> AccessStoreResult<()> {
        self.with_connection(move |connection| super::team::suspend_member(connection, &input))
            .await
    }
    pub async fn remove_team_member(&self, input: TeamMembershipInput) -> AccessStoreResult<()> {
        self.with_connection(move |connection| super::team::remove_member(connection, &input))
            .await
    }
    pub async fn suspend_team(
        &self,
        identity: labby_auth::VerifiedIdentity,
        team_id: String,
    ) -> AccessStoreResult<()> {
        self.with_connection(move |connection| {
            super::team::suspend_team(connection, &identity, &team_id)
        })
        .await
    }
    pub async fn activate_team(
        &self,
        identity: labby_auth::VerifiedIdentity,
        team_id: String,
    ) -> AccessStoreResult<()> {
        self.with_connection(move |connection| {
            super::team::activate_team(connection, &identity, &team_id)
        })
        .await
    }
    pub async fn grant_platform_administrator(
        &self,
        input: PlatformAdministratorInput,
    ) -> AccessStoreResult<()> {
        self.with_connection(move |connection| {
            super::team::grant_platform_admin(connection, &input)
        })
        .await
    }
    pub async fn revoke_platform_administrator(
        &self,
        input: PlatformAdministratorInput,
    ) -> AccessStoreResult<()> {
        self.with_connection(move |connection| {
            super::team::revoke_platform_admin(connection, &input)
        })
        .await
    }

    pub async fn create_team_invitation(
        &self,
        input: CreateTeamInvitationInput,
    ) -> AccessStoreResult<TeamInvitationSnapshot> {
        self.with_connection(move |connection| super::team::create_invitation(connection, &input))
            .await
    }

    pub async fn accept_team_invitation(
        &self,
        input: AcceptTeamInvitationInput,
    ) -> AccessStoreResult<TeamMembershipSnapshot> {
        self.with_connection(move |connection| super::team::accept_invitation(connection, &input))
            .await
    }

    pub async fn assign_team_project(
        &self,
        input: AssignTeamProjectInput,
    ) -> AccessStoreResult<TeamProjectAssignmentSnapshot> {
        self.with_connection(move |connection| super::team::assign_team_project(connection, &input))
            .await
    }

    pub async fn list_effective_projects(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> AccessStoreResult<Vec<EffectiveProjectRoleSnapshot>> {
        self.with_connection(move |connection| {
            super::team::list_effective_projects(connection, &identity)
        })
        .await
    }

    pub async fn provision_file_stash_recipient_fixture(
        &self,
        owner_credential_id: String,
        principal_id: String,
        display_name: String,
        recipient_credential_id: String,
    ) -> AccessStoreResult<()> {
        if super::team_provision::mcp_team::reserved_principal_namespace(&principal_id)
            || principal_id.is_empty()
            || principal_id.len() > 255
            || principal_id.chars().any(char::is_control)
            || display_name.trim().is_empty()
            || display_name.len() > 255
            || display_name.chars().any(char::is_control)
            || recipient_credential_id.is_empty()
            || recipient_credential_id.len() > 255
            || recipient_credential_id.chars().any(char::is_control)
        {
            return Err(AccessStoreError::MalformedVocabulary);
        }
        self.with_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sqlite_error)?;
            let organization_id = transaction
                .query_row(
                    "SELECT p.organization_id FROM principals p JOIN principal_links l ON l.principal_id=p.principal_id JOIN organizations o ON o.organization_id=p.organization_id WHERE l.credential_id=?1 AND l.status='active' AND p.status='active' AND o.status='active'",
                    [&owner_credential_id],
                    |row| row.get::<_, String>(0),
                )
                .map_err(map_sqlite_error)?;
            let _revision: i64 = transaction
                .query_row(
                    "UPDATE access_metadata SET global_revision=global_revision+1,updated_at=unixepoch() WHERE singleton=1 RETURNING global_revision",
                    [],
                    |row| row.get(0),
                )
                .map_err(map_sqlite_error)?;
            transaction
                .execute(
                    "INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at) VALUES(?1,?2,'user','active',?3,unixepoch(),unixepoch())",
                    rusqlite::params![principal_id, organization_id, display_name],
                )
                .map_err(map_sqlite_error)?;
            transaction
                .execute(
                    "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES(?1,?2,'local_credential',NULL,NULL,?3,'active',1,1,unixepoch(),unixepoch())",
                    rusqlite::params![format!("credential-link:{recipient_credential_id}"), principal_id, recipient_credential_id],
                )
                .map_err(map_sqlite_error)?;
            transaction.commit().map_err(map_sqlite_error)
        })
        .await
    }

    pub async fn list_accessible_projects(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> AccessStoreResult<Vec<AccessibleProjectSnapshot>> {
        self.with_connection(move |connection| {
            super::read::list_accessible_projects(connection, &identity)
        })
        .await
    }

    pub async fn session_authority(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> AccessStoreResult<SessionAuthoritySnapshot> {
        self.with_connection(move |connection| {
            super::read::session_authority(connection, &identity)
        })
        .await
    }

    pub async fn resolve_file_stash_principal(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> AccessStoreResult<super::AccessPrincipalId> {
        self.with_connection(move |connection| {
            super::read::resolve_principal_id(connection, &identity)
        })
        .await
    }

    /// Resolve an authenticated identity while retaining exclusive mutation
    /// admission. Callers keep the returned lease through the Stash
    /// authorization/commit linearization point, so deactivation cannot race
    /// between identity resolution and the dependent Stash operation.
    pub async fn resolve_and_lease_file_stash_principal(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> AccessStoreResult<(
        super::AccessPrincipalId,
        super::ActiveFileStashPrincipalLease,
    )> {
        let principal = self.resolve_file_stash_principal(identity.clone()).await?;
        let guard = self
            .file_stash_principal_gate(principal.as_str())
            .read_owned()
            .await;
        let confirmed = self.resolve_file_stash_principal(identity).await?;
        if confirmed != principal {
            return Err(AccessStoreError::IdentityUnavailable);
        }
        Ok((
            principal,
            super::ActiveFileStashPrincipalLease {
                _guards: vec![guard],
            },
        ))
    }

    pub async fn resolve_and_lease_file_stash_participants(
        &self,
        identity: labby_auth::VerifiedIdentity,
        recipient: String,
    ) -> AccessStoreResult<(
        super::AccessPrincipalId,
        super::AccessPrincipalId,
        super::ActiveFileStashPrincipalLease,
    )> {
        let recipient = recipient.trim().to_owned();
        if recipient.is_empty() || recipient.len() > 255 || recipient.chars().any(char::is_control)
        {
            return Err(AccessStoreError::IdentityUnavailable);
        }
        let owner = self.resolve_file_stash_principal(identity.clone()).await?;
        let mut ids = [owner.as_str().to_owned(), recipient.clone()];
        ids.sort();
        let first = self.file_stash_principal_gate(&ids[0]).read_owned().await;
        let second = self.file_stash_principal_gate(&ids[1]).read_owned().await;
        let owner_for_query = owner.clone();
        let recipient_for_query = recipient.clone();
        let confirmed = self
            .with_connection(move |connection| {
            let resolved = super::read::resolve_principal_id(connection, &identity)?;
            if resolved != owner_for_query {
                return Err(AccessStoreError::IdentityUnavailable);
            }
            let active = connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM principals owner JOIN principals recipient ON recipient.organization_id=owner.organization_id JOIN organizations o ON o.organization_id=owner.organization_id WHERE owner.principal_id=?1 AND owner.status='active' AND recipient.principal_id=?2 AND recipient.status='active' AND o.status='active')",
                    rusqlite::params![resolved.as_str(), recipient_for_query],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(map_sqlite_error)?;
            if !active {
                return Err(AccessStoreError::IdentityUnavailable);
            }
            Ok(())
        })
        .await;
        confirmed?;
        Ok((
            owner,
            super::AccessPrincipalId(recipient),
            super::ActiveFileStashPrincipalLease {
                _guards: vec![first, second],
            },
        ))
    }

    pub async fn search_file_stash_recipients(
        &self,
        owner: super::AccessPrincipalId,
        query: String,
        limit: usize,
        deadline: Duration,
    ) -> AccessStoreResult<Vec<super::FileStashRecipient>> {
        let deadline_at = tokio::time::Instant::now() + deadline;
        let permit = tokio::time::timeout_at(
            deadline_at,
            Arc::clone(&self.connection_admission).acquire_owned(),
        )
        .await
        .map_err(|_| AccessStoreError::Unavailable("recipient search deadline exceeded".into()))?
        .map_err(|_| AccessStoreError::Unavailable("connection admission closed".into()))?;
        let connection = Arc::clone(&self.connection);
        // The interrupt handle is safe to invoke from another thread and is
        // the only way an async deadline can actually stop SQLite work already
        // running on the blocking pool.
        let interrupt = connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_interrupt_handle();
        let mut operation = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let connection = connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let pattern = format!("%{}%", query.replace('%', "\\%").replace('_', "\\_"));
            let mut statement = connection.prepare(
                "SELECT candidate.principal_id, candidate.display_name FROM principals owner JOIN principals candidate ON candidate.organization_id=owner.organization_id WHERE owner.principal_id=?1 AND owner.status='active' AND candidate.status='active' AND candidate.principal_id<>owner.principal_id AND candidate.display_name IS NOT NULL AND candidate.display_name LIKE ?2 ESCAPE '\\' COLLATE NOCASE ORDER BY candidate.display_name,candidate.principal_id LIMIT ?3"
            ).map_err(map_sqlite_error)?;
            let rows = statement
                .query_map(
                    rusqlite::params![owner.as_str(), pattern, i64::try_from(limit).unwrap_or(20)],
                    |row| {
                        Ok(super::FileStashRecipient {
                            principal_id: row.get(0)?,
                            display_name: row.get(1)?,
                        })
                    },
                )
                .map_err(map_sqlite_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)
        });
        if deadline.is_zero() || tokio::time::Instant::now() >= deadline_at {
            interrupt.interrupt();
            drop(operation.await);
            return Err(AccessStoreError::Unavailable(
                "recipient search deadline exceeded".into(),
            ));
        }
        let deadline = tokio::time::sleep_until(deadline_at);
        tokio::pin!(deadline);
        tokio::select! {
            biased;
            () = &mut deadline => {
                interrupt.interrupt();
                // Do not return capacity until SQLite has acknowledged the
                // interrupt and the blocking worker has dropped its lease.
                drop(operation.await);
                Err(AccessStoreError::Unavailable("recipient search deadline exceeded".into()))
            },
            result = &mut operation => result
                .map_err(|error| AccessStoreError::Unavailable(error.to_string()))?,
        }
    }

    pub async fn file_stash_recipient_name(
        &self,
        principal: super::AccessPrincipalId,
    ) -> AccessStoreResult<Option<String>> {
        self.with_connection(move |connection| {
            connection
                .query_row(
                    "SELECT display_name FROM principals WHERE principal_id=?1",
                    [principal.as_str()],
                    |row| row.get(0),
                )
                .map_err(map_sqlite_error)
        })
        .await
    }

    pub async fn lease_active_file_stash_principal(
        &self,
        principal: super::AccessPrincipalId,
    ) -> AccessStoreResult<super::ActiveFileStashPrincipalLease> {
        let guard = self
            .file_stash_principal_gate(principal.as_str())
            .read_owned()
            .await;
        let principal_for_query = principal.clone();
        let active = self
            .with_connection(move |connection| {
            connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM principals p JOIN organizations o ON o.organization_id=p.organization_id WHERE p.principal_id=?1 AND p.status='active' AND o.status='active')",
                    [principal_for_query.as_str()],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(map_sqlite_error)
        })
        .await?;
        if !active {
            return Err(AccessStoreError::IdentityUnavailable);
        }
        Ok(super::ActiveFileStashPrincipalLease {
            _guards: vec![guard],
        })
    }

    pub async fn select_project(
        &self,
        identity: labby_auth::VerifiedIdentity,
        project_id: String,
    ) -> AccessStoreResult<ProjectAccessSnapshot> {
        self.with_connection(move |connection| {
            super::read::select_project(connection, &identity, &project_id)
        })
        .await
    }

    pub async fn assign_project_loadout(
        &self,
        input: AssignProjectLoadoutInput,
    ) -> AccessStoreResult<AssignProjectLoadoutOutcome> {
        self.with_connection(move |connection| super::loadout::assign(connection, &input))
            .await
    }

    pub async fn authorize_project(
        &self,
        input: AuthorizeProjectInput,
    ) -> AccessStoreResult<ProjectPermissionSnapshot> {
        #[cfg(any(test, feature = "testkit"))]
        self.authorization_transactions
            .fetch_add(1, Ordering::Relaxed);
        self.with_connection(move |connection| super::authorization::authorize(connection, &input))
            .await
    }

    pub async fn provision_team_member(
        &self,
        identity: labby_auth::VerifiedIdentity,
        email: String,
        project_id: String,
    ) -> AccessStoreResult<super::TeamMemberProvisionOutcome> {
        self.with_connection(move |connection| {
            super::team_provision::provision(connection, &identity, &email, &project_id)
        })
        .await
    }

    /// Called only after product-owned verified-domain admission succeeds.
    pub async fn provision_team_viewer(
        &self,
        identity: labby_auth::VerifiedIdentity,
        project_id: String,
    ) -> AccessStoreResult<super::TeamMemberProvisionOutcome> {
        self.with_connection(move |connection| {
            super::team_provision::provision_viewer(connection, &identity, &project_id)
        })
        .await
    }

    /// Called only after the session handler has matched the identity's
    /// provider-verified email against the allowlist or configured admins.
    pub async fn provision_allowlisted(
        &self,
        identity: labby_auth::VerifiedIdentity,
        email: String,
        role: super::AllowedUserRole,
        admitted_by: super::AllowlistAdmission,
    ) -> AccessStoreResult<super::TeamMemberProvisionOutcome> {
        self.with_connection(move |connection| {
            super::team_provision::provision_allowlisted(
                connection,
                &identity,
                &email,
                role,
                admitted_by,
            )
        })
        .await
    }

    pub async fn provision_mcp_team_member(
        &self,
        identity: labby_auth::VerifiedIdentity,
        email: String,
        team_id: String,
        admitted_by: super::AllowlistAdmission,
    ) -> AccessStoreResult<super::TeamMemberProvisionOutcome> {
        self.with_connection(move |connection| {
            super::team_provision::mcp_team::provision(
                connection,
                &identity,
                &email,
                &team_id,
                &admitted_by,
            )
        })
        .await
    }

    /// [`Self::revoke_allowlisted`] for the account an identity move approved
    /// for `email` at `issuer`: its person may not have picked it up yet.
    pub async fn revoke_moving(
        &self,
        issuer: String,
        email: String,
        revoked_by_fingerprint: String,
    ) -> AccessStoreResult<super::AllowlistRevocationOutcome> {
        self.with_connection(move |connection| {
            match super::identity_move::approved_sign_in(connection, &issuer, &email)? {
                Some((issuer, subject)) => super::team_provision::revoke_sign_in(
                    connection,
                    &issuer,
                    &subject,
                    &revoked_by_fingerprint,
                ),
                None => Ok(super::AllowlistRevocationOutcome::default()),
            }
        })
        .await
    }

    /// Revoke the durable grants allowlist admission created for `identity`.
    /// Called when the allowlist entry that admitted it is removed.
    pub async fn revoke_allowlisted(
        &self,
        identity: labby_auth::VerifiedIdentity,
        revoked_by_fingerprint: String,
    ) -> AccessStoreResult<super::AllowlistRevocationOutcome> {
        self.with_connection(move |connection| {
            super::team_provision::revoke_allowlisted(
                connection,
                &identity,
                &revoked_by_fingerprint,
            )
        })
        .await
    }

    pub async fn authorize_skill_library(
        &self,
        identity: labby_auth::VerifiedIdentity,
        project_id: String,
        permission: super::domain::Permission,
    ) -> AccessStoreResult<LibraryAccessSnapshot> {
        #[cfg(any(test, feature = "testkit"))]
        self.skill_library_authorizations
            .fetch_add(1, Ordering::Relaxed);
        self.with_connection(move |connection| {
            super::authorization::authorize_library(connection, &identity, &project_id, permission)
        })
        .await
    }

    /// Holds SQLite's writer reservation from the current membership read through one
    /// synchronous library commit, linearizing that commit with membership revocation.
    ///
    /// `executor` runs while this task owns the single connection admission permit
    /// *and* the connection mutex, so for its whole duration every access-store
    /// operation process-wide is blocked. It must stay short and synchronous, and it
    /// must never call back into `AccessStore` — doing so deadlocks against the
    /// permit it is already holding.
    pub async fn authorize_skill_library_and_execute<T, E>(
        &self,
        identity: labby_auth::VerifiedIdentity,
        project_id: String,
        permission: super::domain::Permission,
        executor: impl FnOnce(LibraryAccessSnapshot) -> Result<T, E> + Send + 'static,
    ) -> AccessStoreResult<Result<T, E>>
    where
        T: Send + 'static,
        E: Send + 'static,
    {
        #[cfg(any(test, feature = "testkit"))]
        self.skill_library_authorizations
            .fetch_add(1, Ordering::Relaxed);
        self.with_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sqlite_error)?;
            let snapshot = super::authorization::authorize_library_in_transaction(
                &transaction,
                &identity,
                &project_id,
                permission,
            )?;
            let result = executor(snapshot);
            if let Err(error) = transaction.rollback() {
                // The executor has already run and, on success, already committed
                // its own durable state. Reporting the lease rollback as the
                // operation's result would tell the caller a completed commit
                // failed, and the retry would duplicate the work. Record the
                // rollback failure as observability and return the real outcome.
                tracing::error!(
                    project_id,
                    executor_failed = result.is_err(),
                    error = %error,
                    "failed to roll back the Skill Library authorization lease; \
                     the executor outcome is still authoritative"
                );
            }
            Ok(result)
        })
        .await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn skill_library_authorization_count_for_test(&self) -> usize {
        self.skill_library_authorizations.load(Ordering::Relaxed)
    }

    pub async fn authorize_project_management_without_loadout(
        &self,
        identity: labby_auth::VerifiedIdentity,
        project_id: String,
    ) -> AccessStoreResult<()> {
        self.with_connection(move |connection| {
            super::authorization::authorize_management_without_loadout(
                connection,
                &identity,
                &project_id,
            )
        })
        .await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub async fn seed_loadout_roles_for_test(&self) -> AccessStoreResult<()> {
        self.execute_test_statement(
            "INSERT INTO principals VALUES
               ('admin-principal','bootstrap-local','user','active',NULL,2,2),
               ('member-principal','bootstrap-local','user','active',NULL,2,2),
               ('viewer-principal','bootstrap-local','user','active',NULL,2,2);
             INSERT INTO principal_links VALUES
               ('admin-link','admin-principal','local_credential',NULL,NULL,'static-bearer:admin','active',1,1,2,2),
               ('member-link','member-principal','local_credential',NULL,NULL,'static-bearer:member','active',1,1,2,2),
               ('viewer-link','viewer-principal','local_credential',NULL,NULL,'static-bearer:viewer','active',1,1,2,2);
             INSERT INTO projects VALUES
               ('admin-project','bootstrap-local','Admin','active',0,2,2),
               ('member-project','bootstrap-local','Member','active',0,2,2),
               ('viewer-project','bootstrap-local','Viewer','active',0,2,2);
             INSERT INTO project_memberships VALUES
               ('admin-membership','bootstrap-local','admin-project','admin-principal','admin','active','bootstrap-owner',2,2),
               ('member-membership','bootstrap-local','member-project','member-principal','member','active','bootstrap-owner',2,2),
               ('viewer-membership','bootstrap-local','viewer-project','viewer-principal','viewer','active','bootstrap-owner',2,2);
             INSERT INTO organizations VALUES('other-org','Other','active',0,2,2);
             INSERT INTO principals VALUES('other-principal','other-org','user','active',NULL,2,2);
             INSERT INTO projects VALUES('other-project','other-org','Other','active',0,2,2);",
        ).await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub async fn loadout_state_for_test(&self) -> AccessStoreResult<(i64, i64, i64, i64, i64)> {
        self.with_connection(|c| c.query_row("SELECT (SELECT count(*) FROM project_loadouts), (SELECT global_revision FROM access_metadata WHERE singleton=1), (SELECT policy_epoch FROM organizations WHERE organization_id='bootstrap-local'), (SELECT project_policy_epoch FROM projects WHERE project_id='bootstrap-default'), (SELECT count(*) FROM access_audit)", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).map_err(map_sqlite_error)).await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub async fn loadout_audit_for_test(
        &self,
    ) -> AccessStoreResult<(String, String, String, i64, String)> {
        self.with_connection(|c| c.query_row("SELECT action,decision,reason_code,policy_epoch,target_fingerprint FROM access_audit WHERE action='access.project_loadout.assign'", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).map_err(map_sqlite_error)).await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub async fn install_loadout_audit_failure_for_test(&self) -> AccessStoreResult<()> {
        self.execute_test_statement("CREATE TEMP TRIGGER fail_loadout_audit BEFORE INSERT ON access_audit WHEN NEW.action='access.project_loadout.assign' BEGIN SELECT RAISE(ABORT, 'test audit failure'); END;").await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(super) async fn bootstrap_counts_for_test(
        &self,
    ) -> AccessStoreResult<(i64, i64, i64, i64, i64, i64)> {
        self.with_connection(|c| c.query_row("SELECT (SELECT count(*) FROM organizations), (SELECT count(*) FROM principals), (SELECT count(*) FROM principal_links), (SELECT count(*) FROM projects), (SELECT count(*) FROM project_memberships), (SELECT count(*) FROM access_audit)", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).map_err(map_sqlite_error)).await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(super) async fn bootstrap_metadata_for_test(
        &self,
    ) -> AccessStoreResult<(i64, Option<String>)> {
        self.with_connection(|c| c.query_row("SELECT bootstrap_generation, bootstrap_identity_fingerprint FROM access_metadata WHERE singleton=1", [], |r| Ok((r.get(0)?,r.get(1)?))).map_err(map_sqlite_error)).await
    }

    #[cfg(any(test, feature = "testkit"))]
    async fn pragma_for_test(&self, name: &'static str) -> AccessStoreResult<String> {
        self.with_connection(move |connection| {
            let value = connection
                .query_row(&format!("PRAGMA {name}"), [], |row| row.get::<_, Value>(0))
                .map_err(map_sqlite_error)?;
            Ok(match value {
                Value::Text(value) => value,
                Value::Integer(value) => value.to_string(),
                other => format!("{other:?}"),
            })
        })
        .await
    }

    #[cfg(any(test, feature = "testkit"))]
    async fn tables_for_test(&self) -> AccessStoreResult<Vec<String>> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT name FROM sqlite_schema
                     WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )
                .map_err(map_sqlite_error)?;
            statement
                .query_map([], |row| row.get(0))
                .map_err(map_sqlite_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(map_sqlite_error)
        })
        .await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(super) async fn metadata_for_test(&self) -> AccessStoreResult<(i64, String, i64)> {
        self.with_connection(|connection| {
            connection
                .query_row(
                    "SELECT schema_version, schema_fingerprint, global_revision
                     FROM access_metadata WHERE singleton = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(map_sqlite_error)
        })
        .await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub async fn execute_test_statement(&self, sql: &'static str) -> AccessStoreResult<()> {
        self.with_connection(move |connection| {
            connection.execute_batch(sql).map_err(map_sqlite_error)
        })
        .await
    }

    #[cfg(any(test, feature = "testkit"))]
    pub async fn deactivate_principal_for_test(
        &self,
        principal: &'static str,
    ) -> AccessStoreResult<()> {
        let _barrier = self
            .file_stash_principal_gate(principal)
            .write_owned()
            .await;
        self.with_connection(move |connection| {
            connection
                .execute(
                    "UPDATE principals SET status='disabled' WHERE principal_id=?1",
                    [principal],
                )
                .map(|_| ())
                .map_err(map_sqlite_error)
        })
        .await
    }

    #[cfg(any(test, feature = "testkit"))]
    async fn seed_tenant_test_rows(&self) -> AccessStoreResult<()> {
        self.execute_test_statement(
            "INSERT INTO organizations VALUES
               ('org_a', 'A', 'active', 0, 1, 1),
               ('org_b', 'B', 'active', 0, 1, 1);
             INSERT INTO principals VALUES
               ('principal_a', 'org_a', 'user', 'active', NULL, 1, 1),
               ('principal_b', 'org_b', 'user', 'active', NULL, 1, 1);
             INSERT INTO projects VALUES
               ('project_a', 'org_a', 'A', 'active', 0, 1, 1),
               ('project_b', 'org_b', 'B', 'active', 0, 1, 1);",
        )
        .await
    }
}

fn open_connection(
    path: &Path,
    evidence: &super::migrations::MigrationEvidenceSource,
) -> AccessStoreResult<Connection> {
    if !path.is_absolute() || path.file_name().is_none_or(|name| name != "access.db") {
        return Err(AccessStoreError::InsecurePath {
            path: path.to_path_buf(),
        });
    }
    validated_access_path(path).map_err(|_| AccessStoreError::InsecurePath {
        path: path.to_path_buf(),
    })?;
    let parent = path
        .parent()
        .ok_or_else(|| AccessStoreError::InsecurePath {
            path: path.to_path_buf(),
        })?;
    prepare_parent(parent)?;
    validate_existing_store_files(path)?;
    // SQLite ignores busy_timeout when switching into WAL mode, so concurrent
    // first opens hold this lock file until the connection is configured.
    let mut lock_path = path.as_os_str().to_os_string();
    lock_path.push(".lock");
    let init_lock = labby_auth::util::open_restricted_lock_file(Path::new(&lock_path))
        .map_err(|error| AccessStoreError::Unavailable(error.to_string()))?;
    init_lock
        .lock()
        .map_err(|error| AccessStoreError::Unavailable(error.to_string()))?;

    let existed = path.exists();
    if !existed {
        create_restricted_database(path)?;
    }
    validate_store_file(path)?;

    let mut connection = configure_connection(open_nofollow(path)?)?;
    validate_store_file(path)?;
    validate_sidecars(path)?;
    super::migrations::migrate_with_evidence(&mut connection, evidence)?;
    backfill_owner_display_labels(&mut connection)?;
    validate_store_file(path)?;
    validate_sidecars(path)?;
    let validation = connection
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(map_sqlite_error)?;
    super::integrity::validate(&validation)?;
    validation.commit().map_err(map_sqlite_error)?;
    Ok(connection)
}

fn open_existing_current_connection(path: &Path) -> AccessStoreResult<Connection> {
    validate_path_shape(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| AccessStoreError::InsecurePath {
            path: path.to_path_buf(),
        })?;
    validate_secure_parent(parent)?;
    validate_existing_store_files(path)?;
    reject_rollback_journal(path)?;
    validate_store_file(path)?;

    let mut connection = open_nofollow(path)?;
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(map_sqlite_error)?;
    let journal_mode = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
        .map_err(map_sqlite_error)?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(AccessStoreError::IntegrityViolation {
            check: "journal_mode",
        });
    }
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(map_sqlite_error)?;
    let synchronous = connection
        .query_row("PRAGMA synchronous", [], |row| row.get::<_, i64>(0))
        .map_err(map_sqlite_error)?;
    if synchronous != 2 {
        return Err(AccessStoreError::IntegrityViolation {
            check: "synchronous",
        });
    }
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(map_sqlite_error)?;
    let foreign_keys = connection
        .query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
        .map_err(map_sqlite_error)?;
    if foreign_keys != 1 {
        return Err(AccessStoreError::IntegrityViolation {
            check: "foreign_keys",
        });
    }
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(map_sqlite_error)?;
    let version = transaction
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .map_err(map_sqlite_error)?;
    if version > super::migrations::SCHEMA_VERSION {
        return Err(AccessStoreError::UnsupportedSchema {
            found: version,
            supported: super::migrations::SCHEMA_VERSION,
        });
    }
    if version != super::migrations::SCHEMA_VERSION {
        return Err(AccessStoreError::IntegrityViolation {
            check: "schema_version",
        });
    }
    validate_store_file(path)?;
    validate_sidecars(path)?;
    reject_rollback_journal(path)?;
    super::integrity::validate(&transaction)?;
    let bootstrap_generation = transaction
        .query_row(
            "SELECT bootstrap_generation FROM access_metadata WHERE singleton = 1",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(map_sqlite_error)?;
    if bootstrap_generation != 1 {
        return Err(AccessStoreError::IntegrityViolation {
            check: "bootstrap_required",
        });
    }
    transaction.commit().map_err(map_sqlite_error)?;
    validate_store_file(path)?;
    validate_sidecars(path)?;
    reject_rollback_journal(path)?;
    Ok(connection)
}

fn backfill_owner_display_labels(connection: &mut Connection) -> AccessStoreResult<()> {
    connection.execute(
        "UPDATE principals AS p SET display_name=(SELECT substr(o.name,1,122)||' owner' FROM organizations o WHERE o.organization_id=p.organization_id AND o.status='active'),updated_at=unixepoch() WHERE p.kind='user' AND p.status='active' AND (p.display_name IS NULL OR trim(p.display_name)='') AND EXISTS(SELECT 1 FROM project_memberships m JOIN projects project ON project.organization_id=m.organization_id AND project.project_id=m.project_id WHERE m.organization_id=p.organization_id AND m.principal_id=p.principal_id AND m.role='owner' AND m.status='active' AND project.status='active') AND EXISTS(SELECT 1 FROM organizations o WHERE o.organization_id=p.organization_id AND o.status='active')",
        [],
    ).map_err(map_sqlite_error)?;
    Ok(())
}

fn reject_rollback_journal(path: &Path) -> AccessStoreResult<()> {
    let journal = sidecar_path(path, "-journal");
    match std::fs::symlink_metadata(journal) {
        Ok(_) => Err(AccessStoreError::Locked),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AccessStoreError::Unavailable(error.to_string())),
    }
}

fn validate_path_shape(path: &Path) -> AccessStoreResult<()> {
    if !path.is_absolute() || path.file_name().is_none_or(|name| name != "access.db") {
        return Err(AccessStoreError::InsecurePath {
            path: path.to_path_buf(),
        });
    }
    validated_access_path(path).map_err(|_| AccessStoreError::InsecurePath {
        path: path.to_path_buf(),
    })?;
    Ok(())
}

/// Refuse a store path that opening the store would refuse.
pub fn check_access_path(path: &Path) -> AccessStoreResult<()> {
    validated_access_path(path)
        .map(drop)
        .map_err(|()| AccessStoreError::InsecurePath {
            path: path.to_path_buf(),
        })
}

pub(super) fn validated_access_path(path: &Path) -> Result<PathBuf, ()> {
    #[cfg(target_os = "macos")]
    let checked_path = {
        let system_var = Path::new("/var");
        if let Ok(relative) = path.strip_prefix(system_var) {
            let trusted_target = Path::new("/private/var");
            let resolved = std::fs::canonicalize(system_var).map_err(|_| ())?;
            if resolved != trusted_target {
                return Err(());
            }
            trusted_target.join(relative)
        } else {
            path.to_path_buf()
        }
    };
    #[cfg(not(target_os = "macos"))]
    let checked_path = path.to_path_buf();

    labby_runtime::path_safety::reject_existing_symlinks_in_path(&checked_path).map_err(|_| ())?;
    Ok(checked_path)
}

fn open_nofollow(path: &Path) -> AccessStoreResult<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(map_sqlite_error)
}

fn validate_existing_store_files(path: &Path) -> AccessStoreResult<()> {
    if path.exists() {
        validate_store_file(path)?;
    }
    validate_sidecars(path)
}

fn validate_sidecars(path: &Path) -> AccessStoreResult<()> {
    for suffix in ["-wal", "-shm"] {
        let sidecar = sidecar_path(path, suffix);
        match std::fs::symlink_metadata(&sidecar) {
            Ok(_) => validate_store_file(&sidecar)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(AccessStoreError::Unavailable(error.to_string())),
        }
    }
    Ok(())
}

pub(super) fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn prepare_parent(path: &Path) -> AccessStoreResult<()> {
    if path.exists() {
        return validate_secure_parent(path);
    }
    let ancestor = path
        .parent()
        .ok_or_else(|| AccessStoreError::InsecurePath {
            path: path.to_path_buf(),
        })?;
    if !ancestor.exists() {
        return Err(AccessStoreError::MissingParent {
            path: ancestor.to_path_buf(),
        });
    }
    validated_access_path(ancestor).map_err(|_| AccessStoreError::InsecurePath {
        path: ancestor.to_path_buf(),
    })?;
    create_restricted_directory(path)?;
    validate_secure_parent(path)
}

#[cfg(unix)]
fn create_restricted_directory(path: &Path) -> AccessStoreResult<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    builder
        .create(path)
        .map_err(|error| AccessStoreError::Unavailable(error.to_string()))
}

#[cfg(not(unix))]
fn create_restricted_directory(path: &Path) -> AccessStoreResult<()> {
    std::fs::create_dir(path).map_err(|error| AccessStoreError::Unavailable(error.to_string()))
}

#[cfg(unix)]
fn create_restricted_database(path: &Path) -> AccessStoreResult<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map(|_| ())
        .map_err(|error| AccessStoreError::Unavailable(error.to_string()))
}

#[cfg(not(unix))]
fn create_restricted_database(path: &Path) -> AccessStoreResult<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map(|_| ())
        .map_err(|error| AccessStoreError::Unavailable(error.to_string()))
}

fn configure_connection(connection: Connection) -> AccessStoreResult<Connection> {
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(map_sqlite_error)?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(map_sqlite_error)?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(map_sqlite_error)?;
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(map_sqlite_error)?;
    let foreign_keys = connection
        .query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
        .map_err(map_sqlite_error)?;
    if foreign_keys != 1 {
        return Err(AccessStoreError::IntegrityViolation {
            check: "foreign_keys",
        });
    }
    Ok(connection)
}

#[cfg(unix)]
fn ensure_restrictive_permissions(path: &Path) -> AccessStoreResult<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::symlink_metadata(path)
        .map_err(|error| AccessStoreError::Unavailable(error.to_string()))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        return Err(AccessStoreError::InsecurePermissions {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(unix)]
fn validate_secure_parent(path: &Path) -> AccessStoreResult<()> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| AccessStoreError::Unavailable(error.to_string()))?;
    let mode = metadata.permissions().mode() & 0o777;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != nix::unistd::geteuid().as_raw()
        || mode & 0o077 != 0
    {
        return Err(AccessStoreError::InsecurePath {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_secure_parent(_path: &Path) -> AccessStoreResult<()> {
    Ok(())
}

#[cfg(unix)]
fn validate_store_file(path: &Path) -> AccessStoreResult<()> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| AccessStoreError::Unavailable(error.to_string()))?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.uid() != nix::unistd::geteuid().as_raw()
        || metadata.nlink() != 1
    {
        return Err(AccessStoreError::InsecurePath {
            path: path.to_path_buf(),
        });
    }
    ensure_restrictive_permissions(path)
}

#[cfg(not(unix))]
fn validate_store_file(path: &Path) -> AccessStoreResult<()> {
    ensure_restrictive_permissions(path)
}

#[cfg(not(unix))]
fn ensure_restrictive_permissions(_path: &Path) -> AccessStoreResult<()> {
    Ok(())
}

#[cfg(all(unix, test))]
fn restrict_permissions(path: &Path) -> AccessStoreResult<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| AccessStoreError::Unavailable(error.to_string()))
}

#[cfg(all(not(unix), test))]
fn restrict_permissions(_path: &Path) -> AccessStoreResult<()> {
    Ok(())
}

pub fn map_sqlite_error(error: rusqlite::Error) -> AccessStoreError {
    let Some(failure) = error.sqlite_error() else {
        return AccessStoreError::Unavailable(error.to_string());
    };
    if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY {
        return AccessStoreError::ForeignKeyViolation;
    }
    match failure.code {
        ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => AccessStoreError::Locked,
        ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase => AccessStoreError::Corrupt,
        ErrorCode::DiskFull => AccessStoreError::DiskFull,
        ErrorCode::ReadOnly => AccessStoreError::ReadOnly,
        _ => AccessStoreError::Unavailable(error.to_string()),
    }
}

/// [`map_sqlite_error`] for an insert whose id the caller chose: an id that is
/// already in use is a conflict and says nothing about the store's health.
pub(super) fn map_insert_error(what: &'static str, error: rusqlite::Error) -> AccessStoreError {
    let taken = error.sqlite_error().is_some_and(|failure| {
        matches!(
            failure.extended_code,
            rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY | rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
        )
    });
    if taken {
        AccessStoreError::IdentifierTaken(what)
    } else {
        map_sqlite_error(error)
    }
}

#[cfg(test)]
mod tests;
