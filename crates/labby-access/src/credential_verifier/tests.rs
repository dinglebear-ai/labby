use super::*;

struct DeniedLiveAuthority;

impl LiveAuthority for DeniedLiveAuthority {
    fn resolve<'a>(&'a self, _: &'a StoredBinding) -> LiveAuthorityFuture<'a> {
        Box::pin(async { Err(LiveAuthorityError::Denied) })
    }
}

async fn ready_runtime() -> (tempfile::TempDir, AccessRuntime) {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = directory.path().canonicalize().unwrap().join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    store
        .bootstrap_owner(
            super::super::bootstrap::BootstrapOwnerInput::new(
                labby_auth::VerifiedIdentity::local_credential(
                    labby_auth::Authenticator::StaticBearer,
                    "static-bearer:credential-verifier-test",
                )
                .unwrap(),
                "Local",
                "Default",
            )
            .unwrap(),
        )
        .await
        .unwrap();
    drop(store);
    let runtime = AccessRuntime::initialize(path).await;
    (directory, runtime)
}

fn stored() -> StoredBinding {
    StoredBinding {
        installation_id: "install".into(),
        issuer: "issuer".into(),
        subject: "subject".into(),
        principal_id: "principal".into(),
        organization_id: "org".into(),
        project_id: "project".into(),
        loadout_id: "loadout".into(),
        loadout_generation: 2,
        assignment_generation: 3,
        catalog_generation: 4,
        policy_fingerprint: [42; 32],
        route_id: "route".into(),
        route_generation: 5,
        membership_epoch: 6,
        organization_policy_epoch: 7,
        project_policy_epoch: 8,
        credential_id: "credential".into(),
        credential_generation: 9,
        scopes: vec!["lab:read".into()],
        resource: "lab://project".into(),
        audience: "labby".into(),
        expires_at: 10,
    }
}

fn live(binding: &StoredBinding) -> LiveAuthoritySnapshot {
    LiveAuthoritySnapshot {
        loadout_id: binding.loadout_id.clone(),
        loadout_generation: binding.loadout_generation,
        assignment_generation: binding.assignment_generation,
        catalog_generation: binding.catalog_generation,
        route_id: binding.route_id.clone(),
        route_generation: binding.route_generation,
        resource: binding.resource.clone(),
        audience: binding.audience.clone(),
        scopes: binding.scopes.clone(),
        requires_admin: false,
        destructive: false,
        policy_fingerprint: binding.policy_fingerprint,
    }
}

/// Live authority that mirrors the stored binding exactly.
struct MatchingLiveAuthority;

impl LiveAuthority for MatchingLiveAuthority {
    fn resolve<'a>(&'a self, binding: &'a StoredBinding) -> LiveAuthorityFuture<'a> {
        let snapshot = live(binding);
        Box::pin(async move { Ok(snapshot) })
    }
}

const REAL_CREDENTIAL_ID: &str = "credential-real";

pub fn wire_credential(secret: u8) -> ProductCredential {
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([secret; 32]);
    ProductCredential::parse(&format!(
        "{PRODUCT_CREDENTIAL_PREFIX}{REAL_CREDENTIAL_ID}_{encoded}"
    ))
    .unwrap()
}

