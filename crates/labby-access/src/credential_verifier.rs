//! Bounded, uncached product-credential verification against live authority.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use labby_auth::{
    ProductAccessGrantResolutionFuture, ProductAccessGrantResolver, ProjectSessionBinding,
    ProjectSessionRevalidationError, ProjectSessionRevalidationFuture, ProjectSessionRevalidator,
};
use labby_primitives::product_credential::{
    BoundAccessGrant, PRODUCT_CREDENTIAL_PREFIX, ProductCredential, ProductCredentialGrant,
    ProductCredentialVerificationError, ProductCredentialVerificationFuture,
    ProductCredentialVerifier,
};
use rusqlite::OptionalExtension as _;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use tokio::sync::Semaphore;

use super::error::AccessStoreError;
use super::runtime::AccessRuntime;
use super::store::AccessStore;

const READ_CONNECTIONS: usize = 4;
const MAX_OUTSTANDING_READS: usize = 32;
// Credential verification performs several serialized access-store operations
// (admission, read, and audit). Allow normal concurrent requests to wait for
// that short critical section without turning transient contention into a 502.
const QUEUE_DEADLINE: Duration = Duration::from_secs(1);

#[derive(Clone, Eq, PartialEq)]
pub struct LiveAuthoritySnapshot {
    pub loadout_id: String,
    pub loadout_generation: u64,
    pub assignment_generation: u64,
    pub catalog_generation: u64,
    pub policy_fingerprint: [u8; 32],
    pub route_id: String,
    pub route_generation: u64,
    pub resource: String,
    pub audience: String,
    pub scopes: Vec<String>,
    pub requires_admin: bool,
    pub destructive: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LiveAuthorityError {
    Denied,
    Unavailable,
}

pub type LiveAuthorityFuture<'a> =
    Pin<Box<dyn Future<Output = Result<LiveAuthoritySnapshot, LiveAuthorityError>> + Send + 'a>>;

/// Gateway-owned live policy seam. Implementations must read the currently
/// published immutable snapshot; this layer deliberately performs no caching.
pub trait LiveAuthority: Send + Sync {
    fn resolve<'a>(&'a self, binding: &'a StoredBinding) -> LiveAuthorityFuture<'a>;
}

impl<F> LiveAuthority for F
where
    F: Send + Sync + for<'a> Fn(&'a StoredBinding) -> LiveAuthorityFuture<'a>,
{
    fn resolve<'a>(&'a self, binding: &'a StoredBinding) -> LiveAuthorityFuture<'a> {
        self(binding)
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct StoredBinding {
    pub installation_id: String,
    pub issuer: String,
    pub subject: String,
    pub principal_id: String,
    pub organization_id: String,
    pub project_id: String,
    pub loadout_id: String,
    pub loadout_generation: u64,
    pub assignment_generation: u64,
    pub catalog_generation: u64,
    pub policy_fingerprint: [u8; 32],
    pub route_id: String,
    pub route_generation: u64,
    pub membership_epoch: u64,
    pub organization_policy_epoch: u64,
    pub project_policy_epoch: u64,
    pub credential_id: String,
    pub credential_generation: u64,
    pub scopes: Vec<String>,
    pub resource: String,
    pub audience: String,
    pub expires_at: u64,
}

#[derive(Clone)]
pub(super) struct CredentialReadPool {
    stores: Arc<[AccessStore]>,
    outstanding: Arc<Semaphore>,
    executions: Arc<Semaphore>,
    cursor: Arc<AtomicUsize>,
}

impl CredentialReadPool {
    pub(super) fn from_store(store: AccessStore) -> Self {
        Self {
            stores: (0..READ_CONNECTIONS)
                .map(|_| store.clone())
                .collect::<Vec<_>>()
                .into(),
            outstanding: Arc::new(Semaphore::new(MAX_OUTSTANDING_READS)),
            executions: Arc::new(Semaphore::new(READ_CONNECTIONS)),
            cursor: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(super) async fn open(path: &Path) -> Result<Self, AccessStoreError> {
        let store = AccessStore::open_existing_current(path.to_path_buf()).await?;
        Ok(Self::from_store(store))
    }

    async fn read(
        &self,
        credential_id: String,
        digest: Option<[u8; 32]>,
    ) -> Result<StoredBinding, ProductCredentialVerificationError> {
        let admission = tokio::time::timeout(
            QUEUE_DEADLINE,
            Arc::clone(&self.outstanding).acquire_owned(),
        )
        .await
        .map_err(|_| ProductCredentialVerificationError::Unavailable)?
        .map_err(|_| ProductCredentialVerificationError::Unavailable)?;
        let execution =
            tokio::time::timeout(QUEUE_DEADLINE, Arc::clone(&self.executions).acquire_owned())
                .await
                .map_err(|_| ProductCredentialVerificationError::Unavailable)?
                .map_err(|_| ProductCredentialVerificationError::Unavailable)?;
        let index = self.cursor.fetch_add(1, Ordering::Relaxed) % self.stores.len();
        let result = read_current_binding(self.stores[index].clone(), credential_id, digest).await;
        drop(execution);
        drop(admission);
        result
    }
}

#[derive(Clone)]
pub struct AccessCredentialAdapter {
    runtime: AccessRuntime,
    live: Arc<dyn LiveAuthority>,
    /// Raw-credential attempts between the read-only budget check and the
    /// failure charge. Holding a permit across check, guess, and charge
    /// bounds check-then-charge overshoot to `MAX_UNVERIFIED_ATTEMPTS`.
    unverified_attempts: Arc<Semaphore>,
    #[cfg(any(test, feature = "testkit"))]
    guesses_evaluated: Arc<AtomicUsize>,
}

pub struct ProtectedCredentialRequirements<'a> {
    pub route_id: &'a str,
    pub resource: &'a str,
    pub project_id: Option<&'a str>,
    pub loadout_id: Option<&'a str>,
    pub scopes: &'a [String],
}

pub struct VerifiedProductBinding {
    pub source: ProductCredentialGrant,
    pub bound: BoundAccessGrant,
}

impl AccessCredentialAdapter {
    pub fn new(runtime: AccessRuntime, live: Arc<dyn LiveAuthority>) -> Self {
        Self {
            runtime,
            live,
            unverified_attempts: Arc::new(Semaphore::new(MAX_UNVERIFIED_ATTEMPTS)),
            #[cfg(any(test, feature = "testkit"))]
            guesses_evaluated: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Verify a product credential and bind it to one exact protected route.
    /// Transport adapters select the credential and map the typed denial; all
    /// authority tuple comparisons remain here beside live grant resolution.
    pub async fn bind_protected_route(
        &self,
        credential: &ProductCredential,
        required: ProtectedCredentialRequirements<'_>,
    ) -> Result<VerifiedProductBinding, ProductCredentialVerificationError> {
        let source = self.verify(credential).await?;
        let bound = self.resolve(&source).await?;
        let target_matches = required
            .project_id
            .is_none_or(|project| project == bound.project_id)
            && required
                .loadout_id
                .is_none_or(|loadout| loadout == bound.loadout_id);
        let source_matches = source.issuer == bound.issuer
            && source.subject == bound.subject
            && source.credential_id == bound.credential_id
            && source.credential_generation == bound.credential_generation
            && source.scopes == bound.scopes
            && source.resource == bound.resource
            && source.audience == bound.audience
            && source.expires_at == bound.expires_at;
        let scopes_match = scopes_within(required.scopes, &bound.scopes);
        if !target_matches
            || !source_matches
            || bound.route_id != required.route_id
            || bound.resource != required.resource
            || !scopes_match
        {
            return Err(ProductCredentialVerificationError::Denied);
        }
        Ok(VerifiedProductBinding { source, bound })
    }

    /// Refuse a verification attempt once the credential (or the whole
    /// installation) has exhausted its failed-attempt budget. This is a
    /// read-only check: successful verifications never consume the budget,
    /// so a legitimate client is not throttled by its own traffic. Failures
    /// are charged by [`Self::charge_failed_credential_attempt`].
    async fn admit_credential_attempt(
        &self,
        credential_id: &str,
    ) -> Result<(), ProductCredentialVerificationError> {
        let now = unix_now_for_verification()?;
        let target = credential_bucket(credential_id);
        let global_exhausted = self
            .runtime
            .security_operation_exhausted(
                "credential_global".into(),
                credential_global_bucket(),
                now,
                CREDENTIAL_FAILURE_WINDOW_SECONDS,
                CREDENTIAL_GLOBAL_FAILURE_LIMIT,
            )
            .await
            .map_err(|_| ProductCredentialVerificationError::Unavailable)?;
        let target_exhausted = self
            .runtime
            .security_operation_exhausted(
                "credential_peer".into(),
                target,
                now,
                CREDENTIAL_FAILURE_WINDOW_SECONDS,
                CREDENTIAL_PEER_FAILURE_LIMIT,
            )
            .await
            .map_err(|_| ProductCredentialVerificationError::Unavailable)?;
        if !global_exhausted && !target_exhausted {
            return Ok(());
        }
        self.runtime
            .record_security_event_or_warn(
                "credential_verify",
                "deny",
                "rate_limited",
                target,
                None,
                now,
            )
            .await;
        Err(ProductCredentialVerificationError::Denied)
    }

    /// Charge one failed verification against the per-credential and
    /// installation-wide budgets. Only denials are charged; an unavailable
    /// store is an outage, not a guess.
    async fn charge_failed_credential_attempt(&self, credential_id: &str) {
        let Ok(now) = unix_now_for_verification() else {
            return;
        };
        let target = credential_bucket(credential_id);
        let charges = [
            (
                "credential_global",
                credential_global_bucket(),
                CREDENTIAL_GLOBAL_FAILURE_LIMIT,
            ),
            ("credential_peer", target, CREDENTIAL_PEER_FAILURE_LIMIT),
        ];
        for (class, bucket, limit) in charges {
            if let Err(error) = self
                .runtime
                .admit_security_operation(
                    class.into(),
                    bucket,
                    now,
                    CREDENTIAL_FAILURE_WINDOW_SECONDS,
                    limit,
                )
                .await
            {
                tracing::warn!(error = ?error, class, "failed credential attempt not charged");
            }
        }
    }

    async fn resolve_binding(
        &self,
        credential_id: String,
        digest: Option<[u8; 32]>,
        record_allow: bool,
    ) -> Result<BoundAccessGrant, ProductCredentialVerificationError> {
        let now = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| ProductCredentialVerificationError::Unavailable)?
                .as_secs(),
        )
        .map_err(|_| ProductCredentialVerificationError::Unavailable)?;
        let target: [u8; 32] = Sha256::digest(credential_id.as_bytes()).into();
        let pool = self.runtime.credential_reads().await.map_err(|_| {
            tracing::warn!(phase = "runtime_pool", "credential resolution unavailable");
            ProductCredentialVerificationError::Unavailable
        })?;
        let stored = match pool.read(credential_id, digest).await {
            Ok(stored) => stored,
            Err(error) => {
                tracing::warn!(phase = "stored_binding", "credential resolution failed");
                self.runtime
                    .record_security_event_or_warn(
                        "credential_verify",
                        "deny",
                        "credential_denied",
                        target,
                        None,
                        now,
                    )
                    .await;
                return Err(error);
            }
        };
        let live = match self.live.resolve(&stored).await {
            Ok(live) => live,
            Err(error) => {
                let (mapped, reason) = match error {
                    LiveAuthorityError::Denied => (
                        ProductCredentialVerificationError::Denied,
                        "authority_denied",
                    ),
                    LiveAuthorityError::Unavailable => {
                        tracing::warn!(
                            phase = "live_authority",
                            "credential resolution unavailable"
                        );
                        (
                            ProductCredentialVerificationError::Unavailable,
                            "authority_unavailable",
                        )
                    }
                };
                self.runtime
                    .record_security_event_or_warn(
                        "credential_verify",
                        "deny",
                        reason,
                        target,
                        None,
                        now,
                    )
                    .await;
                return Err(mapped);
            }
        };
        if !live_matches(&live, &stored) {
            self.runtime
                .record_security_event_or_warn(
                    "credential_verify",
                    "deny",
                    "binding_mismatch",
                    target,
                    None,
                    now,
                )
                .await;
            return Err(ProductCredentialVerificationError::Denied);
        }
        if record_allow {
            self.runtime
                .record_security_event_or_warn(
                    "credential_verify",
                    "allow",
                    "verified",
                    target,
                    None,
                    now,
                )
                .await;
        }
        Ok(BoundAccessGrant {
            installation_id: stored.installation_id,
            issuer: stored.issuer,
            subject: stored.subject,
            principal_id: stored.principal_id,
            organization_id: stored.organization_id,
            project_id: stored.project_id,
            loadout_id: stored.loadout_id,
            loadout_generation: stored.loadout_generation,
            assignment_generation: stored.assignment_generation,
            catalog_generation: stored.catalog_generation,
            route_id: stored.route_id,
            route_generation: stored.route_generation,
            membership_epoch: stored.membership_epoch,
            organization_policy_epoch: stored.organization_policy_epoch,
            project_policy_epoch: stored.project_policy_epoch,
            credential_id: stored.credential_id,
            credential_generation: stored.credential_generation,
            scopes: stored.scopes,
            resource: stored.resource,
            audience: stored.audience,
            expires_at: stored.expires_at,
            requires_admin: live.requires_admin,
            destructive: live.destructive,
        })
    }
}

/// Product-credential attempt budget window, shared by verification (charged
/// on failure) and issuance (charged per attempt).
pub(crate) const CREDENTIAL_FAILURE_WINDOW_SECONDS: i64 = 60;
/// Attempts allowed per credential id per window.
pub(crate) const CREDENTIAL_PEER_FAILURE_LIMIT: i64 = 16;
/// Attempts allowed installation-wide per window.
pub(crate) const CREDENTIAL_GLOBAL_FAILURE_LIMIT: i64 = 64;
/// Raw-credential attempts allowed between the read-only budget check and
/// the failure charge. A guess can therefore be evaluated at most this many
/// times beyond the per-window limit.
const MAX_UNVERIFIED_ATTEMPTS: usize = 32;
/// Busy timeout for the uncached credential read; restored afterwards so the
/// shared connection keeps its configured timeout for other operations.
const CREDENTIAL_READ_BUSY_TIMEOUT: Duration = Duration::from_millis(250);

/// Outcome of charging a security-admission budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SecurityAdmission {
    Admitted,
    RateLimited,
    StoreUnavailable,
}

pub(crate) fn classify_security_admission<E>(
    global: Result<bool, E>,
    peer: Result<bool, E>,
) -> SecurityAdmission {
    match (global, peer) {
        (Ok(true), Ok(true)) => SecurityAdmission::Admitted,
        (Ok(_), Ok(_)) => SecurityAdmission::RateLimited,
        (Err(_), _) | (_, Err(_)) => SecurityAdmission::StoreUnavailable,
    }
}

/// Charge one credential-issue attempt by `actor_credential_id` against the
/// shared credential budgets. Issuance is a privileged mutation, so every
/// attempt is charged (unlike verification, which charges only denials).
pub async fn admit_credential_issue_attempt(
    runtime: &AccessRuntime,
    actor_credential_id: &str,
    now: i64,
) -> SecurityAdmission {
    let global = runtime
        .admit_security_operation(
            "credential_global".into(),
            credential_issue_global_bucket(),
            now,
            CREDENTIAL_FAILURE_WINDOW_SECONDS,
            CREDENTIAL_GLOBAL_FAILURE_LIMIT,
        )
        .await;
    let peer = runtime
        .admit_security_operation(
            "credential_peer".into(),
            credential_bucket(actor_credential_id),
            now,
            CREDENTIAL_FAILURE_WINDOW_SECONDS,
            CREDENTIAL_PEER_FAILURE_LIMIT,
        )
        .await;
    classify_security_admission(global, peer)
}

/// Whether every requested scope is granted by `ceiling`. Credentials may be
/// equal-or-narrower than their authority, never broader.
pub fn scopes_within(requested: &[String], ceiling: &[String]) -> bool {
    requested.iter().all(|scope| ceiling.contains(scope))
}

/// A credential generation that cannot be represented in the durable store.
/// This is an integrity failure, never an authorization decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("credential generation exceeds the durable range")]
pub struct CredentialGenerationOutOfRange;

pub fn credential_generation_sql(generation: u64) -> Result<i64, CredentialGenerationOutOfRange> {
    i64::try_from(generation).map_err(|_| CredentialGenerationOutOfRange)
}

fn credential_global_bucket() -> [u8; 32] {
    Sha256::digest(b"labby-credential-global-v1").into()
}

fn credential_issue_global_bucket() -> [u8; 32] {
    Sha256::digest(b"labby-credential-issue-global-v1").into()
}

fn credential_bucket(credential_id: &str) -> [u8; 32] {
    Sha256::digest(credential_id.as_bytes()).into()
}

fn unix_now_for_verification() -> Result<i64, ProductCredentialVerificationError> {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ProductCredentialVerificationError::Unavailable)?
            .as_secs(),
    )
    .map_err(|_| ProductCredentialVerificationError::Unavailable)
}

