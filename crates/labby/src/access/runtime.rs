use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

const BOOTSTRAP_WRITER_DEADLINE: std::time::Duration = std::time::Duration::from_millis(100);
// Credential admission shares this writer with audit and policy persistence.
// Give normal concurrent requests the same bounded wait as credential reads.
const SECURITY_ADMISSION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(1);
// First-sign-in allowlist admission and its revocation also share the writer.
// A writer held by an audit or policy commit is ordinary contention, not an
// outage: wait long enough to ride it out, but keep the session read bounded.
const ALLOWLIST_ADMISSION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

use super::bootstrap::{BootstrapOutcome, BootstrapOwnerInput};
use super::credential_verifier::{AccessCredentialAdapter, CredentialReadPool, LiveAuthority};
use super::error::AccessStoreError;
use super::health::{AccessHealthStatus, inspect_health, migration_guidance};
use super::store::AccessStore;
use super::{CredentialSnapshot, IssueCredentialInput, MutationOutcome};
use crate::installation::readiness;

/// A Stash owner resolution that retains the exact domain authority needed to
/// revalidate at the dispatch and commit/open-handle boundaries.
pub(crate) struct FileStashOwnerAuthorization {
    principal: super::AccessPrincipalId,
    store: AccessStore,
    identity: labby_auth::VerifiedIdentity,
    owner: labby_primitives::access::OwnerScope,
    capability: labby_primitives::access::Capability,
    lease: labby_runtime::authority::AuthorityLease,
}

impl std::ops::Deref for FileStashOwnerAuthorization {
    type Target = super::AccessPrincipalId;

    fn deref(&self) -> &Self::Target {
        &self.principal
    }
}

impl FileStashOwnerAuthorization {
    pub(crate) async fn validate_before_commit(
        &self,
    ) -> Result<(), FileStashPrincipalResolutionError> {
        let epochs = super::refresh_authority_epochs(
            &self.store,
            self.identity.clone(),
            self.owner.clone(),
            self.capability,
        )
        .await
        .map_err(|_| FileStashPrincipalResolutionError::IdentityUnavailable)?;
        let now = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| FileStashPrincipalResolutionError::StoreUnavailable)?
                .as_millis(),
        )
        .map_err(|_| FileStashPrincipalResolutionError::StoreUnavailable)?;
        self.lease
            .validate_at(
                labby_runtime::authority::AuthoritySafeBoundary::BeforeCommit,
                now,
                &epochs,
            )
            .map_err(|_| FileStashPrincipalResolutionError::IdentityUnavailable)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AccessSetupReason {
    Missing,
    Uninitialized,
    /// The store is valid but of an older schema. Owner setup does not apply;
    /// the operator runs the offline migration, which keeps every user.
    MigrationRequired {
        found: i64,
    },
    /// An owner bootstrap proof was prepared but not yet consumed. Both
    /// `labby setup` and browser owner setup refuse this state; the operator
    /// must consume or clean up the pending access bootstrap.
    ProofPending,
}