/// A Ready runtime holding one genuinely issued product credential whose
/// secret is `wire_credential(0xA5)`.
async fn issued_runtime() -> (tempfile::TempDir, AccessRuntime) {
    issued_runtime_with_scopes(r#"["lab:read"]"#).await
}

/// The same for tests elsewhere: a credential with SCOPES, checked.
pub async fn checked_credential(
    scopes: &str,
) -> (
    tempfile::TempDir,
    AccessRuntime,
    Arc<AccessCredentialAdapter>,
    BoundAccessGrant,
) {
    let (directory, runtime) = issued_runtime_with_scopes(scopes).await;
    let adapter = Arc::new(AccessCredentialAdapter::new(
        runtime.clone(),
        Arc::new(MatchingLiveAuthority),
    ));
    let source = adapter.verify(&wire_credential(0xA5)).await.unwrap();
    let bound = adapter.resolve(&source).await.unwrap();
    (directory, runtime, adapter, bound)
}

async fn issued_runtime_with_scopes(scopes: &str) -> (tempfile::TempDir, AccessRuntime) {
    use super::super::credential_store::{ActivateProofInput, ConsumeBootstrapInput};
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = directory.path().canonicalize().unwrap().join("access.db");
    let now = unix_now_for_verification().unwrap();
    let store = AccessStore::open(path.clone()).await.unwrap();
    store
        .activate_bootstrap_proof(ActivateProofInput {
            proof_id: "proof-real".into(),
            prepare_id: "prepare-real".into(),
            installation_id: "installation-real".into(),
            installation_generation: 1,
            proof_digest: [1; 32],
            manifest_digest: [2; 32],
            request_digest: [3; 32],
            idempotency_digest: [4; 32],
            credential_id: REAL_CREDENTIAL_ID.into(),
            credential_digest: credential_digest(&wire_credential(0xA5)),
            proof_generation: 1,
            created_at: now,
            expires_at: now + 600,
        })
        .await
        .unwrap();
    let identity = labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        "operator-real",
    )
    .unwrap();
    store
        .consume_bootstrap_proof(ConsumeBootstrapInput {
            proof_id: "proof-real".into(),
            proof_digest: [1; 32],
            request_digest: [3; 32],
            idempotency_digest: [4; 32],
            organization_name: "Local".into(),
            project_name: "Default".into(),
            canonical_issuer: "https://accounts.google.com".into(),
            subject: "operator-real".into(),
            identity_fingerprint: identity.safe_fingerprint(),
            loadout_id: "production".into(),
            loadout_generation: 1,
            catalog_generation: 1,
            loadout_policy_fingerprint: [6; 32],
            route_id: "root".into(),
            route_generation: 1,
            resource: "http://127.0.0.1/mcp".into(),
            audience: "http://127.0.0.1/mcp".into(),
            scopes_json: scopes.into(),
            now,
            credential_expires_at: now + 3600,
        })
        .await
        .unwrap();
    drop(store);
    (directory, AccessRuntime::initialize(path).await)
}

async fn admission_attempts(runtime: &AccessRuntime) -> i64 {
    runtime
        .store()
        .await
        .unwrap()
        .with_connection(|connection| {
            connection
                .query_row(
                    "SELECT coalesce(sum(attempts),0) FROM access_admission_buckets",
                    [],
                    |row| row.get(0),
                )
                .map_err(super::super::store::map_sqlite_error)
        })
        .await
        .unwrap()
}

/// TST-H3: a busy valid client is never throttled by its own traffic, and
/// forged attempts against the same id are still limited.
#[tokio::test]
async fn real_credential_success_never_consumes_budget_but_forgeries_still_exhaust_it() {
    let (_directory, runtime) = issued_runtime().await;
    let adapter = AccessCredentialAdapter::new(runtime.clone(), Arc::new(MatchingLiveAuthority));
    let valid = wire_credential(0xA5);
    for _ in 0..=CREDENTIAL_GLOBAL_FAILURE_LIMIT {
        let grant = adapter.verify(&valid).await.unwrap();
        assert_eq!(grant.credential_id, REAL_CREDENTIAL_ID);
        assert_eq!(grant.scopes, vec!["lab:read".to_owned()]);
    }
    assert_eq!(admission_attempts(&runtime).await, 0);

    let forged = wire_credential(0x5A);
    for _ in 0..CREDENTIAL_PEER_FAILURE_LIMIT {
        assert_eq!(
            adapter.verify(&forged).await.err(),
            Some(ProductCredentialVerificationError::Denied)
        );
    }
    assert_eq!(
        adapter.verify(&valid).await.err(),
        Some(ProductCredentialVerificationError::Denied),
        "the credential is refused while its failure budget is exhausted"
    );
}