fn live_matches(live: &LiveAuthoritySnapshot, stored: &StoredBinding) -> bool {
    live.loadout_id == stored.loadout_id
        && live.loadout_generation == stored.loadout_generation
        && live.assignment_generation == stored.assignment_generation
        && live.catalog_generation == stored.catalog_generation
        && live.policy_fingerprint == stored.policy_fingerprint
        && live.route_id == stored.route_id
        && live.route_generation == stored.route_generation
        && live.resource == stored.resource
        && live.audience == stored.audience
        // Issued credentials may be equal-or-narrower than their source. The
        // live route is the authority ceiling; requiring exact equality here
        // made every legitimately narrowed credential unverifiable before the
        // route-level scope check could return a stable insufficient-scope
        // denial.
        && scopes_within(&stored.scopes, &live.scopes)
}

impl ProductCredentialVerifier for AccessCredentialAdapter {
    fn verify<'a>(
        &'a self,
        credential: &'a ProductCredential,
    ) -> ProductCredentialVerificationFuture<'a> {
        Box::pin(async move {
            let digest = credential_digest(credential);
            // Held from the budget check through the failure charge so at
            // most MAX_UNVERIFIED_ATTEMPTS guesses are ever uncharged.
            let _attempt = tokio::time::timeout(
                QUEUE_DEADLINE,
                Arc::clone(&self.unverified_attempts).acquire_owned(),
            )
            .await
            .map_err(|_| ProductCredentialVerificationError::Unavailable)?
            .map_err(|_| ProductCredentialVerificationError::Unavailable)?;
            self.admit_credential_attempt(credential.credential_id())
                .await?;
            #[cfg(test)]
            self.guesses_evaluated.fetch_add(1, Ordering::SeqCst);
            let bound = match self
                .resolve_binding(credential.credential_id().to_owned(), Some(digest), true)
                .await
            {
                Ok(bound) => bound,
                Err(error) => {
                    if error == ProductCredentialVerificationError::Denied {
                        self.charge_failed_credential_attempt(credential.credential_id())
                            .await;
                    }
                    return Err(error);
                }
            };
            Ok(ProductCredentialGrant {
                issuer: bound.issuer,
                subject: bound.subject,
                credential_id: bound.credential_id,
                credential_generation: bound.credential_generation,
                scopes: bound.scopes,
                resource: bound.resource,
                audience: bound.audience,
                expires_at: bound.expires_at,
            })
        })
    }
}