/// The part of an error message that says what is special about this state.
impl std::fmt::Display for AccessSetupReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MigrationRequired { found } => {
                write!(formatter, ": {}", migration_guidance(*found))
            }
            Self::Missing | Self::Uninitialized | Self::ProofPending => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AccessBlockedReason {
    Insecure,
    Corrupt,
    NewerSchema,
    Locked,
    ReadOnly,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AccessRuntimeStatus {
    SetupRequired(AccessSetupReason),
    Ready,
    Blocked(AccessBlockedReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum AccessRuntimeError {
    #[error("access setup is required{0}")]
    SetupRequired(AccessSetupReason),
    #[error("access runtime is blocked")]
    Blocked(AccessBlockedReason),
    #[error("access owner bootstrap conflicts with existing state")]
    BootstrapConflict,
    #[error("access owner bootstrap input is invalid")]
    InvalidBootstrapInput,
    #[error("access runtime lifecycle is unavailable")]
    LifecycleUnavailable,
}

/// Callers hear only that the store is unavailable, so why is said here.
fn sign_in_lookup_failed(error: AccessStoreError) -> AccessRuntimeError {
    tracing::warn!(%error, "the access store could not answer for a sign-in");
    AccessRuntimeError::LifecycleUnavailable
}

/// Why a first-sign-in allowlist admission did not provision.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum AllowlistProvisionError {
    /// The re-check under the access writer no longer admits the identity:
    /// the entry was removed or changed after the caller's first lookup.
    #[error("allowlist admission was withdrawn before provisioning")]
    Withdrawn,
    /// Durable state refuses the admission — a disabled or suspended
    /// membership, Principal, link, Project, or Organization. Expected while
    /// that state stands; retrying cannot help.
    #[error("existing durable state refuses allowlist admission")]
    Refused,
    /// The access writer stayed busy past the admission deadline. The next
    /// session read retries; sustained occurrences point at writer contention.
    #[error("access writer stayed busy past the allowlist admission deadline")]
    WriterBusy,
    /// The access store or its lifecycle is unavailable.
    #[error(transparent)]
    Runtime(AccessRuntimeError),
}

/// Result of [`AccessRuntime::revoke_allowlisted`]. Dropping it releases the
/// admission fence, so callers hold it until their allowlist deletion commits.
#[must_use = "drop only after the allowlist entry has been removed"]
pub(crate) struct AllowlistRevocation {
    pub(crate) outcomes: Vec<super::AllowlistRevocationOutcome>,
    _admission_fence: Option<OwnedSemaphorePermit>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FileStashPrincipalResolutionError {
    #[error("the verified identity has no active durable principal link")]
    IdentityUnavailable,
    #[error(transparent)]
    Runtime(#[from] AccessRuntimeError),
    #[error("the access store could not resolve a principal")]
    StoreUnavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum CredentialLifecycleError {
    #[error("credential request is invalid")]
    Invalid,
    #[error("credential operation is not authorized")]
    NotAuthorized,
    #[error("credential service is unavailable")]
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum TeamMemberProvisionError {
    #[error("team admission is not authorized")]
    NotAuthorized,
    #[error("team admission is unavailable")]
    Unavailable,
}

impl From<AccessStoreError> for TeamMemberProvisionError {
    fn from(error: AccessStoreError) -> Self {
        match error {
            AccessStoreError::NotAuthorized => Self::NotAuthorized,
            _ => Self::Unavailable,
        }
    }
}

/// Lifecycle answer to "would a browser owner bootstrap be accepted now?".
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OwnerBootstrapOffer {
    /// No durable store is initialized and this process owns the lifecycle.
    Available,
    /// An owner already exists; bootstrap is never offered again.
    AlreadyOwned,
    /// A proof-based bootstrap is prepared; only proof consumption may finish it.
    ProofPending,
    /// An older-schema store exists; the operator migrates it offline.
    MigrationRequired,
    /// This process is not the lifecycle owner (or the store is unavailable).
    NotLifecycleOwner,
    /// The store is blocked for another typed reason.
    Blocked(AccessBlockedReason),
}

enum RuntimeState {
    SetupRequired(AccessSetupReason),
    Prepared,
    Ready {
        store: AccessStore,
        credential_reads: CredentialReadPool,
    },
    Blocked(AccessBlockedReason),
}

/// Process-scoped owner of the access-store lifecycle.
///
/// Construction is observational: it never creates or migrates the store. Only the explicit
/// bootstrap operation is allowed to initialize persistence and promote the runtime to `Ready`.
/// A ready store leaves a note outside itself that accounts exist (see `note_accounts`), which
/// tells a later start that a missing store was lost.
#[derive(Clone)]
pub(crate) struct AccessRuntime {
    /// Verified sign-ins, bound once when OAuth is mounted; empty without it.
    sign_ins: Arc<std::sync::OnceLock<labby_auth::sqlite::SqliteStore>>,
    path: Arc<PathBuf>,
    state: Arc<Mutex<RuntimeState>>,
    bootstrap_writer: Arc<Semaphore>,
    /// Accounts were set up here before, but this process started without their store.
    started_without_store: bool,
}

impl AccessRuntime {
    /// Let `access.whoami` read the address a login verified. Every state this
    /// process builds from one OAuth setup shares its store, so the first stays.
    pub(crate) fn bind_sign_ins(&self, store: labby_auth::sqlite::SqliteStore) {
        self.sign_ins.get_or_init(|| store);
    }

    pub(crate) fn sign_ins(&self) -> Option<labby_auth::sqlite::SqliteStore> {
        self.sign_ins.get().cloned()
    }

    pub(crate) async fn provision_team_member(
        &self,
        identity: labby_auth::VerifiedIdentity,
        email: String,
        project_id: String,
    ) -> Result<super::TeamMemberProvisionOutcome, TeamMemberProvisionError> {
        let _writer = self
            .acquire_bootstrap_writer()
            .await
            .map_err(|_| TeamMemberProvisionError::Unavailable)?;
        self.security_store()
            .await
            .map_err(|_| TeamMemberProvisionError::Unavailable)?
            .provision_team_member(identity, email, project_id)
            .await
            .map_err(TeamMemberProvisionError::from)
    }

    pub(crate) async fn provision_team_viewer(
        &self,
        identity: labby_auth::VerifiedIdentity,
        project_id: String,
    ) -> Result<super::TeamMemberProvisionOutcome, AccessRuntimeError> {
        let _writer = self.acquire_bootstrap_writer().await?;
        self.security_store()
            .await?
            .provision_team_viewer(identity, project_id)
            .await
            .map_err(|_| AccessRuntimeError::LifecycleUnavailable)
    }

    /// Admit an allowlisted identity at first sign-in.
    ///
    /// The allowlist lives in the auth database, so `revalidate` re-resolves
    /// the admission under the access writer; what it returns — not the
    /// caller's earlier lookup — is what gets provisioned. An entry removed
    /// between the two lookups therefore admits nothing.
    #[cfg(test)]
    pub(crate) async fn provision_allowlisted<F, Fut>(
        &self,
        identity: labby_auth::VerifiedIdentity,
        email: String,
        revalidate: F,
    ) -> Result<super::TeamMemberProvisionOutcome, AllowlistProvisionError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<(super::AllowedUserRole, super::AllowlistAdmission)>>,
    {
        self.provision_allowlisted_for_team(identity, email, None, revalidate)
            .await
    }

    pub(crate) async fn provision_allowlisted_for_team<F, Fut>(
        &self,
        identity: labby_auth::VerifiedIdentity,
        email: String,
        team_id: Option<String>,
        revalidate: F,
    ) -> Result<super::TeamMemberProvisionOutcome, AllowlistProvisionError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<(super::AllowedUserRole, super::AllowlistAdmission)>>,
    {
        let _writer = self.acquire_allowlist_writer().await?;
        let Some((role, admitted_by)) = revalidate().await else {
            return Err(AllowlistProvisionError::Withdrawn);
        };
        let store = self
            .security_store()
            .await
            .map_err(AllowlistProvisionError::Runtime)?;
        let outcome = if let (
            Some(team_id),
            super::AllowedUserRole::Member,
            super::AllowlistAdmission::AllowlistEntry { .. },
        ) = (&team_id, role, &admitted_by)
        {
            store
                .provision_mcp_team_member(identity, email, team_id.clone(), admitted_by)
                .await
        } else {
            store
                .provision_allowlisted(identity, email, role, admitted_by)
                .await
        };
        outcome.map_err(|error| match error {
            AccessStoreError::NotAuthorized => AllowlistProvisionError::Refused,
            _ => AllowlistProvisionError::Runtime(AccessRuntimeError::LifecycleUnavailable),
        })
    }

    /// Revoke the durable grants allowlist admission created for every
    /// identity the removed email maps to, and for the account that an identity
    /// move keeps for `person`, the issuer and address of who is removed.
    ///
    /// The returned value holds the bootstrap writer: the caller keeps it
    /// alive through its own allowlist deletion so a concurrent first-sign-in
    /// admission, which re-validates the allowlist under the same writer,
    /// cannot slip between the durable revocation and the entry's removal.
    /// A process without a durable store has nothing to revoke and no
    /// admission to fence.
    pub(crate) async fn revoke_allowlisted(
        &self,
        identities: Vec<labby_auth::VerifiedIdentity>,
        person: (String, String),
        revoked_by_fingerprint: String,
    ) -> Result<AllowlistRevocation, AccessRuntimeError> {
        let store = match self.security_store().await {
            Ok(store) => store,
            Err(
                AccessRuntimeError::SetupRequired(_)
                | AccessRuntimeError::Blocked(AccessBlockedReason::Unavailable),
            ) => {
                return Ok(AllowlistRevocation {
                    outcomes: Vec::new(),
                    _admission_fence: None,
                });
            }
            Err(error) => return Err(error),
        };
        let writer = self
            .acquire_allowlist_writer()
            .await
            .map_err(|error| match error {
                AllowlistProvisionError::Runtime(error) => error,
                _ => AccessRuntimeError::LifecycleUnavailable,
            })?;
        let mut outcomes = Vec::with_capacity(identities.len() + 1);
        for identity in identities {
            outcomes.push(
                store
                    .revoke_allowlisted(identity, revoked_by_fingerprint.clone())
                    .await
                    .map_err(|_| AccessRuntimeError::LifecycleUnavailable)?,
            );
        }
        let (issuer, email) = person;
        outcomes.push(
            store
                .revoke_moving(issuer, email, revoked_by_fingerprint)
                .await
                .map_err(|_| AccessRuntimeError::LifecycleUnavailable)?,
        );
        Ok(AllowlistRevocation {
            outcomes,
            _admission_fence: Some(writer),
        })
    }

    /// The bootstrap writer with the allowlist admission deadline, telling a
    /// busy writer (retry on the next session read) apart from a closed one.
    async fn acquire_allowlist_writer(
        &self,
    ) -> Result<OwnedSemaphorePermit, AllowlistProvisionError> {
        match tokio::time::timeout(
            ALLOWLIST_ADMISSION_DEADLINE,
            Arc::clone(&self.bootstrap_writer).acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(_)) => Err(AllowlistProvisionError::Runtime(
                AccessRuntimeError::LifecycleUnavailable,
            )),
            Err(_) => Err(AllowlistProvisionError::WriterBusy),
        }
    }

    /// The store, or none while there are no accounts yet.
    async fn store_if_set_up(&self) -> Result<Option<AccessStore>, AccessRuntimeError> {
        match self.store().await {
            Ok(store) => Ok(Some(store)),
            Err(AccessRuntimeError::SetupRequired(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Give someone who proved `email` at the current login the account the
    /// operator approved for them.
    pub(crate) async fn use_identity_move(
        &self,
        identity: labby_auth::VerifiedIdentity,
        email: String,
    ) -> Result<super::identity_move::MoveOutcome, AccessRuntimeError> {
        use super::identity_move::{MoveOutcome, MoveRefusal};
        let Some(store) = self.store_if_set_up().await? else {
            return Ok(MoveOutcome::NotExpected);
        };
        let waits = store
            .identity_move_waits(identity.clone(), email.clone())
            .await
            .map_err(sign_in_lookup_failed)?;
        match waits {
            None => return Ok(MoveOutcome::NotExpected),
            // Only says what happened to the account that was approved.
            Some(false) => {
                return store
                    .use_identity_move(identity, email)
                    .await
                    .map_err(sign_in_lookup_failed);
            }
            Some(true) => {}
        }
        // Letting them in without it would give them another account.
        let busy = MoveOutcome::Refused(MoveRefusal::Busy);
        let _writer = match self.acquire_writer(ALLOWLIST_ADMISSION_DEADLINE).await {
            Ok(writer) => writer,
            Err(error) => {
                tracing::warn!(%error, "an approved identity move has to wait for another change");
                return Ok(busy);
            }
        };
        match store.use_identity_move(identity, email).await {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                tracing::error!(%error, "an approved identity move could not be stored");
                Ok(busy)
            }
        }
    }

    /// Why this person must not sign in, whoever admitted them.
    pub(crate) async fn sign_in_refusal(
        &self,
        identity: labby_auth::VerifiedIdentity,
        email: String,
    ) -> Result<Option<super::identity_move::MoveRefusal>, AccessRuntimeError> {
        let Some(store) = self.store_if_set_up().await? else {
            return Ok(None);
        };
        store
            .sign_in_refusal(identity, email)
            .await
            .map_err(sign_in_lookup_failed)
    }

    /// The subject a person who moved to another login first signed in with.
    pub(crate) async fn first_subject(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> Result<Option<String>, AccessRuntimeError> {
        let Some(store) = self.store_if_set_up().await? else {
            return Ok(None);
        };
        store
            .first_subject(identity)
            .await
            .map_err(sign_in_lookup_failed)
    }

    /// Whether this sign-in holds `platform.manage` now. `false` before access
    /// is set up, and for one that was withdrawn.
    pub(crate) async fn manages_platform(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> Result<bool, AccessRuntimeError> {
        let Some(store) = self.store_if_set_up().await? else {
            return Ok(false);
        };
        match store.session_authority(identity).await {
            Ok(snapshot) => Ok(snapshot.platform_administrator),
            Err(AccessStoreError::IdentityUnavailable) => Ok(false),
            Err(error) => Err(sign_in_lookup_failed(error)),
        }
    }

    async fn security_store(&self) -> Result<AccessStore, AccessRuntimeError> {
        match &*self.state.lock().await {
            RuntimeState::Ready { store, .. } => Ok(store.clone()),
            RuntimeState::Prepared => AccessStore::open((*self.path).clone())
                .await
                .map_err(|_| AccessRuntimeError::LifecycleUnavailable),
            RuntimeState::SetupRequired(reason) => Err(AccessRuntimeError::SetupRequired(*reason)),
            RuntimeState::Blocked(reason) => Err(AccessRuntimeError::Blocked(*reason)),
        }
    }

    pub(crate) async fn session_authority(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> Result<super::read::SessionAuthoritySnapshot, AccessRuntimeError> {
        self.security_store()
            .await?
            .session_authority(identity)
            .await
            .map_err(|_| AccessRuntimeError::LifecycleUnavailable)
    }

    pub(crate) async fn admit_security_operation(
        &self,
        class: String,
        bucket: [u8; 32],
        now: i64,
        window_seconds: i64,
        limit: i64,
    ) -> Result<bool, AccessRuntimeError> {
        let _writer = self.acquire_writer(SECURITY_ADMISSION_DEADLINE).await?;
        self.security_store()
            .await?
            .admit_security_operation(class, bucket, now, window_seconds, limit)
            .await
            .map_err(|_| AccessRuntimeError::LifecycleUnavailable)
    }

    /// Read-only check of an admission bucket. Unlike
    /// [`Self::admit_security_operation`] it never consumes an attempt, so
    /// callers can gate on the budget and charge it only for failures.
    pub(crate) async fn security_operation_exhausted(
        &self,
        class: String,
        bucket: [u8; 32],
        now: i64,
        window_seconds: i64,
        limit: i64,
    ) -> Result<bool, AccessRuntimeError> {
        self.security_store()
            .await?
            .security_operation_exhausted(class, bucket, now, window_seconds, limit)
            .await
            .map_err(|_| AccessRuntimeError::LifecycleUnavailable)
    }

    pub(crate) async fn record_security_event(
        &self,
        event_kind: String,
        decision: String,
        reason: String,
        target: [u8; 32],
        peer: Option<[u8; 32]>,
        now: i64,
    ) -> Result<(), AccessRuntimeError> {
        let _writer = self.acquire_bootstrap_writer().await?;
        self.security_store()
            .await?
            .record_security_event(event_kind, decision, reason, target, peer, now)
            .await
            .map_err(|_| AccessRuntimeError::LifecycleUnavailable)
    }

    /// Record a security event whose loss must be observable but must not
    /// change the caller's decision. Returns whether the event was durable.
    ///
    /// The warning is deliberately redacted: it names only the static event
    /// vocabulary and the runtime error class, never credential ids, target
    /// fingerprints, secrets, or digests.
    pub(crate) async fn record_security_event_or_warn(
        &self,
        event_kind: &'static str,
        decision: &'static str,
        reason: &'static str,
        target: [u8; 32],
        peer: Option<[u8; 32]>,
        now: i64,
    ) -> bool {
        match self
            .record_security_event(
                event_kind.into(),
                decision.into(),
                reason.into(),
                target,
                peer,
                now,
            )
            .await
        {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    subsystem = "access.security",
                    event_kind,
                    decision,
                    reason,
                    error = %error,
                    "security event not recorded"
                );
                false
            }
        }
    }

    pub(crate) async fn record_bootstrap_semantic_failure(
        &self,
        proof_id: String,
        proof_digest: [u8; 32],
        now: i64,
    ) -> Result<i64, AccessRuntimeError> {
        let _writer = self.acquire_bootstrap_writer().await?;
        self.security_store()
            .await?
            .record_bootstrap_semantic_failure(proof_id, proof_digest, now)
            .await
            .map_err(|_| AccessRuntimeError::LifecycleUnavailable)
    }
    /// Constructs a conservative non-I/O runtime for state containers that are not process
    /// lifecycle owners. Production serve wiring must replace this with `initialize`.
    pub(crate) fn blocked_unavailable() -> Self {
        Self {
            sign_ins: Arc::default(),
            // A blocked non-owner can never open or bootstrap this path. Keeping
            // the sentinel internal avoids platform-specific fake absolute paths.
            path: Arc::new(PathBuf::new()),
            state: Arc::new(Mutex::new(RuntimeState::Blocked(
                AccessBlockedReason::Unavailable,
            ))),
            bootstrap_writer: Arc::new(Semaphore::new(1)),
            started_without_store: false,
        }
    }

    /// Test-only runtime pinned to one blocked reason, for adapters that must
    /// prove their typed store-failure mapping without a real store.
    #[cfg(test)]
    pub(crate) fn blocked_for_test(reason: AccessBlockedReason) -> Self {
        let runtime = Self::blocked_unavailable();
        *runtime
            .state
            .try_lock()
            .expect("fresh runtime state is unlocked") = RuntimeState::Blocked(reason);
        runtime
    }

    pub(crate) async fn initialize(path: PathBuf) -> Self {
        let mut state = observe_state(&path).await;
        for _ in 0..20 {
            if !matches!(state, RuntimeState::Blocked(AccessBlockedReason::Locked)) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            state = observe_state(&path).await;
        }
        if let RuntimeState::Blocked(reason) = state {
            tracing::warn!(?reason, "access runtime initialization blocked");
            state = RuntimeState::Blocked(reason);
        }
        if let RuntimeState::SetupRequired(AccessSetupReason::MigrationRequired { found }) = state {
            tracing::warn!(
                found_schema = found,
                required_schema = super::migrations::SCHEMA_VERSION,
                "{}",
                migration_guidance(found)
            );
        }
        let started_without_store = matches!(
            state,
            RuntimeState::SetupRequired(AccessSetupReason::Missing)
        ) && path.parent().is_some_and(readiness::had_accounts);
        if started_without_store {
            tracing::warn!(
                subsystem = "access",
                phase = "initialize",
                "access.db is missing, but accounts were set up in this installation before; stop Labby and restore the file from a backup, or set up the owner again"
            );
        }
        if matches!(state, RuntimeState::Ready { .. }) {
            note_accounts(&path);
        }
        let runtime = Self {
            sign_ins: Arc::default(),
            path: Arc::new(path),
            state: Arc::new(Mutex::new(state)),
            bootstrap_writer: Arc::new(Semaphore::new(1)),
            started_without_store,
        };
        runtime
    }

    pub(crate) async fn status(&self) -> AccessRuntimeStatus {
        match &*self.state.lock().await {
            RuntimeState::SetupRequired(reason) => AccessRuntimeStatus::SetupRequired(*reason),
            RuntimeState::Prepared => {
                AccessRuntimeStatus::SetupRequired(AccessSetupReason::ProofPending)
            }
            RuntimeState::Ready { .. } => AccessRuntimeStatus::Ready,
            RuntimeState::Blocked(reason) => AccessRuntimeStatus::Blocked(*reason),
        }
    }

    /// Whether the accounts that were set up here are still gone. `false` for an
    /// installation that never had any, and after the owner was set up again.
    pub(crate) async fn lost_its_store(&self) -> bool {
        self.started_without_store
            && matches!(
                &*self.state.lock().await,
                RuntimeState::SetupRequired(AccessSetupReason::Missing)
            )
    }

    /// Whether this process would accept a browser owner bootstrap right now.
    ///
    /// Observed under the same lifecycle lock that `bootstrap_owner` takes, and
    /// classified exactly as `bootstrap_owner_owned` branches, so a surface that
    /// offers bootstrap only on [`OwnerBootstrapOffer::Available`] never offers
    /// it in a state the operation refuses.
    pub(crate) async fn owner_bootstrap_offer(&self) -> OwnerBootstrapOffer {
        match &*self.state.lock().await {
            RuntimeState::SetupRequired(AccessSetupReason::MigrationRequired { .. }) => {
                OwnerBootstrapOffer::MigrationRequired
            }
            RuntimeState::SetupRequired(_) => OwnerBootstrapOffer::Available,
            RuntimeState::Prepared => OwnerBootstrapOffer::ProofPending,
            RuntimeState::Ready { .. } => OwnerBootstrapOffer::AlreadyOwned,
            RuntimeState::Blocked(AccessBlockedReason::Unavailable) => {
                OwnerBootstrapOffer::NotLifecycleOwner
            }
            RuntimeState::Blocked(reason) => OwnerBootstrapOffer::Blocked(*reason),
        }
    }

    /// Returns a handle only while the runtime is atomically observed as Ready.
    ///
    /// Once Ready handles can be issued, this lifecycle never transitions back to Blocked or
    /// SetupRequired. Future enforcement must treat a process restart as the boundary for
    /// re-observing persistent store health.
    pub(crate) async fn store(&self) -> Result<AccessStore, AccessRuntimeError> {
        match &*self.state.lock().await {
            RuntimeState::Ready { store, .. } => Ok(store.clone()),
            RuntimeState::SetupRequired(reason) => Err(AccessRuntimeError::SetupRequired(*reason)),
            RuntimeState::Prepared => Err(AccessRuntimeError::SetupRequired(
                AccessSetupReason::ProofPending,
            )),
            RuntimeState::Blocked(reason) => Err(AccessRuntimeError::Blocked(*reason)),
        }
    }

    pub(crate) async fn resolve_file_stash_principal(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> Result<super::AccessPrincipalId, FileStashPrincipalResolutionError> {
        self.store()
            .await?
            .resolve_file_stash_principal(identity)
            .await
            .map_err(|error| match error {
                AccessStoreError::IdentityUnavailable | AccessStoreError::NotAuthorized => {
                    FileStashPrincipalResolutionError::IdentityUnavailable
                }
                _ => FileStashPrincipalResolutionError::StoreUnavailable,
            })
    }

    /// Resolve a typed Stash owner only after current domain authorization.
    /// Personal remains the default and retains the historical principal key;
    /// Team storage keys are explicitly namespaced and cannot collide.
    pub(crate) async fn authorize_file_stash_owner(
        &self,
        identity: labby_auth::VerifiedIdentity,
        ceiling: super::AuthorityCeiling,
        owner: labby_primitives::access::OwnerScope,
        action: &str,
        capability: labby_primitives::access::Capability,
        now_millis: u64,
    ) -> Result<FileStashOwnerAuthorization, FileStashPrincipalResolutionError> {
        self.authorize_owner(
            "stash",
            labby_primitives::access::ResourceFamily::Stash,
            identity,
            ceiling,
            owner,
            action,
            capability,
            now_millis,
        )
        .await
    }

    /// [`Self::authorize_file_stash_owner`] for another `service` whose things
    /// belong to people.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn authorize_owner(
        &self,
        service: &str,
        family: labby_primitives::access::ResourceFamily,
        identity: labby_auth::VerifiedIdentity,
        ceiling: super::AuthorityCeiling,
        owner: labby_primitives::access::OwnerScope,
        action: &str,
        capability: labby_primitives::access::Capability,
        now_millis: u64,
    ) -> Result<FileStashOwnerAuthorization, FileStashPrincipalResolutionError> {
        use labby_primitives::access::{ActionRef, ResourceId, ResourceRef};
        let store = self.store().await?;
        let personal_principal =
            if let labby_primitives::access::OwnerScope::Personal(expected) = &owner {
                let principal = store
                    .resolve_file_stash_principal(identity.clone())
                    .await
                    .map_err(|_| FileStashPrincipalResolutionError::IdentityUnavailable)?;
                (principal.as_str() == expected.as_str())
                    .then_some(principal)
                    .ok_or(FileStashPrincipalResolutionError::IdentityUnavailable)
                    .map(Some)?
            } else {
                None
            };
        let action_ref = ActionRef::new(service, action)
            .map_err(|_| FileStashPrincipalResolutionError::IdentityUnavailable)?;
        let lease = super::authorize_action(
            &store,
            super::AuthorityRequest::new(
                identity.clone(),
                super::ActionAuthoritySpec::SCHEMA_VERSION,
                action_ref.clone(),
                ResourceRef::new(
                    owner.clone(),
                    family,
                    ResourceId::new(owner.id())
                        .map_err(|_| FileStashPrincipalResolutionError::IdentityUnavailable)?,
                ),
                ceiling,
                None,
                now_millis,
                vec![
                    labby_runtime::authority::AuthoritySafeBoundary::BeforeDispatch,
                    labby_runtime::authority::AuthoritySafeBoundary::BeforeCommit,
                ],
                vec![super::ActionAuthoritySpec::new(
                    action_ref, family, capability,
                )],
            ),
        )
        .await
        .map_err(|_| FileStashPrincipalResolutionError::IdentityUnavailable)?;
        let principal = if let Some(principal) = personal_principal {
            principal
        } else {
            let key = match &owner {
                labby_primitives::access::OwnerScope::Team(id) => format!("team:{}", id.as_str()),
                labby_primitives::access::OwnerScope::Project(id) => {
                    format!("project:{}", id.as_str())
                }
                labby_primitives::access::OwnerScope::Installation(id) => {
                    format!("installation:{}", id.as_str())
                }
                labby_primitives::access::OwnerScope::Personal(_) => unreachable!(),
            };
            super::AccessPrincipalId(key)
        };
        let epochs =
            super::refresh_authority_epochs(&store, identity.clone(), owner.clone(), capability)
                .await
                .map_err(|_| FileStashPrincipalResolutionError::IdentityUnavailable)?;
        lease
            .validate_at(
                labby_runtime::authority::AuthoritySafeBoundary::BeforeDispatch,
                now_millis,
                &epochs,
            )
            .map_err(|_| FileStashPrincipalResolutionError::IdentityUnavailable)?;
        Ok(FileStashOwnerAuthorization {
            principal,
            store,
            identity,
            owner,
            capability,
            lease,
        })
    }

    pub(crate) async fn resolve_file_stash_owner(
        &self,
        identity: labby_auth::VerifiedIdentity,
        ceiling: super::AuthorityCeiling,
        owner: labby_primitives::access::OwnerScope,
        action: &str,
        capability: labby_primitives::access::Capability,
        now_millis: u64,
    ) -> Result<super::AccessPrincipalId, FileStashPrincipalResolutionError> {
        self.authorize_file_stash_owner(identity, ceiling, owner, action, capability, now_millis)
            .await
            .map(|authorization| authorization.principal)
    }

    pub(crate) async fn resolve_and_lease_file_stash_principal(
        &self,
        identity: labby_auth::VerifiedIdentity,
    ) -> Result<
        (
            super::AccessPrincipalId,
            super::ActiveFileStashPrincipalLease,
        ),
        FileStashPrincipalResolutionError,
    > {
        self.store()
            .await?
            .resolve_and_lease_file_stash_principal(identity)
            .await
            .map_err(|error| match error {
                AccessStoreError::IdentityUnavailable | AccessStoreError::NotAuthorized => {
                    FileStashPrincipalResolutionError::IdentityUnavailable
                }
                _ => FileStashPrincipalResolutionError::StoreUnavailable,
            })
    }

    pub(crate) async fn resolve_and_lease_file_stash_participants(
        &self,
        identity: labby_auth::VerifiedIdentity,
        recipient: String,
    ) -> Result<
        (
            super::AccessPrincipalId,
            super::AccessPrincipalId,
            super::ActiveFileStashPrincipalLease,
        ),
        FileStashPrincipalResolutionError,
    > {
        self.store()
            .await?
            .resolve_and_lease_file_stash_participants(identity, recipient)
            .await
            .map_err(|error| match error {
                AccessStoreError::IdentityUnavailable | AccessStoreError::NotAuthorized => {
                    FileStashPrincipalResolutionError::IdentityUnavailable
                }
                _ => FileStashPrincipalResolutionError::StoreUnavailable,
            })
    }

    pub(crate) async fn lease_active_file_stash_principal(
        &self,
        principal: super::AccessPrincipalId,
    ) -> Result<super::ActiveFileStashPrincipalLease, FileStashPrincipalResolutionError> {
        self.store()
            .await?
            .lease_active_file_stash_principal(principal)
            .await
            .map_err(|error| match error {
                AccessStoreError::IdentityUnavailable | AccessStoreError::NotAuthorized => {
                    FileStashPrincipalResolutionError::IdentityUnavailable
                }
                _ => FileStashPrincipalResolutionError::StoreUnavailable,
            })
    }

    /// Resolve an opaque transport-supplied recipient ID only after the
    /// AccessStore has proved that it names an active principal. Keeping the
    /// constructor inside this authority boundary prevents adapters from
    /// treating untrusted text as a durable identity.
    pub(crate) async fn resolve_active_file_stash_recipient(
        &self,
        value: String,
    ) -> Result<
        (
            super::AccessPrincipalId,
            super::ActiveFileStashPrincipalLease,
        ),
        FileStashPrincipalResolutionError,
    > {
        let value = value.trim();
        if value.is_empty() || value.len() > 255 || value.chars().any(char::is_control) {
            return Err(FileStashPrincipalResolutionError::IdentityUnavailable);
        }
        let principal = super::AccessPrincipalId(value.to_owned());
        let lease = self
            .lease_active_file_stash_principal(principal.clone())
            .await?;
        Ok((principal, lease))
    }

    /// The name people know a recipient by, for a question about sharing.
    pub(crate) async fn file_stash_recipient_name(
        &self,
        principal: super::AccessPrincipalId,
    ) -> Result<Option<String>, FileStashPrincipalResolutionError> {
        self.store()
            .await?
            .file_stash_recipient_name(principal)
            .await
            .map_err(|_| FileStashPrincipalResolutionError::StoreUnavailable)
    }

    pub(super) async fn credential_reads(&self) -> Result<CredentialReadPool, AccessRuntimeError> {
        match &*self.state.lock().await {
            RuntimeState::Ready {
                credential_reads, ..
            } => Ok(credential_reads.clone()),
            RuntimeState::SetupRequired(reason) => Err(AccessRuntimeError::SetupRequired(*reason)),
            RuntimeState::Prepared => Err(AccessRuntimeError::SetupRequired(
                AccessSetupReason::ProofPending,
            )),
            RuntimeState::Blocked(reason) => Err(AccessRuntimeError::Blocked(*reason)),
        }
    }

    /// Serializes bootstrap orchestration before it enters the access-store
    /// transaction. Callers acquire Gateway publication leases first; the
    /// returned permit must remain alive through the SQLite commit.
    pub(crate) async fn acquire_bootstrap_writer(
        &self,
    ) -> Result<OwnedSemaphorePermit, AccessRuntimeError> {
        self.acquire_writer(BOOTSTRAP_WRITER_DEADLINE).await
    }

    async fn acquire_writer(
        &self,
        deadline: std::time::Duration,
    ) -> Result<OwnedSemaphorePermit, AccessRuntimeError> {
        tokio::time::timeout(deadline, Arc::clone(&self.bootstrap_writer).acquire_owned())
            .await
            .map_err(|_| AccessRuntimeError::LifecycleUnavailable)?
            .map_err(|_| AccessRuntimeError::LifecycleUnavailable)
    }

    /// Consume the sole prepared proof without exposing general store access
    /// before an owner exists, then promote this process to Ready only after
    /// the durable transaction commits and the current store reopens cleanly.
    pub(crate) async fn consume_prepared_bootstrap(
        &self,
        input: super::ConsumeBootstrapInput,
    ) -> Result<MutationOutcome, AccessStoreError> {
        let mut state = self.state.lock().await;
        let store = match &*state {
            RuntimeState::Prepared => {
                // `Prepared` was classified from an exact current-schema
                // observational health check. Use the normal secure opener for
                // the one permitted writer transaction; the non-migrating
                // opener intentionally requires an already-owned store.
                AccessStore::open((*self.path).clone())
                    .await
                    .inspect_err(|_error| {
                        tracing::warn!(phase = "open_prepared", "bootstrap promotion failed");
                    })?
            }
            RuntimeState::Ready { store, .. } => store.clone(),
            RuntimeState::SetupRequired(_) => return Err(AccessStoreError::NotAuthorized),
            RuntimeState::Blocked(_) => return Err(AccessStoreError::Locked),
        };
        let outcome = store
            .consume_bootstrap_proof(input)
            .await
            .inspect_err(|_error| {
                tracing::warn!(phase = "consume_transaction", "bootstrap promotion failed");
            })?;
        // The just-committed WAL may not admit new connections until this
        // writer is dropped. Reuse its already-validated connection for the
        // remainder of this process; restart rebuilds the normal read pool.
        let credential_reads = CredentialReadPool::from_store(store.clone());
        *state = RuntimeState::Ready {
            store,
            credential_reads,
        };
        note_accounts(&self.path);
        Ok(outcome)
    }

    pub(crate) async fn reconcile_project_policy(
        &self,
        project_id: String,
        fingerprint: [u8; 32],
    ) -> Result<u64, AccessRuntimeError> {
        // Product authorities call this only after acquiring the Gateway
        // publication lease. Keep the writer alive through the SQLite commit,
        // establishing lease -> runtime writer -> transaction lock order.
        let _writer = self.acquire_bootstrap_writer().await?;
        let store = self.store().await?;
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| AccessRuntimeError::LifecycleUnavailable)?
                .as_secs(),
        )
        .map_err(|_| AccessRuntimeError::LifecycleUnavailable)?;
        let epoch = store
            .reconcile_project_policy(project_id, fingerprint, now)
            .await
            .map_err(|_| AccessRuntimeError::LifecycleUnavailable)?;
        u64::try_from(epoch).map_err(|_| AccessRuntimeError::LifecycleUnavailable)
    }

    /// Builds the three auth adapters over this process-owned runtime and an
    /// injected live published-policy authority. The adapter is cheap to clone
    /// and intentionally contains no authorization-result cache.
    pub(crate) fn credential_adapter(
        &self,
        live: Arc<dyn LiveAuthority>,
    ) -> Arc<AccessCredentialAdapter> {
        Arc::new(AccessCredentialAdapter::new(self.clone(), live))
    }

    pub(crate) async fn issue_project_credential(
        &self,
        input: IssueCredentialInput,
    ) -> Result<MutationOutcome, CredentialLifecycleError> {
        self.store()
            .await
            .map_err(|_| CredentialLifecycleError::Unavailable)?
            .issue_project_credential(input)
            .await
            .map_err(credential_runtime_error)
    }

    pub(crate) async fn introspect_project_credential(
        &self,
        credential_id: String,
        credential_generation: i64,
        now: i64,
    ) -> Result<Option<CredentialSnapshot>, CredentialLifecycleError> {
        self.store()
            .await
            .map_err(|_| CredentialLifecycleError::Unavailable)?
            .introspect_project_credential(credential_id, credential_generation, now)
            .await
            .map_err(credential_runtime_error)
    }

    pub(crate) async fn revoke_project_credential(
        &self,
        actor_id: String,
        actor_generation: i64,
        target_id: String,
        now: i64,
    ) -> Result<MutationOutcome, CredentialLifecycleError> {
        self.store()
            .await
            .map_err(|_| CredentialLifecycleError::Unavailable)?
            .revoke_project_credential(actor_id, actor_generation, target_id, now)
            .await
            .map_err(credential_runtime_error)
    }

    pub(crate) async fn bootstrap_owner(
        &self,
        input: BootstrapOwnerInput,
    ) -> Result<BootstrapOutcome, AccessRuntimeError> {
        // The owned task is the single-flight lifecycle operation. If the initiating request is
        // cancelled after SQLite starts work, this task still observes completion and installs
        // the authoritative Ready state.
        let runtime = self.clone();
        tokio::spawn(async move { runtime.bootstrap_owner_owned(input).await })
            .await
            .map_err(|error| {
                // A panic here must not become a silent 503-class failure.
                if error.is_panic() {
                    tracing::error!(
                        subsystem = "access",
                        phase = "bootstrap_owner",
                        "access owner bootstrap task panicked"
                    );
                } else {
                    tracing::warn!(
                        subsystem = "access",
                        phase = "bootstrap_owner",
                        "access owner bootstrap task was cancelled"
                    );
                }
                AccessRuntimeError::LifecycleUnavailable
            })?
    }

    async fn bootstrap_owner_owned(
        &self,
        input: BootstrapOwnerInput,
    ) -> Result<BootstrapOutcome, AccessRuntimeError> {
        let mut state = self.state.lock().await;
        let store = match &*state {
            RuntimeState::Ready { store, .. } => {
                return store
                    .bootstrap_owner(input)
                    .await
                    .map_err(|error| runtime_error(&state, Some(&error)));
            }
            RuntimeState::SetupRequired(_) => match AccessStore::open((*self.path).clone()).await {
                Ok(store) => store,
                Err(error) => {
                    *state = observe_state(&self.path).await;
                    return Err(runtime_error(&state, Some(&error)));
                }
            },
            RuntimeState::Prepared => {
                return Err(AccessRuntimeError::BootstrapConflict);
            }
            RuntimeState::Blocked(reason) => return Err(AccessRuntimeError::Blocked(*reason)),
        };

        let outcome = match store.bootstrap_owner(input).await {
            Ok(outcome) => outcome,
            Err(error) => {
                *state = observe_state(&self.path).await;
                return Err(runtime_error(&state, Some(&error)));
            }
        };
        // Reopen through the non-migrating seam so promotion proves the same invariant required
        // during normal process initialization.
        let ready = match AccessStore::open_existing_current((*self.path).clone()).await {
            Ok(store) => store,
            Err(error) => {
                *state = observe_state(&self.path).await;
                return Err(runtime_error(&state, Some(&error)));
            }
        };
        let credential_reads = CredentialReadPool::open(&self.path)
            .await
            .map_err(|_| AccessRuntimeError::LifecycleUnavailable)?;
        *state = RuntimeState::Ready {
            store: ready,
            credential_reads,
        };
        note_accounts(&self.path);
        Ok(outcome)
    }
}

/// The accounts work without this note, so a failure only costs the later
/// report of a missing store.
fn note_accounts(store: &Path) {
    if let Some(root) = store.parent()
        && let Err(error) = readiness::note_accounts(root)
    {
        tracing::debug!(
            subsystem = "access",
            %error,
            "could not note that accounts are set up"
        );
    }
}

async fn observe_state(path: &Path) -> RuntimeState {
    let health_path = path.to_path_buf();
    let health = match tokio::task::spawn_blocking(move || inspect_health(&health_path)).await {
        Ok(health) => health,
        Err(_) => return RuntimeState::Blocked(AccessBlockedReason::Unavailable),
    };
    match health.status {
        AccessHealthStatus::Missing => RuntimeState::SetupRequired(AccessSetupReason::Missing),
        AccessHealthStatus::Uninitialized => {
            RuntimeState::SetupRequired(AccessSetupReason::Uninitialized)
        }
        AccessHealthStatus::MigrationRequired { found } => {
            RuntimeState::SetupRequired(AccessSetupReason::MigrationRequired { found })
        }
        AccessHealthStatus::Prepared => RuntimeState::Prepared,
        AccessHealthStatus::Ready => {
            match AccessStore::open_existing_current(path.to_path_buf()).await {
                Ok(store) => RuntimeState::Ready {
                    credential_reads: CredentialReadPool::from_store(store.clone()),
                    store,
                },
                Err(error) => RuntimeState::Blocked(blocked_reason(&error)),
            }
        }
        AccessHealthStatus::Insecure => RuntimeState::Blocked(AccessBlockedReason::Insecure),
        AccessHealthStatus::Corrupt => RuntimeState::Blocked(AccessBlockedReason::Corrupt),
        AccessHealthStatus::NewerSchema => RuntimeState::Blocked(AccessBlockedReason::NewerSchema),
        AccessHealthStatus::Locked => RuntimeState::Blocked(AccessBlockedReason::Locked),
        AccessHealthStatus::ReadOnly => RuntimeState::Blocked(AccessBlockedReason::ReadOnly),
        AccessHealthStatus::Unavailable => RuntimeState::Blocked(AccessBlockedReason::Unavailable),
    }
}

fn blocked_reason(error: &AccessStoreError) -> AccessBlockedReason {
    match error {
        AccessStoreError::InsecurePath { .. } | AccessStoreError::InsecurePermissions { .. } => {
            AccessBlockedReason::Insecure
        }
        AccessStoreError::Corrupt
        | AccessStoreError::IntegrityViolation { .. }
        | AccessStoreError::MalformedVocabulary
        | AccessStoreError::ForeignKeyViolation => AccessBlockedReason::Corrupt,
        AccessStoreError::UnsupportedSchema { .. } => AccessBlockedReason::NewerSchema,
        AccessStoreError::MigrationApprovalRequired { .. } => AccessBlockedReason::Unavailable,
        AccessStoreError::MigrationEvidenceInvalid { .. } => AccessBlockedReason::Unavailable,
        AccessStoreError::Locked => AccessBlockedReason::Locked,
        AccessStoreError::ReadOnly => AccessBlockedReason::ReadOnly,
        AccessStoreError::DiskFull
        | AccessStoreError::MissingParent { .. }
        | AccessStoreError::BootstrapConflict
        | AccessStoreError::InvalidBootstrapInput
        | AccessStoreError::InvalidTeamInput
        | AccessStoreError::TeamUnavailable
        | AccessStoreError::TeamCredentialBindingUnavailable
        | AccessStoreError::IdentifierTaken(_)
        | AccessStoreError::TeamMembershipExists
        | AccessStoreError::ProjectionWatermarkRegressed
        | AccessStoreError::LastActiveTeamOwner
        | AccessStoreError::IdentityUnavailable
        | AccessStoreError::ProjectAccessUnavailable
        | AccessStoreError::NotAuthorized
        | AccessStoreError::InvalidProjectLoadoutInput
        | AccessStoreError::ProjectLoadoutConflict
        | AccessStoreError::InvalidArtifactDistributionInput
        | AccessStoreError::ArtifactDistributionConflict
        | AccessStoreError::ArtifactMirrorUnavailable
        | AccessStoreError::ArtifactMirrorStateConflict
        | AccessStoreError::Unavailable(_) => AccessBlockedReason::Unavailable,
    }
}

pub(super) fn blocked_reason_for_diagnostics(error: &AccessStoreError) -> &'static str {
    match blocked_reason(error) {
        AccessBlockedReason::Insecure => "insecure",
        AccessBlockedReason::Corrupt => "corrupt",
        AccessBlockedReason::NewerSchema => "newer_schema",
        AccessBlockedReason::Locked => "locked",
        AccessBlockedReason::ReadOnly => "read_only",
        AccessBlockedReason::Unavailable => "unavailable",
    }
}

fn runtime_error(state: &RuntimeState, source: Option<&AccessStoreError>) -> AccessRuntimeError {
    match source {
        Some(AccessStoreError::BootstrapConflict) => AccessRuntimeError::BootstrapConflict,
        Some(AccessStoreError::InvalidBootstrapInput) => AccessRuntimeError::InvalidBootstrapInput,
        _ => match state {
            RuntimeState::SetupRequired(reason) => AccessRuntimeError::SetupRequired(*reason),
            RuntimeState::Blocked(reason) => AccessRuntimeError::Blocked(*reason),
            RuntimeState::Prepared => AccessRuntimeError::LifecycleUnavailable,
            RuntimeState::Ready { .. } => AccessRuntimeError::LifecycleUnavailable,
        },
    }
}

fn credential_runtime_error(error: AccessStoreError) -> CredentialLifecycleError {
    match error {
        AccessStoreError::NotAuthorized => CredentialLifecycleError::NotAuthorized,
        AccessStoreError::InvalidBootstrapInput | AccessStoreError::MalformedVocabulary => {
            CredentialLifecycleError::Invalid
        }
        _ => CredentialLifecycleError::Unavailable,
    }
}

#[cfg(test)]
#[path = "runtime"]
mod tests {
    mod regressions;

    use super::*;

    use labby_auth::{Authenticator, VerifiedIdentity};
    use labby_primitives::access::{Capability, OwnerScope, TeamId};

    #[test]
    fn team_admission_preserves_denial_vs_store_failure() {
        assert_eq!(
            TeamMemberProvisionError::from(AccessStoreError::NotAuthorized),
            TeamMemberProvisionError::NotAuthorized
        );
        for error in [
            AccessStoreError::Locked,
            AccessStoreError::DiskFull,
            AccessStoreError::ReadOnly,
            AccessStoreError::Corrupt,
        ] {
            assert_eq!(
                TeamMemberProvisionError::from(error),
                TeamMemberProvisionError::Unavailable
            );
        }
    }

    fn secure_test_path(directory: &tempfile::TempDir) -> PathBuf {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        directory.path().join("access.db")
    }

    fn input() -> BootstrapOwnerInput {
        BootstrapOwnerInput::new(
            VerifiedIdentity::local_credential(
                Authenticator::StaticBearer,
                "static-bearer:runtime-test",
            )
            .unwrap(),
            "Local",
            "Default",
        )
        .unwrap()
    }

    #[tokio::test]
    async fn credential_admission_waits_for_concurrent_writer_without_bypassing_limits() {
        let directory = super::super::test_support::secure_tempdir();
        let path = directory.path().join("access.db");
        let store = AccessStore::open(path.clone()).await.unwrap();
        store.bootstrap_owner(input()).await.unwrap();
        drop(store);
        let runtime = AccessRuntime::initialize(path).await;
        let writer = runtime.acquire_bootstrap_writer().await.unwrap();
        let pending =
            runtime.admit_security_operation("credential_peer".into(), [7; 32], 100, 60, 1);
        let release = async {
            tokio::time::sleep(BOOTSTRAP_WRITER_DEADLINE * 2).await;
            drop(writer);
        };
        let (admitted, ()) = tokio::join!(pending, release);
        assert!(admitted.unwrap());
        assert!(
            !runtime
                .admit_security_operation("credential_peer".into(), [7; 32], 100, 60, 1)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn initialization_is_observational_for_missing_store() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("access.db");

        let runtime = AccessRuntime::initialize(path.clone()).await;

        assert_eq!(
            runtime.status().await,
            AccessRuntimeStatus::SetupRequired(AccessSetupReason::Missing)
        );
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn current_but_unbootstrapped_store_requires_setup_without_mutation() {
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_test_path(&directory);
        let store = AccessStore::open(path.clone()).await.unwrap();
        let before = store.metadata_for_test().await.unwrap();
        drop(store);

        let runtime = AccessRuntime::initialize(path.clone()).await;

        assert_eq!(
            runtime.status().await,
            AccessRuntimeStatus::SetupRequired(AccessSetupReason::Uninitialized)
        );
        let store = AccessStore::open(path).await.unwrap();
        assert_eq!(store.metadata_for_test().await.unwrap(), before);
    }

    /// AR-H2: the offer is classified exactly as `bootstrap_owner_owned`
    /// branches, so it is `Available` only where bootstrap is accepted.
    #[tokio::test]
    async fn owner_bootstrap_offer_tracks_the_lifecycle_state() {
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_test_path(&directory);
        let runtime = AccessRuntime::initialize(path.clone()).await;
        assert_eq!(
            runtime.owner_bootstrap_offer().await,
            OwnerBootstrapOffer::Available
        );
        assert!(!path.exists(), "observing the offer never creates a store");
        runtime
            .bootstrap_owner(
                BootstrapOwnerInput::new(
                    VerifiedIdentity::local_credential(
                        Authenticator::StaticBearer,
                        "static-bearer:primary",
                    )
                    .unwrap(),
                    "Local",
                    "Default",
                )
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            runtime.owner_bootstrap_offer().await,
            OwnerBootstrapOffer::AlreadyOwned
        );

        let prepared_directory = super::super::test_support::secure_tempdir();
        let prepared_path = secure_test_path(&prepared_directory);
        let store = AccessStore::open(prepared_path.clone()).await.unwrap();
        store
            .activate_bootstrap_proof(super::super::ActivateProofInput {
                proof_id: "proof".into(),
                prepare_id: "prepare".into(),
                installation_id: "installation".into(),
                installation_generation: 1,
                proof_digest: [1; 32],
                manifest_digest: [2; 32],
                request_digest: [3; 32],
                idempotency_digest: [4; 32],
                credential_id: "credential".into(),
                credential_digest: [5; 32],
                proof_generation: 1,
                created_at: 10,
                expires_at: i64::MAX,
            })
            .await
            .unwrap();
        drop(store);
        assert_eq!(
            AccessRuntime::initialize(prepared_path)
                .await
                .owner_bootstrap_offer()
                .await,
            OwnerBootstrapOffer::ProofPending
        );

        assert_eq!(
            AccessRuntime::blocked_unavailable()
                .owner_bootstrap_offer()
                .await,
            OwnerBootstrapOffer::NotLifecycleOwner
        );
        assert_eq!(
            AccessRuntime::blocked_for_test(AccessBlockedReason::Corrupt)
                .owner_bootstrap_offer()
                .await,
            OwnerBootstrapOffer::Blocked(AccessBlockedReason::Corrupt)
        );
    }

    #[tokio::test]
    async fn prepared_store_is_consume_only_and_general_access_stays_denied() {
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let path = directory.path().canonicalize().unwrap().join("access.db");
        let store = AccessStore::open(path.clone()).await.unwrap();
        store
            .activate_bootstrap_proof(super::super::ActivateProofInput {
                proof_id: "proof".into(),
                prepare_id: "prepare".into(),
                installation_id: "installation".into(),
                installation_generation: 1,
                proof_digest: [1; 32],
                manifest_digest: [2; 32],
                request_digest: [3; 32],
                idempotency_digest: [4; 32],
                credential_id: "credential".into(),
                credential_digest: [5; 32],
                proof_generation: 1,
                created_at: 10,
                expires_at: 100,
            })
            .await
            .unwrap();
        drop(store);

        let runtime = AccessRuntime::initialize(path).await;
        // A pending proof is not an uninitialized store: both `labby setup`
        // and browser owner setup refuse it, so it carries its own reason.
        assert_eq!(
            runtime.status().await,
            AccessRuntimeStatus::SetupRequired(AccessSetupReason::ProofPending)
        );
        assert!(matches!(
            runtime.store().await,
            Err(AccessRuntimeError::SetupRequired(
                AccessSetupReason::ProofPending
            ))
        ));
        assert!(matches!(
            runtime.credential_reads().await,
            Err(AccessRuntimeError::SetupRequired(
                AccessSetupReason::ProofPending
            ))
        ));
    }

    #[tokio::test]
    async fn canonical_v1_is_not_migrated_until_explicit_bootstrap() {
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_test_path(&directory);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(super::super::migrations::V1_METADATA_SCHEMA)
            .unwrap();
        connection
            .execute_batch(super::super::migrations::DOMAIN_SCHEMA)
            .unwrap();
        connection
            .execute(
                "INSERT INTO access_metadata(singleton,schema_version,schema_fingerprint,global_revision,updated_at) VALUES(1,?1,?2,0,123)",
                rusqlite::params![
                    super::super::migrations::V1_SCHEMA_VERSION,
                    super::super::migrations::V1_SCHEMA_FINGERPRINT
                ],
            )
            .unwrap();
        connection
            .pragma_update(
                None,
                "application_id",
                super::super::migrations::APPLICATION_ID,
            )
            .unwrap();
        connection
            .pragma_update(
                None,
                "user_version",
                super::super::migrations::V1_SCHEMA_VERSION,
            )
            .unwrap();
        drop(connection);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let runtime = AccessRuntime::initialize(path.clone()).await;
        assert_eq!(
            runtime.status().await,
            AccessRuntimeStatus::SetupRequired(AccessSetupReason::MigrationRequired {
                found: super::super::migrations::V1_SCHEMA_VERSION
            })
        );
        // Owner setup would be refused here, so it is not offered either.
        assert_eq!(
            runtime.owner_bootstrap_offer().await,
            OwnerBootstrapOffer::MigrationRequired
        );
        let connection = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            super::super::migrations::V1_SCHEMA_VERSION
        );
        drop(connection);

        // A legacy schema is never crossed implicitly, not even by bootstrap:
        // the operator must supply LABBY_ACCESS_MIGRATION_EVIDENCE first.
        assert!(runtime.bootstrap_owner(input()).await.is_err());
        let connection = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            super::super::migrations::V1_SCHEMA_VERSION
        );
    }

    #[tokio::test]
    async fn explicit_bootstrap_promotes_runtime_and_restart_is_ready() {
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_test_path(&directory);
        let runtime = AccessRuntime::initialize(path.clone()).await;

        assert_eq!(
            runtime.bootstrap_owner(input()).await.unwrap(),
            BootstrapOutcome::Created
        );
        assert_eq!(runtime.status().await, AccessRuntimeStatus::Ready);
        assert!(runtime.store().await.is_ok());

        let restarted = AccessRuntime::initialize(path).await;
        assert_eq!(restarted.status().await, AccessRuntimeStatus::Ready);
    }

    #[tokio::test]
    async fn concurrent_bootstrap_is_serialized_and_idempotent() {
        let directory = super::super::test_support::secure_tempdir();
        let runtime = AccessRuntime::initialize(secure_test_path(&directory)).await;
        let first = runtime.clone();
        let second = runtime.clone();
        let (first, second) = tokio::join!(
            first.bootstrap_owner(input()),
            second.bootstrap_owner(input())
        );

        let mut outcomes = [first.unwrap(), second.unwrap()];
        outcomes.sort_by_key(|outcome| match outcome {
            BootstrapOutcome::Created => 0,
            BootstrapOutcome::AlreadyApplied => 1,
        });
        assert_eq!(
            outcomes,
            [BootstrapOutcome::Created, BootstrapOutcome::AlreadyApplied]
        );
        assert_eq!(runtime.status().await, AccessRuntimeStatus::Ready);
    }

    #[tokio::test]
    async fn cancelling_request_does_not_cancel_lifecycle_promotion() {
        let directory = super::super::test_support::secure_tempdir();
        let runtime = AccessRuntime::initialize(secure_test_path(&directory)).await;
        let request_runtime = runtime.clone();
        let request = tokio::spawn(async move { request_runtime.bootstrap_owner(input()).await });
        tokio::task::yield_now().await;
        request.abort();

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if runtime.status().await == AccessRuntimeStatus::Ready {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(runtime.store().await.is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn insecure_store_is_typed_blocked_and_not_changed() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_test_path(&directory);
        std::fs::write(&path, []).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let runtime = AccessRuntime::initialize(path.clone()).await;

        assert_eq!(
            runtime.status().await,
            AccessRuntimeStatus::Blocked(AccessBlockedReason::Insecure)
        );
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[tokio::test]
    async fn corrupt_and_newer_stores_are_typed_blocked() {
        let corrupt_directory = super::super::test_support::secure_tempdir();
        let corrupt_path = secure_test_path(&corrupt_directory);
        std::fs::write(&corrupt_path, b"not sqlite").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&corrupt_path, std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        let corrupt = AccessRuntime::initialize(corrupt_path).await;
        assert_eq!(
            corrupt.status().await,
            AccessRuntimeStatus::Blocked(AccessBlockedReason::Corrupt)
        );

        let newer_directory = super::super::test_support::secure_tempdir();
        let newer_path = secure_test_path(&newer_directory);
        let connection = rusqlite::Connection::open(&newer_path).unwrap();
        connection
            .pragma_update(
                None,
                "user_version",
                super::super::migrations::SCHEMA_VERSION + 1,
            )
            .unwrap();
        drop(connection);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&newer_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let newer = AccessRuntime::initialize(newer_path).await;
        assert_eq!(
            newer.status().await,
            AccessRuntimeStatus::Blocked(AccessBlockedReason::NewerSchema)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_only_store_is_typed_blocked() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_test_path(&directory);
        let store = AccessStore::open(path.clone()).await.unwrap();
        store.bootstrap_owner(input()).await.unwrap();
        drop(store);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();

        let runtime = AccessRuntime::initialize(path).await;
        assert_eq!(
            runtime.status().await,
            AccessRuntimeStatus::Blocked(AccessBlockedReason::ReadOnly)
        );
    }

    #[tokio::test]
    async fn delete_journal_mode_is_rejected_as_corrupt() {
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_test_path(&directory);
        let store = AccessStore::open(path.clone()).await.unwrap();
        store.bootstrap_owner(input()).await.unwrap();
        drop(store);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "journal_mode", "DELETE")
            .unwrap();
        drop(connection);

        let runtime = AccessRuntime::initialize(path).await;
        assert_eq!(
            runtime.status().await,
            AccessRuntimeStatus::Blocked(AccessBlockedReason::Corrupt)
        );
    }

    #[tokio::test]
    async fn rollback_journal_is_typed_locked() {
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_test_path(&directory);
        let store = AccessStore::open(path.clone()).await.unwrap();
        store.bootstrap_owner(input()).await.unwrap();
        drop(store);
        let journal = super::super::store::sidecar_path(&path, "-journal");
        std::fs::write(&journal, []).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&journal, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let runtime = AccessRuntime::initialize(path).await;
        assert_eq!(
            runtime.status().await,
            AccessRuntimeStatus::Blocked(AccessBlockedReason::Locked)
        );
    }

    #[tokio::test]
    async fn file_stash_resolution_distinguishes_unmapped_identity() {
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_test_path(&directory);
        let store = AccessStore::open(path.clone()).await.unwrap();
        store.bootstrap_owner(input()).await.unwrap();
        drop(store);
        let runtime = AccessRuntime::initialize(path).await;
        let missing = VerifiedIdentity::local_credential(
            Authenticator::StaticBearer,
            "static-bearer:not-mapped",
        )
        .unwrap();
        assert!(matches!(
            runtime.resolve_file_stash_principal(missing).await,
            Err(FileStashPrincipalResolutionError::IdentityUnavailable)
        ));
    }

    #[tokio::test]
    async fn file_stash_resolution_preserves_blocked_runtime_reason() {
        let runtime = AccessRuntime::blocked_unavailable();
        let identity =
            VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:any")
                .unwrap();
        assert!(matches!(
            runtime.resolve_file_stash_principal(identity).await,
            Err(FileStashPrincipalResolutionError::Runtime(
                AccessRuntimeError::Blocked(AccessBlockedReason::Unavailable)
            ))
        ));
    }

    #[tokio::test]
    async fn team_stash_rechecks_membership_while_an_open_handle_and_personal_scope_survive() {
        use crate::access::{AddTeamMemberInput, CreateTeamInput, TeamMembershipInput, TeamRole};
        use rusqlite::params;
        use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

        let directory = super::super::test_support::secure_tempdir();
        let path = secure_test_path(&directory);
        let runtime = AccessRuntime::initialize(path).await;
        let owner = VerifiedIdentity::external(
            Authenticator::BrowserSession,
            "https://accounts.google.com",
            "owner",
        )
        .unwrap();
        runtime
            .bootstrap_owner(BootstrapOwnerInput::new(owner.clone(), "Local", "Default").unwrap())
            .await
            .unwrap();
        let store = runtime.store().await.unwrap();
        let member = VerifiedIdentity::external(
            Authenticator::BrowserSession,
            "https://accounts.google.com",
            "member",
        )
        .unwrap();
        store
            .with_connection(|connection| {
                connection.execute(
                    "INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at) VALUES('member-principal','bootstrap-local','user','active',NULL,2,2)",
                    [],
                ).map_err(super::super::store::map_sqlite_error)?;
                connection.execute(
                    "INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES('member-link','member-principal','external','https://accounts.google.com',?1,NULL,'active',1,1,2,2)",
                    params!["member"],
                ).map_err(super::super::store::map_sqlite_error)?;
                Ok(())
            })
            .await
            .unwrap();
        store
            .create_team(CreateTeamInput::new(owner.clone(), "stash-team", "Stash Team").unwrap())
            .await
            .unwrap();
        store
            .add_team_member(
                AddTeamMemberInput::new(
                    owner.clone(),
                    "stash-team",
                    "member-principal",
                    TeamRole::Member,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let team = OwnerScope::Team(TeamId::new("stash-team").unwrap());
        let ceiling = crate::access::AuthorityCeiling::trusted_local();
        // Every member acts as the Team, so its files have one owner whoever
        // uploaded them.
        for identity in [&member, &owner] {
            let principal = runtime
                .resolve_file_stash_owner(
                    identity.clone(),
                    ceiling.clone(),
                    team.clone(),
                    "stash.list",
                    Capability::ScopeRead,
                    10,
                )
                .await
                .unwrap();
            assert_eq!(principal.as_str(), "team:stash-team");
        }
        assert!(
            runtime
                .resolve_file_stash_owner(
                    member.clone(),
                    ceiling.clone(),
                    team.clone(),
                    "stash.rename",
                    Capability::ScopeManage,
                    10
                )
                .await
                .is_err()
        );

        store
            .set_team_member_role(
                AddTeamMemberInput::new(
                    owner.clone(),
                    "stash-team",
                    "member-principal",
                    TeamRole::Admin,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let issued_at = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        let admitted = runtime
            .authorize_file_stash_owner(
                member.clone(),
                ceiling.clone(),
                team.clone(),
                "stash.rename",
                Capability::ScopeManage,
                issued_at,
            )
            .await
            .unwrap();
        admitted.validate_before_commit().await.unwrap();

        let blob_path = directory.path().join("already-open");
        tokio::fs::write(&blob_path, b"finish me").await.unwrap();
        let mut already_open = tokio::fs::File::open(&blob_path).await.unwrap();
        store
            .remove_team_member(
                TeamMembershipInput::new(owner, "stash-team", "member-principal").unwrap(),
            )
            .await
            .unwrap();
        assert!(
            admitted.validate_before_commit().await.is_err(),
            "a retained Team Stash binding must observe revocation before commit"
        );
        assert!(
            runtime
                .resolve_file_stash_owner(
                    member.clone(),
                    ceiling,
                    team,
                    "stash.list",
                    Capability::ScopeRead,
                    12
                )
                .await
                .is_err()
        );
        let personal = runtime.resolve_file_stash_principal(member).await;
        assert!(
            personal.is_ok(),
            "team removal must not remove personal storage"
        );
        already_open.rewind().await.unwrap();
        let mut bytes = Vec::new();
        already_open.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"finish me", "an admitted open may finish");
    }
}