/// TST-H3: check-then-charge overshoot is bounded by the unverified
/// attempt limit even when many forgeries race the budget check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_forgeries_cannot_overshoot_the_budget_unboundedly() {
    let (_directory, runtime) = issued_runtime().await;
    let adapter = AccessCredentialAdapter::new(runtime.clone(), Arc::new(MatchingLiveAuthority));
    let mut attempts = tokio::task::JoinSet::new();
    for _ in 0..128 {
        let adapter = adapter.clone();
        attempts.spawn(async move { adapter.verify(&wire_credential(0x5A)).await.is_ok() });
    }
    while let Some(accepted) = attempts.join_next().await {
        assert!(!accepted.unwrap(), "a forged credential must never verify");
    }
    let evaluated = adapter.guesses_evaluated.load(Ordering::SeqCst);
    let bound = usize::try_from(CREDENTIAL_PEER_FAILURE_LIMIT).unwrap() + MAX_UNVERIFIED_ATTEMPTS;
    assert!(
        evaluated <= bound,
        "{evaluated} guesses evaluated; bound is {bound}"
    );
    // Every charged guess increments both buckets; each stays within its
    // own limit and never records more charges than guesses evaluated.
    let (peer, global): (i64, i64) = runtime
            .store()
            .await
            .unwrap()
            .with_connection(|connection| {
                connection
                    .query_row(
                        "SELECT
                           coalesce((SELECT attempts FROM access_admission_buckets WHERE admission_class='credential_peer'),0),
                           coalesce((SELECT attempts FROM access_admission_buckets WHERE admission_class='credential_global'),0)",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(super::super::store::map_sqlite_error)
            })
            .await
            .unwrap();
    assert!(peer <= CREDENTIAL_PEER_FAILURE_LIMIT, "peer bucket {peer}");
    assert!(
        global <= i64::try_from(evaluated).unwrap(),
        "{global} > {evaluated}"
    );
}

/// TST-H3: a store outage while resolving a valid credential is an
/// outage, never a denial, and never charges the failure budget.
#[tokio::test]
async fn store_outage_on_the_success_path_is_unavailable_not_denied() {
    let (_directory, runtime) = issued_runtime().await;
    runtime
        .store()
        .await
        .unwrap()
        .with_connection(|connection| {
            connection
                .execute_batch("ALTER TABLE project_loadouts RENAME TO project_loadouts_offline")
                .map_err(super::super::store::map_sqlite_error)
        })
        .await
        .unwrap();
    let adapter = AccessCredentialAdapter::new(runtime.clone(), Arc::new(MatchingLiveAuthority));
    assert_eq!(
        adapter.verify(&wire_credential(0xA5)).await.err(),
        Some(ProductCredentialVerificationError::Unavailable)
    );
    assert_eq!(admission_attempts(&runtime).await, 0);
}

/// An open connection asks every few seconds, and the log is bounded.
#[tokio::test]
async fn periodic_revalidation_records_no_allow_events() {
    let (_directory, runtime) = issued_runtime().await;
    let adapter = Arc::new(AccessCredentialAdapter::new(
        runtime.clone(),
        Arc::new(MatchingLiveAuthority),
    ));
    let events = async || {
        let store = runtime.store().await.unwrap();
        let count = store.with_connection(|connection| {
            connection
                .query_row("SELECT count(*) FROM access_security_events", [], |row| {
                    row.get::<_, i64>(0)
                })
                .map_err(super::super::store::map_sqlite_error)
        });
        count.await.unwrap()
    };
    let grant = adapter.verify(&wire_credential(0xA5)).await.unwrap();
    let bound = adapter.resolve(&grant).await.unwrap();
    let mut binding = ProjectSessionBinding::from(&bound);
    let before = events().await;
    adapter.revalidate(&binding).await.unwrap();
    assert_eq!(events().await, before + 1);
    let periodic = PeriodicRevalidator(adapter);
    periodic.revalidate(&binding).await.unwrap();
    assert_eq!(events().await, before + 1);
    binding.scopes.push("lab:admin".into());
    assert_eq!(
        periodic.revalidate(&binding).await.err(),
        Some(ProjectSessionRevalidationError::Denied)
    );
}