fn credential_digest(credential: &ProductCredential) -> [u8; 32] {
    let wire = format!(
        "{PRODUCT_CREDENTIAL_PREFIX}{}_{}",
        credential.credential_id(),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(credential.secret())
    );
    Sha256::digest(wire.as_bytes()).into()
}

impl ProductAccessGrantResolver for AccessCredentialAdapter {
    fn resolve<'a>(
        &'a self,
        grant: &'a ProductCredentialGrant,
    ) -> ProductAccessGrantResolutionFuture<'a> {
        Box::pin(async move {
            let bound = self
                .resolve_binding(grant.credential_id.clone(), None, true)
                .await?;
            if bound.issuer != grant.issuer
                || bound.subject != grant.subject
                || bound.credential_generation != grant.credential_generation
                || bound.scopes != grant.scopes
                || bound.resource != grant.resource
                || bound.audience != grant.audience
                || bound.expires_at != grant.expires_at
            {
                return Err(ProductCredentialVerificationError::Denied);
            }
            Ok(bound)
        })
    }
}

impl AccessCredentialAdapter {
    async fn revalidate_binding(
        &self,
        binding: &ProjectSessionBinding,
        record_allow: bool,
    ) -> Result<BoundAccessGrant, ProjectSessionRevalidationError> {
        // The raw credential's secret was admitted and verified before this
        // session was minted. Revalidation proves the stored binding still
        // matches live authority; it is not another untrusted secret guess
        // and must not consume the brute-force attempt budget.
        let bound = self
            .resolve_binding(binding.source_credential_id.clone(), None, record_allow)
            .await
            .map_err(|error| match error {
                ProductCredentialVerificationError::Denied => {
                    ProjectSessionRevalidationError::Denied
                }
                ProductCredentialVerificationError::Unavailable => {
                    ProjectSessionRevalidationError::Unavailable
                }
            })?;
        if ProjectSessionBinding::from(&bound) != *binding {
            return Err(ProjectSessionRevalidationError::Denied);
        }
        Ok(bound)
    }
}

