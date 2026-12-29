use super::*;
use crate::config::GoogleConfig;
use crate::types::UpstreamOauthStateRow;

fn config(root: &std::path::Path) -> AuthConfig {
    AuthConfig {
        mode: AuthMode::OAuth,
        public_url: Some(Url::parse("https://example.test").unwrap()),
        sqlite_path: root.join("auth.db"),
        key_path: root.join("auth.pem"),
        admin_emails: vec!["fixture@example.test".into()],
        google: GoogleConfig {
            client_id: "fixture-client".into(),
            client_secret: "fixture-secret".into(),
            callback_url: None,
            callback_path: "/auth/google/callback".into(),
            scopes: vec!["openid".into(), "email".into(), "profile".into()],
        },
        token_encryption_key: Some(crate::at_rest::TokenEncryptionKey::from_passphrase(
            "fixture-key",
        )),
        ..AuthConfig::default()
    }
}

async fn seed_expired(store: &SqliteStore) {
    let now = crate::util::now_unix();
    store
        .save_upstream_oauth_state(UpstreamOauthStateRow {
            upstream_name: "fixture-upstream".into(),
            subject: "fixture-subject".into(),
            csrf_token: "fixture-csrf".into(),
            pkce_verifier: "fixture-verifier".into(),
            expected_issuer: None,
            require_issuer: false,
            requested_scopes: Vec::new(),
            created_at: now - 20,
            expires_at: now - 1,
        })
        .await
        .unwrap();
}

fn expired_count(config: &AuthConfig) -> i64 {
    rusqlite::Connection::open(&config.sqlite_path)
        .unwrap()
        .query_row("SELECT count(*) FROM upstream_oauth_state", [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[tokio::test]
async fn candidate_keeps_exact_provider_key_and_expired_rows_until_explicit_release() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let ordinary = AuthState::new(config.clone()).await.unwrap();
    seed_expired(&ordinary.store).await;
    let before = ordinary.store.inbound_provider_state().await.unwrap();
    let key = std::fs::read(&config.key_path).unwrap();
    drop(ordinary);
    let candidate =
        AuthState::new_candidate_with_resource_registry(config.clone(), ResourceRegistry::new())
            .await
            .unwrap();
    assert_eq!(
        candidate.store.inbound_provider_state().await.unwrap(),
        before
    );
    assert_eq!(candidate.inbound_provider_generation, before.generation);
    assert_eq!(std::fs::read(&config.key_path).unwrap(), key);
    assert_eq!(expired_count(&config), 1);
    assert!(candidate.cleanup_task.lock().unwrap().task.is_none());
    candidate.start_deferred_cleanup();
    candidate.start_deferred_cleanup();
    assert!(candidate.cleanup_task.lock().unwrap().task.is_some());
    tokio::time::timeout(Duration::from_secs(3), async {
        while expired_count(&config) != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn candidate_refuses_changed_provider_fingerprint_without_activation_or_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    let ordinary = AuthState::new(config.clone()).await.unwrap();
    seed_expired(&ordinary.store).await;
    let before = ordinary.store.inbound_provider_state().await.unwrap();
    drop(ordinary);
    config.google.client_id = "other-fixture-client".into();
    assert!(
        AuthState::new_candidate_with_resource_registry(config.clone(), ResourceRegistry::new())
            .await
            .is_err()
    );
    let persisted = SqliteStore::open_as_found(
        config.sqlite_path.clone(),
        config.token_encryption_key.clone(),
    )
    .await
    .unwrap();
    assert_eq!(persisted.inbound_provider_state().await.unwrap(), before);
    assert_eq!(expired_count(&config), 1);
}

#[tokio::test]
async fn candidate_refuses_missing_db_or_non_ed25519_key_without_creating_or_rotating() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    SigningKeys::load_or_create(&config.key_path).unwrap();
    assert!(
        AuthState::new_candidate_with_resource_registry(config.clone(), ResourceRegistry::new())
            .await
            .is_err()
    );
    assert!(!config.sqlite_path.exists());
    let ordinary = AuthState::new(config.clone()).await.unwrap();
    drop(ordinary);
    std::fs::write(&config.key_path, b"invalid-fixture-key").unwrap();
    assert!(
        AuthState::new_candidate_with_resource_registry(config.clone(), ResourceRegistry::new())
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read(&config.key_path).unwrap(),
        b"invalid-fixture-key"
    );
    assert!(!std::fs::read_dir(root.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("retired-")
    }));
}

#[cfg(feature = "upstream-oauth-rmcp")]
mod cleanup_ownership {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    #[derive(Default)]
    struct Source {
        closed: AtomicBool,
        active: Arc<AtomicUsize>,
        unknown: AtomicBool,
    }

    struct Lease(Arc<AtomicUsize>);
    impl labby_runtime::RuntimeDrainLease for Lease {}
    impl Drop for Lease {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl labby_runtime::RuntimeDrainSource for Source {
        fn enter(&self) -> Option<Arc<dyn labby_runtime::RuntimeDrainLease>> {
            if self.closed.load(Ordering::SeqCst) {
                return None;
            }
            self.active.fetch_add(1, Ordering::SeqCst);
            Some(Arc::new(Lease(Arc::clone(&self.active))))
        }

        fn mark_accounted(&self) -> bool {
            false
        }

        fn mark_unknown(&self) {
            self.unknown.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn actual_sqlite_cleanup_survives_join_timeout_and_joins_after_release() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let ordinary = AuthState::new(config.clone()).await.unwrap();
        seed_expired(&ordinary.store).await;
        assert!(ordinary.shutdown_cleanup().await);
        drop(ordinary);
        let source = Arc::new(Source::default());
        let candidate = AuthState::new_candidate_with_resource_registry_and_cleanup_drain(
            config.clone(),
            ResourceRegistry::new(),
            Some(source.clone()),
        )
        .await
        .unwrap();
        let blocker = rusqlite::Connection::open(&config.sqlite_path).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        candidate.start_deferred_cleanup();
        tokio::time::timeout(Duration::from_secs(2), async {
            while source.active.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            !candidate
                .shutdown_cleanup_with_timeout(Duration::from_millis(25))
                .await
        );
        assert!(source.unknown.load(Ordering::SeqCst));
        assert_eq!(source.active.load(Ordering::SeqCst), 1);
        blocker.execute_batch("COMMIT").unwrap();
        assert!(candidate.shutdown_cleanup().await);
        assert_eq!(source.active.load(Ordering::SeqCst), 0);
        assert_eq!(expired_count(&config), 0);
        // An old release callback cannot restart a stopped worker.
        candidate.start_deferred_cleanup();
        assert!(candidate.shutdown_cleanup().await);
        assert_eq!(source.active.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn deferred_cleanup_cannot_begin_on_closed_admission() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let ordinary = AuthState::new(config.clone()).await.unwrap();
        seed_expired(&ordinary.store).await;
        assert!(ordinary.shutdown_cleanup().await);
        drop(ordinary);
        let source = Arc::new(Source::default());
        source.closed.store(true, Ordering::SeqCst);
        let candidate = AuthState::new_candidate_with_resource_registry_and_cleanup_drain(
            config.clone(),
            ResourceRegistry::new(),
            Some(source.clone()),
        )
        .await
        .unwrap();
        candidate.start_deferred_cleanup();
        tokio::task::yield_now().await;
        assert!(candidate.shutdown_cleanup().await);
        assert_eq!(source.active.load(Ordering::SeqCst), 0);
        assert_eq!(expired_count(&config), 1);
        assert!(!source.unknown.load(Ordering::SeqCst));
    }
}