/// CQ-H1 / TST-M1: a security event that cannot be written is logged,
/// redacted, and does not change the verification decision.
#[tokio::test]
async fn failed_security_event_write_is_observable_and_redacted() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let (_directory, runtime) = ready_runtime().await;
    runtime
            .store()
            .await
            .unwrap()
            .with_connection(|connection| {
                connection
                    .execute_batch(
                        "CREATE TEMP TRIGGER fail_security_event BEFORE INSERT ON access_security_events BEGIN SELECT RAISE(ABORT,'forced'); END;",
                    )
                    .map_err(super::super::store::map_sqlite_error)
            })
            .await
            .unwrap();
    let adapter = AccessCredentialAdapter::new(runtime, Arc::new(DeniedLiveAuthority));
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0xA5; 32]);
    let credential = ProductCredential::parse(&format!(
        "{PRODUCT_CREDENTIAL_PREFIX}missing-credential_{encoded}"
    ))
    .unwrap();

    let _lock = crate::test_support::logs::TRACING_TEST_LOCK.lock().unwrap();
    let logs = crate::test_support::logs::SharedBuf::default();
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .without_time()
            .with_writer(logs.clone()),
    );
    let dispatch = tracing::Dispatch::new(subscriber);
    let _subscriber = tracing::dispatcher::set_default(&dispatch);
    crate::test_support::logs::rebuild_tracing_interest_cache();

    assert_eq!(
        adapter.verify(&credential).await.err(),
        Some(ProductCredentialVerificationError::Denied)
    );
    let output = crate::test_support::logs::captured_logs(&logs);
    assert!(output.contains("security event not recorded"), "{output}");
    assert!(output.contains("credential_denied"), "{output}");
    assert!(!output.contains("missing-credential"), "{output}");
    assert!(!output.contains(&encoded), "{output}");
}

fn current_row() -> CurrentBindingRow {
    let binding = stored();
    CurrentBindingRow {
        credential_digest: vec![7; 32],
        credential_installation_generation: 1,
        live_organization_policy_epoch: binding.organization_policy_epoch,
        live_project_policy_epoch: binding.project_policy_epoch,
        membership_status: "active".into(),
        project_status: "active".into(),
        organization_status: "active".into(),
        assigned_loadout_id: binding.loadout_id.clone(),
        live_membership_generation: binding.membership_epoch,
        live_loadout_assignment_generation: binding.assignment_generation,
        live_installation_generation: 1,
        binding,
    }
}

/// CQ-H2: each current-ness condition independently revokes currency.
#[test]
fn every_currentness_condition_is_checked_by_name() {
    let current = current_row();
    assert!(current.is_current(None));
    assert!(current.is_current(Some(&[7; 32])));
    assert!(!current.is_current(Some(&[8; 32])), "secret mismatch");
    let mut short_digest = current_row();
    short_digest.credential_digest = vec![7; 31];
    assert!(!short_digest.is_current(Some(&[7; 32])), "malformed digest");

    let mutations: Vec<(&str, Box<dyn Fn(&mut CurrentBindingRow)>)> = vec![
        (
            "organization policy epoch",
            Box::new(|row| row.live_organization_policy_epoch += 1),
        ),
        (
            "project policy epoch",
            Box::new(|row| row.live_project_policy_epoch += 1),
        ),
        (
            "membership status",
            Box::new(|row| row.membership_status = "revoked".into()),
        ),
        (
            "project status",
            Box::new(|row| row.project_status = "archived".into()),
        ),
        (
            "organization status",
            Box::new(|row| row.organization_status = "suspended".into()),
        ),
        (
            "assigned loadout",
            Box::new(|row| row.assigned_loadout_id.push('x')),
        ),
        (
            "membership generation",
            Box::new(|row| row.live_membership_generation += 1),
        ),
        (
            "loadout assignment",
            Box::new(|row| row.live_loadout_assignment_generation += 1),
        ),
        (
            "installation generation",
            Box::new(|row| row.live_installation_generation += 1),
        ),
    ];
    for (condition, mutate) in mutations {
        let mut row = current_row();
        mutate(&mut row);
        assert!(
            !row.is_current(None),
            "{condition} mismatch must not be current"
        );
    }
}