impl ProjectSessionRevalidator for AccessCredentialAdapter {
    fn revalidate<'a>(
        &'a self,
        binding: &'a ProjectSessionBinding,
    ) -> ProjectSessionRevalidationFuture<'a> {
        Box::pin(self.revalidate_binding(binding, true))
    }
}

/// Revalidation for a connection that asks every few seconds. Only a refusal
/// is a security event: the repeated yes would push the others out of the log.
pub struct PeriodicRevalidator(pub Arc<AccessCredentialAdapter>);

impl ProjectSessionRevalidator for PeriodicRevalidator {
    fn revalidate<'a>(
        &'a self,
        binding: &'a ProjectSessionBinding,
    ) -> ProjectSessionRevalidationFuture<'a> {
        Box::pin(self.0.revalidate_binding(binding, false))
    }
}

async fn read_current_binding(
    store: AccessStore,
    credential_id: String,
    expected_digest: Option<[u8; 32]>,
) -> Result<StoredBinding, ProductCredentialVerificationError> {
    let now = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ProductCredentialVerificationError::Unavailable)?
            .as_secs(),
    )
    .map_err(|_| ProductCredentialVerificationError::Unavailable)?;
    store
        .with_connection(move |connection| {
            // The read pool may share the writer's connection; scope the
            // shortened busy timeout to this read and always restore it.
            let prior_busy_ms: i64 = connection
                .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
                .map_err(super::store::map_sqlite_error)?;
            connection
                .busy_timeout(CREDENTIAL_READ_BUSY_TIMEOUT)
                .map_err(super::store::map_sqlite_error)?;
            let result = query_current_binding(connection, &credential_id, now);
            let restored = connection
                .busy_timeout(Duration::from_millis(
                    u64::try_from(prior_busy_ms).unwrap_or_default(),
                ))
                .map_err(super::store::map_sqlite_error);
            let row = result?;
            restored?;
            if !row.is_current(expected_digest.as_ref()) {
                return Err(AccessStoreError::NotAuthorized);
            }
            Ok(row.binding)
        })
        .await
        .map_err(|error| match error {
            AccessStoreError::NotAuthorized => ProductCredentialVerificationError::Denied,
            _ => {
                tracing::warn!(
                    error_kind = super::runtime::blocked_reason_for_diagnostics(&error),
                    "product credential store read failed"
                );
                ProductCredentialVerificationError::Unavailable
            }
        })
}

/// One decoded credential-currentness row. Every column is bound by alias,
/// so reordering or extending the SELECT cannot silently shift a value into
/// the wrong check.
#[derive(Clone)]
struct CurrentBindingRow {
    credential_digest: Vec<u8>,
    binding: StoredBinding,
    credential_installation_generation: u64,
    live_organization_policy_epoch: u64,
    live_project_policy_epoch: u64,
    membership_status: String,
    project_status: String,
    organization_status: String,
    assigned_loadout_id: String,
    live_membership_generation: u64,
    live_loadout_assignment_generation: u64,
    live_installation_generation: u64,
}

impl CurrentBindingRow {
    fn decode(row: &rusqlite::Row<'_>, credential_id: &str) -> rusqlite::Result<Self> {
        let generation = |alias: &str| row.get::<_, i64>(alias).and_then(to_u64);
        Ok(Self {
            credential_digest: row.get("credential_digest")?,
            binding: StoredBinding {
                installation_id: row.get("installation_id")?,
                issuer: row.get("issuer")?,
                subject: row.get("subject")?,
                principal_id: row.get("principal_id")?,
                organization_id: row.get("organization_id")?,
                project_id: row.get("project_id")?,
                loadout_id: row.get("loadout_id")?,
                loadout_generation: generation("loadout_generation")?,
                assignment_generation: generation("assignment_generation")?,
                catalog_generation: generation("catalog_generation")?,
                policy_fingerprint: row
                    .get::<_, Vec<u8>>("policy_fingerprint")?
                    .try_into()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                route_id: row.get("route_id")?,
                route_generation: generation("route_generation")?,
                membership_epoch: generation("membership_epoch")?,
                organization_policy_epoch: generation("organization_policy_epoch")?,
                project_policy_epoch: generation("project_policy_epoch")?,
                credential_id: credential_id.to_owned(),
                credential_generation: generation("credential_generation")?,
                scopes: serde_json::from_str(&row.get::<_, String>("scopes_json")?)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                resource: row.get("resource")?,
                audience: row.get("audience")?,
                expires_at: generation("expires_at")?,
            },
            credential_installation_generation: generation("credential_installation_generation")?,
            live_organization_policy_epoch: generation("live_organization_policy_epoch")?,
            live_project_policy_epoch: generation("live_project_policy_epoch")?,
            membership_status: row.get("membership_status")?,
            project_status: row.get("project_status")?,
            organization_status: row.get("organization_status")?,
            assigned_loadout_id: row.get("assigned_loadout_id")?,
            live_membership_generation: generation("live_membership_generation")?,
            live_loadout_assignment_generation: generation("live_loadout_assignment_generation")?,
            live_installation_generation: generation("live_installation_generation")?,
        })
    }