/// PERF-M2: the credential read restores the shared connection's busy
/// timeout instead of leaving it at the shortened read value.
#[tokio::test]
async fn credential_read_restores_the_connection_busy_timeout() {
    let (_directory, runtime) = ready_runtime().await;
    let store = runtime.store().await.unwrap();
    let busy_timeout = |store: AccessStore| async move {
        store
            .with_connection(|connection| {
                connection
                    .query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
                    .map_err(super::super::store::map_sqlite_error)
            })
            .await
            .unwrap()
    };
    store
        .with_connection(|connection| {
            connection
                .busy_timeout(Duration::from_millis(4321))
                .map_err(super::super::store::map_sqlite_error)
        })
        .await
        .unwrap();
    assert_eq!(
        read_current_binding(store.clone(), "missing-credential".into(), None)
            .await
            .err(),
        Some(ProductCredentialVerificationError::Denied)
    );
    assert_eq!(busy_timeout(store).await, 4321);
}

#[test]
fn shared_credential_policy_helpers_are_exact() {
    let granted = vec!["lab".to_owned(), "lab:read".to_owned()];
    assert!(scopes_within(&["lab:read".into()], &granted));
    assert!(scopes_within(&[], &granted));
    assert!(!scopes_within(&["lab:admin".into()], &granted));
    assert_eq!(
        classify_security_admission::<()>(Ok(true), Ok(true)),
        SecurityAdmission::Admitted
    );
    assert_eq!(
        classify_security_admission::<()>(Ok(false), Ok(true)),
        SecurityAdmission::RateLimited
    );
    assert_eq!(
        classify_security_admission(Err::<bool, _>(()), Ok(true)),
        SecurityAdmission::StoreUnavailable
    );
    assert_eq!(
        classify_security_admission(Ok(true), Err::<bool, _>(())),
        SecurityAdmission::StoreUnavailable
    );
    assert_eq!(credential_generation_sql(9), Ok(9));
    assert_eq!(
        credential_generation_sql(u64::MAX),
        Err(CredentialGenerationOutOfRange)
    );
}

#[test]
fn digest_is_over_the_complete_canonical_wire_credential() {
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0xA5; 32]);
    let wire = format!("{PRODUCT_CREDENTIAL_PREFIX}credential-id_{encoded}");
    let parsed = ProductCredential::parse(&wire).unwrap();
    assert_eq!(
        credential_digest(&parsed).as_slice(),
        Sha256::digest(wire.as_bytes()).as_slice()
    );

    let other = ProductCredential::parse(&format!(
        "{PRODUCT_CREDENTIAL_PREFIX}credential-id_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0xA4; 32])
    ))
    .unwrap();
    assert!(!bool::from(
        credential_digest(&parsed).ct_eq(&credential_digest(&other))
    ));
}

#[tokio::test]
async fn invalid_raw_credentials_are_throttled_after_sixteen_attempts() {
    let (_directory, runtime) = ready_runtime().await;
    let live: Arc<dyn LiveAuthority> = Arc::new(DeniedLiveAuthority);
    let adapter = AccessCredentialAdapter::new(runtime.clone(), live);
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0xA5; 32]);
    let credential = ProductCredential::parse(&format!(
        "{PRODUCT_CREDENTIAL_PREFIX}missing-credential_{encoded}"
    ))
    .unwrap();

    for _ in 0..17 {
        assert!(matches!(
            adapter.verify(&credential).await,
            Err(ProductCredentialVerificationError::Denied)
        ));
    }

    let store = runtime.store().await.unwrap();
    let (attempts, rate_limited_events): (i64, i64) = store
            .with_connection(|connection| {
                Ok((
                    connection
                        .query_row(
                            "SELECT attempts FROM access_admission_buckets WHERE admission_class='credential_peer'",
                            [],
                            |row| row.get(0),
                        )
                        .map_err(super::super::store::map_sqlite_error)?,
                    connection
                        .query_row(
                            "SELECT count(*) FROM access_security_events WHERE event_kind='credential_verify' AND reason_code='rate_limited'",
                            [],
                            |row| row.get(0),
                        )
                        .map_err(super::super::store::map_sqlite_error)?,
                ))
            })
            .await
            .unwrap();
    assert_eq!(attempts, 16);
    assert_eq!(rate_limited_events, 1);
}