    /// Whether the stored credential still matches live durable authority:
    /// the presented secret (when verifying a raw credential), every policy
    /// epoch and generation the credential was minted under, and the active
    /// status of its organization, project, and membership.
    fn is_current(&self, expected_digest: Option<&[u8; 32]>) -> bool {
        let digest_matches = expected_digest.is_none_or(|expected| {
            self.credential_digest.len() == 32
                && bool::from(self.credential_digest.as_slice().ct_eq(expected.as_slice()))
        });
        digest_matches
            && self.live_organization_policy_epoch == self.binding.organization_policy_epoch
            && self.live_project_policy_epoch == self.binding.project_policy_epoch
            && self.membership_status == "active"
            && self.project_status == "active"
            && self.organization_status == "active"
            && self.assigned_loadout_id == self.binding.loadout_id
            && self.live_membership_generation == self.binding.membership_epoch
            && self.live_loadout_assignment_generation == self.binding.assignment_generation
            && self.credential_installation_generation == self.live_installation_generation
    }
}

fn query_current_binding(
    connection: &rusqlite::Connection,
    credential_id: &str,
    now: i64,
) -> Result<CurrentBindingRow, AccessStoreError> {
    connection
        .query_row(
            "SELECT c.credential_digest AS credential_digest,
                    c.installation_id AS installation_id,
                    c.canonical_issuer AS issuer,
                    c.subject AS subject,
                    c.principal_id AS principal_id,
                    c.organization_id AS organization_id,
                    c.project_id AS project_id,
                    c.loadout_id AS loadout_id,
                    c.loadout_generation AS loadout_generation,
                    c.loadout_assignment_generation AS assignment_generation,
                    c.catalog_generation AS catalog_generation,
                    c.loadout_policy_fingerprint AS policy_fingerprint,
                    c.route_id AS route_id,
                    c.route_generation AS route_generation,
                    c.membership_generation AS membership_epoch,
                    c.organization_policy_epoch AS organization_policy_epoch,
                    c.project_policy_epoch AS project_policy_epoch,
                    c.credential_generation AS credential_generation,
                    c.scopes_json AS scopes_json,
                    c.resource AS resource,
                    c.audience AS audience,
                    c.expires_at AS expires_at,
                    c.installation_generation AS credential_installation_generation,
                    o.policy_epoch AS live_organization_policy_epoch,
                    p.project_policy_epoch AS live_project_policy_epoch,
                    m.status AS membership_status,
                    p.status AS project_status,
                    o.status AS organization_status,
                    pl.loadout_name AS assigned_loadout_id,
                    m.updated_at AS live_membership_generation,
                    pl.updated_at AS live_loadout_assignment_generation,
                    i.installation_generation AS live_installation_generation
             FROM project_credentials c
             JOIN access_installations i ON i.installation_id=c.installation_id
             JOIN organizations o ON o.organization_id=c.organization_id
             JOIN projects p ON p.organization_id=c.organization_id AND p.project_id=c.project_id
             JOIN project_memberships m ON m.organization_id=c.organization_id
               AND m.project_id=c.project_id AND m.principal_id=c.principal_id
             JOIN project_loadouts pl ON pl.organization_id=c.organization_id
               AND pl.project_id=c.project_id
             WHERE c.credential_id=?1 AND c.status='active' AND c.expires_at>?2
               AND NOT EXISTS (SELECT 1 FROM access_tombstones t
                 WHERE t.artifact_kind='credential'
                   AND (t.public_id=c.credential_id OR t.canonical_digest=c.credential_digest))",
            rusqlite::params![credential_id, now],
            |row| CurrentBindingRow::decode(row, credential_id),
        )
        .optional()
        .map_err(super::store::map_sqlite_error)?
        .ok_or(AccessStoreError::NotAuthorized)
}

fn to_u64(value: i64) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, value))
}

#[cfg(any(test, feature = "testkit"))]
pub(super) mod tests;