/// PERF-C1: the admission check runs before every verification, so it
/// must never consume the budget itself; only denials are charged.
#[tokio::test]
async fn admission_checks_never_consume_the_failure_budget() {
    let (_directory, runtime) = ready_runtime().await;
    let live: Arc<dyn LiveAuthority> = Arc::new(DeniedLiveAuthority);
    let adapter = AccessCredentialAdapter::new(runtime.clone(), live);

    for _ in 0..(CREDENTIAL_GLOBAL_FAILURE_LIMIT * 2) {
        adapter
            .admit_credential_attempt("busy-but-valid-credential")
            .await
            .unwrap();
    }

    let store = runtime.store().await.unwrap();
    let buckets: i64 = store
        .with_connection(|connection| {
            connection
                .query_row("SELECT count(*) FROM access_admission_buckets", [], |row| {
                    row.get(0)
                })
                .map_err(super::super::store::map_sqlite_error)
        })
        .await
        .unwrap();
    assert_eq!(buckets, 0, "admission checks must be read-only");
}

#[tokio::test]
async fn read_pool_has_fixed_connections_and_bounded_admission() {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = directory.path().canonicalize().unwrap().join("access.db");
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
    }
    let store = AccessStore::open(path.clone()).await.unwrap();
    store
        .bootstrap_owner(
            super::super::bootstrap::BootstrapOwnerInput::new(
                labby_auth::VerifiedIdentity::local_credential(
                    labby_auth::Authenticator::StaticBearer,
                    "static-bearer:credential-pool-test",
                )
                .unwrap(),
                "Local",
                "Default",
            )
            .unwrap(),
        )
        .await
        .unwrap();
    drop(store);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let pool = CredentialReadPool::open(&path).await.unwrap();
    assert_eq!(pool.stores.len(), READ_CONNECTIONS);
    assert_eq!(pool.executions.available_permits(), READ_CONNECTIONS);
    assert_eq!(pool.outstanding.available_permits(), MAX_OUTSTANDING_READS);
    let mut permits = Vec::new();
    for _ in 0..MAX_OUTSTANDING_READS {
        permits.push(Arc::clone(&pool.outstanding).try_acquire_owned().unwrap());
    }
    assert_eq!(permits.len(), MAX_OUTSTANDING_READS);
    assert!(Arc::clone(&pool.outstanding).try_acquire_owned().is_err());
}

#[test]
fn live_authority_comparison_is_exact_except_for_narrower_credential_scopes() {
    let binding = stored();
    let expected = live(&binding);
    assert!(live_matches(&expected, &binding));
    let mutations: Vec<Box<dyn Fn(&mut LiveAuthoritySnapshot)>> = vec![
        Box::new(|v| v.loadout_id.push('x')),
        Box::new(|v| v.loadout_generation += 1),
        Box::new(|v| v.assignment_generation += 1),
        Box::new(|v| v.catalog_generation += 1),
        Box::new(|v| v.route_id.push('x')),
        Box::new(|v| v.route_generation += 1),
        Box::new(|v| v.resource.push('x')),
        Box::new(|v| v.audience.push('x')),
    ];
    for mutate in mutations {
        let mut changed = expected.clone();
        mutate(&mut changed);
        assert!(!live_matches(&changed, &binding));
    }
    let mut authority_ceiling = expected.clone();
    authority_ceiling.scopes.push("lab:admin".into());
    assert!(live_matches(&authority_ceiling, &binding));
    authority_ceiling.scopes = vec!["lab:admin".into()];
    assert!(!live_matches(&authority_ceiling, &binding));
}
