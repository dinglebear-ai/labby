use super::*;

fn secure_test_path(directory: &tempfile::TempDir) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    directory.path().join("access.db")
}

#[tokio::test]
async fn fresh_store_has_exact_current_schema_and_security_pragmas() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let store = AccessStore::open(path).await.unwrap();

    assert_eq!(
        store.pragma_for_test("user_version").await.unwrap(),
        super::super::migrations::SCHEMA_VERSION.to_string()
    );
    assert_eq!(store.pragma_for_test("journal_mode").await.unwrap(), "wal");
    assert_eq!(store.pragma_for_test("synchronous").await.unwrap(), "2");
    assert_eq!(store.pragma_for_test("foreign_keys").await.unwrap(), "1");
    assert_eq!(store.pragma_for_test("busy_timeout").await.unwrap(), "5000");
    assert_eq!(
        store.tables_for_test().await.unwrap(),
        vec![
            "access_admission_buckets",
            "access_audit",
            "access_installations",
            "access_metadata",
            "access_security_events",
            "access_tombstones",
            "agent_definition_audit",
            "agent_definitions",
            "agent_sessions",
            "agent_task_audit",
            "agent_task_schedule_attempts",
            "agent_task_schedule_occurrences",
            "agent_task_schedules",
            "agent_tasks",
            "artifact_assignment_distributions",
            "artifact_authorities",
            "artifact_mirrors",
            "artifact_publisher_policies",
            "artifact_source_policies",
            "artifact_subscriptions",
            "authority_outbox_sequences",
            "authority_projection_outbox",
            "bootstrap_proofs",
            "credential_idempotency",
            "dev_container_image_builds",
            "dev_container_instances",
            "dev_container_launch_manifests",
            "dev_container_ledger",
            "dev_container_owner_quotas",
            "dev_container_published_images",
            "dev_container_template_drafts",
            "dev_container_template_environment",
            "dev_container_templates",
            "gateway_team_credential_bindings",
            "groups",
            "organizations",
            "platform_administrators",
            "principal_epochs",
            "principal_links",
            "principals",
            "project_credentials",
            "project_loadouts",
            "project_membership_epochs",
            "project_memberships",
            "project_policy_publications",
            "projects",
            "team_invitations",
            "team_memberships",
            "team_project_assignments",
        ]
    );
    assert_eq!(
        store.metadata_for_test().await.unwrap(),
        (
            super::super::migrations::SCHEMA_VERSION,
            super::super::migrations::SCHEMA_FINGERPRINT.to_string(),
            0,
        )
    );
}

#[tokio::test]
async fn canonical_reopen_preserves_data_and_global_revision() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let store = AccessStore::open(path.clone()).await.unwrap();
    store
        .execute_test_statement(
            "UPDATE access_metadata SET global_revision = 7 WHERE singleton = 1;",
        )
        .await
        .unwrap();
    drop(store);

    let reopened = AccessStore::open(path).await.unwrap();
    assert_eq!(reopened.metadata_for_test().await.unwrap().2, 7);
}

#[tokio::test]
async fn newer_schema_fails_closed() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let connection = Connection::open(&path).unwrap();
    let unsupported = super::super::migrations::SCHEMA_VERSION + 1;
    connection
        .pragma_update(None, "user_version", unsupported)
        .unwrap();
    drop(connection);
    restrict_permissions(&path).unwrap();
    assert!(matches!(
        AccessStore::open(path.clone()).await,
        Err(AccessStoreError::UnsupportedSchema {
            found,
            supported
        }) if found == unsupported && supported == super::super::migrations::SCHEMA_VERSION
    ));
}

#[tokio::test]
async fn stamped_v1_without_canonical_schema_identity_fails_closed() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let connection = Connection::open(&path).unwrap();
    connection
        .pragma_update(
            None,
            "user_version",
            super::super::migrations::V1_SCHEMA_VERSION,
        )
        .unwrap();
    drop(connection);
    restrict_permissions(&path).unwrap();

    assert!(matches!(
        AccessStore::open_with_migration_evidence(
            path.clone(),
            super::super::migrations::MigrationEvidenceSource::UnitFixture
        )
        .await,
        Err(AccessStoreError::IntegrityViolation { .. })
    ));
    let connection = Connection::open(&path).unwrap();
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        super::super::migrations::V1_SCHEMA_VERSION
    );
}

#[tokio::test]
async fn canonical_v1_migrates_to_current_and_preserves_revision() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(super::super::migrations::V1_METADATA_SCHEMA)
        .unwrap();
    connection
        .execute_batch(super::super::migrations::DOMAIN_SCHEMA)
        .unwrap();
    connection.execute("INSERT INTO access_metadata(singleton,schema_version,schema_fingerprint,global_revision,updated_at) VALUES(1,?1,?2,9,123)", rusqlite::params![super::super::migrations::V1_SCHEMA_VERSION, super::super::migrations::V1_SCHEMA_FINGERPRINT]).unwrap();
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
    restrict_permissions(&path).unwrap();

    let store = AccessStore::open_with_migration_evidence(
        path,
        super::super::migrations::MigrationEvidenceSource::UnitFixture,
    )
    .await
    .unwrap();
    assert_eq!(
        store.pragma_for_test("user_version").await.unwrap(),
        super::super::migrations::SCHEMA_VERSION.to_string()
    );
    assert_eq!(store.metadata_for_test().await.unwrap().2, 9);
    assert_eq!(
        store.bootstrap_metadata_for_test().await.unwrap(),
        (0, None)
    );
    let input = BootstrapOwnerInput::new(
        labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:primary",
        )
        .unwrap(),
        "Local",
        "Default",
    )
    .unwrap();
    assert!(matches!(
        store.bootstrap_owner(input).await,
        Err(AccessStoreError::BootstrapConflict)
    ));
}

#[tokio::test]
async fn legacy_schema_never_migrates_implicitly_on_open() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(super::super::migrations::V1_METADATA_SCHEMA)
        .unwrap();
    connection
        .execute_batch(super::super::migrations::DOMAIN_SCHEMA)
        .unwrap();
    connection.execute("INSERT INTO access_metadata(singleton,schema_version,schema_fingerprint,global_revision,updated_at) VALUES(1,?1,?2,9,123)", rusqlite::params![super::super::migrations::V1_SCHEMA_VERSION, super::super::migrations::V1_SCHEMA_FINGERPRINT]).unwrap();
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
    // Ordinary open reads LABBY_ACCESS_MIGRATION_EVIDENCE; the test
    // environment does not set it, so every legacy version is refused.
    let refused = AccessStore::open(path.clone()).await;
    assert!(
        matches!(
            refused,
            Err(AccessStoreError::MigrationApprovalRequired { found: 1 })
        ),
        "{refused:?}"
    );
    let connection = Connection::open(&path).unwrap();
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        super::super::migrations::V1_SCHEMA_VERSION
    );
}

#[tokio::test]
async fn populated_canonical_v1_migrates_healthy_but_is_not_bootstrap_pristine() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(super::super::migrations::V1_METADATA_SCHEMA)
        .unwrap();
    connection
        .execute_batch(super::super::migrations::DOMAIN_SCHEMA)
        .unwrap();
    connection.execute("INSERT INTO access_metadata(singleton,schema_version,schema_fingerprint,global_revision,updated_at) VALUES(1,?1,?2,4,123)", rusqlite::params![super::super::migrations::V1_SCHEMA_VERSION, super::super::migrations::V1_SCHEMA_FINGERPRINT]).unwrap();
    connection
        .execute(
            "INSERT INTO organizations VALUES('legacy-org','Legacy','active',0,1,1)",
            [],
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
    restrict_permissions(&path).unwrap();
    let store = AccessStore::open_with_migration_evidence(
        path,
        super::super::migrations::MigrationEvidenceSource::UnitFixture,
    )
    .await
    .unwrap();
    assert_eq!(
        store.bootstrap_metadata_for_test().await.unwrap(),
        (0, None)
    );
    let input = BootstrapOwnerInput::new(
        labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:primary",
        )
        .unwrap(),
        "Local",
        "Default",
    )
    .unwrap();
    assert!(matches!(
        store.bootstrap_owner(input).await,
        Err(AccessStoreError::BootstrapConflict)
    ));
}

#[tokio::test]
async fn canonical_names_and_metadata_do_not_hide_altered_schema_definition() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let store = AccessStore::open(path.clone()).await.unwrap();
    drop(store);

    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "DROP INDEX principal_links_external_unique;
                 CREATE INDEX principal_links_external_unique
                   ON principal_links(issuer, subject) WHERE link_kind = 'external';",
        )
        .unwrap();
    drop(connection);

    assert!(matches!(
        AccessStore::open(path).await,
        Err(AccessStoreError::IntegrityViolation {
            check: "schema_manifest"
        })
    ));
}

#[tokio::test]
async fn composite_foreign_keys_reject_cross_tenant_edges() {
    let directory = super::super::test_support::secure_tempdir();
    let store = AccessStore::open(secure_test_path(&directory))
        .await
        .unwrap();
    store.seed_tenant_test_rows().await.unwrap();
    let membership = store
        .execute_test_statement(
            "INSERT INTO project_memberships
             (membership_id, organization_id, project_id, principal_id, role, status,
              created_by, created_at, updated_at)
             VALUES ('mem_bad', 'org_b', 'project_a', 'principal_b', 'member', 'active',
                     'principal_b', 1, 1)",
        )
        .await;
    assert!(matches!(
        membership,
        Err(AccessStoreError::ForeignKeyViolation)
    ));
    let loadout = store
        .execute_test_statement(
            "INSERT INTO project_loadouts
             (organization_id, project_id, loadout_name, created_by, created_at, updated_at)
             VALUES ('org_b', 'project_a', 'default', 'principal_b', 1, 1)",
        )
        .await;
    assert!(matches!(
        loadout,
        Err(AccessStoreError::ForeignKeyViolation)
    ));

    let missing_same_tenant_parent = store
        .execute_test_statement(
            "INSERT INTO project_loadouts
                 (organization_id, project_id, loadout_name, created_by, created_at, updated_at)
                 VALUES ('org_a', 'missing', 'default', 'principal_a', 1, 1)",
        )
        .await;
    assert!(matches!(
        missing_same_tenant_parent,
        Err(AccessStoreError::ForeignKeyViolation)
    ));
}

#[tokio::test]
async fn principal_link_shape_and_uniqueness_are_database_invariants() {
    let directory = super::super::test_support::secure_tempdir();
    let store = AccessStore::open(secure_test_path(&directory))
        .await
        .unwrap();
    store.seed_tenant_test_rows().await.unwrap();
    store
        .execute_test_statement(
            "INSERT INTO principal_links
             (link_id, principal_id, link_kind, issuer, subject, credential_id, status,
              verification_generation, link_generation, created_at, updated_at)
             VALUES ('link_a', 'principal_a', 'external', 'https://idp.example.com', 'alice',
                     NULL, 'active', 1, 1, 1, 1)",
        )
        .await
        .unwrap();
    assert!(
        store
            .execute_test_statement(
                "INSERT INTO principal_links
             (link_id, principal_id, link_kind, issuer, subject, credential_id, status,
              verification_generation, link_generation, created_at, updated_at)
             VALUES ('link_dup', 'principal_b', 'external', 'https://idp.example.com', 'alice',
                     NULL, 'active', 1, 1, 1, 1)"
            )
            .await
            .is_err()
    );
    assert!(
        store
            .execute_test_statement(
                "INSERT INTO principal_links
             (link_id, principal_id, link_kind, issuer, subject, credential_id, status,
              verification_generation, link_generation, created_at, updated_at)
             VALUES ('link_bad', 'principal_a', 'external', NULL, 'alice', 'credential',
                     'active', 1, 1, 1, 1)"
            )
            .await
            .is_err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_weak_permissions_symlinks_hardlinks_and_corrupt_files() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let weak_directory = super::super::test_support::secure_tempdir();
    let weak_path = secure_test_path(&weak_directory);
    std::fs::write(&weak_path, []).unwrap();
    std::fs::set_permissions(&weak_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        AccessStore::open(weak_path).await,
        Err(AccessStoreError::InsecurePermissions { .. })
    ));

    let symlink_directory = super::super::test_support::secure_tempdir();
    let symlink_path = secure_test_path(&symlink_directory);
    let target = symlink_directory.path().join("target.db");
    std::fs::write(&target, []).unwrap();
    symlink(&target, &symlink_path).unwrap();
    assert!(matches!(
        AccessStore::open(symlink_path).await,
        Err(AccessStoreError::InsecurePath { .. })
    ));

    let hardlink_directory = super::super::test_support::secure_tempdir();
    let hardlink_path = secure_test_path(&hardlink_directory);
    let hardlink_target = hardlink_directory.path().join("other.db");
    let original = b"must remain byte-for-byte unchanged";
    std::fs::write(&hardlink_target, original).unwrap();
    std::fs::set_permissions(&hardlink_target, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::hard_link(&hardlink_target, &hardlink_path).unwrap();
    assert!(matches!(
        AccessStore::open(hardlink_path).await,
        Err(AccessStoreError::InsecurePath { .. })
    ));
    assert_eq!(std::fs::read(&hardlink_target).unwrap(), original);

    let corrupt_directory = super::super::test_support::secure_tempdir();
    let corrupt_path = secure_test_path(&corrupt_directory);
    std::fs::write(&corrupt_path, b"not a sqlite database").unwrap();
    std::fs::set_permissions(&corrupt_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(
        AccessStore::open(corrupt_path).await,
        Err(AccessStoreError::Corrupt)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn creates_new_leaf_and_store_with_owner_only_permissions_without_fixing_weak_dirs() {
    use std::os::unix::fs::PermissionsExt as _;

    let base = super::super::test_support::secure_tempdir();
    std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let leaf = base.path().join("access-state");
    let path = leaf.join("access.db");
    let store = AccessStore::open(path.clone()).await.unwrap();
    assert_eq!(
        std::fs::metadata(&leaf).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    drop(store);

    let weak = base.path().join("weak");
    std::fs::create_dir(&weak).unwrap();
    std::fs::set_permissions(&weak, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        AccessStore::open(weak.join("access.db")).await,
        Err(AccessStoreError::InsecurePath { .. })
    ));
    assert_eq!(
        std::fs::metadata(&weak).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_world_writable_non_sticky_parent_without_creating_store() {
    use std::os::unix::fs::PermissionsExt as _;

    let base = super::super::test_support::secure_tempdir();
    let weak = base.path().join("world-writable");
    std::fs::create_dir(&weak).unwrap();
    std::fs::set_permissions(&weak, std::fs::Permissions::from_mode(0o777)).unwrap();
    let path = weak.join("access.db");

    assert!(matches!(
        AccessStore::open(path.clone()).await,
        Err(AccessStoreError::InsecurePath { .. })
    ));
    assert!(
        !path.exists(),
        "validation must happen before store creation"
    );
    assert_eq!(
        std::fs::metadata(&weak).unwrap().permissions().mode() & 0o1777,
        0o0777,
        "the rejected directory must not be silently repaired or made sticky"
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn accepts_owner_only_store_below_trusted_macos_var_alias() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.path().join("access.db");
    AccessStore::open(path).await.unwrap();
}

#[tokio::test]
async fn file_stash_identity_is_resolved_from_principal_links_across_transports() {
    let directory = super::super::test_support::secure_tempdir();
    let store = AccessStore::open(secure_test_path(&directory))
        .await
        .unwrap();
    store.execute_test_statement("INSERT INTO organizations VALUES('org','Org','active',0,1,1); INSERT INTO principals VALUES('external-principal','org','user','active',NULL,1,1),('local-principal','org','service_account','active',NULL,1,1); INSERT INTO principal_links VALUES('external-link','external-principal','external','https://accounts.google.com','stable-subject',NULL,'active',1,1,1,1),('local-link','local-principal','local_credential',NULL,NULL,'static-credential','active',1,1,1,1);").await.unwrap();
    let browser = labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        "stable-subject",
    )
    .unwrap();
    let oauth = labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::OauthBearer,
        "https://accounts.google.com",
        "stable-subject",
    )
    .unwrap();
    let local = labby_auth::VerifiedIdentity::local_credential(
        labby_auth::Authenticator::StaticBearer,
        "static-credential",
    )
    .unwrap();
    assert_eq!(
        store
            .resolve_file_stash_principal(browser)
            .await
            .unwrap()
            .as_str(),
        "external-principal"
    );
    assert_eq!(
        store
            .resolve_file_stash_principal(oauth)
            .await
            .unwrap()
            .as_str(),
        "external-principal"
    );
    assert_eq!(
        store
            .resolve_file_stash_principal(local)
            .await
            .unwrap()
            .as_str(),
        "local-principal"
    );
    let missing = labby_auth::VerifiedIdentity::local_credential(
        labby_auth::Authenticator::UnixPeer,
        "missing",
    )
    .unwrap();
    assert!(matches!(
        store.resolve_file_stash_principal(missing).await,
        Err(AccessStoreError::IdentityUnavailable)
    ));
}

#[tokio::test]
async fn recipient_search_deadline_interrupts_sqlite_and_releases_admission() {
    let directory = super::super::test_support::secure_tempdir();
    let store = AccessStore::open(secure_test_path(&directory))
        .await
        .unwrap();
    store.execute_test_statement("INSERT INTO organizations VALUES('org','Org','active',0,1,1); INSERT INTO principals VALUES('owner','org','user','active','Owner',1,1),('recipient','org','user','active','Recipient',1,1);").await.unwrap();
    assert!(matches!(
        store
            .search_file_stash_recipients(
                super::super::AccessPrincipalId::for_test("owner"),
                "Rec".into(),
                20,
                Duration::ZERO,
            )
            .await,
        Err(AccessStoreError::Unavailable(message)) if message.contains("deadline")
    ));
    let recipients = store
        .search_file_stash_recipients(
            super::super::AccessPrincipalId::for_test("owner"),
            "Rec".into(),
            20,
            Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(recipients.len(), 1);
    assert_eq!(recipients[0].principal_id, "recipient");
}

#[tokio::test]
async fn recipient_search_deadline_includes_admission_wait() {
    let directory = super::super::test_support::secure_tempdir();
    let store = AccessStore::open(secure_test_path(&directory))
        .await
        .unwrap();
    let held = Arc::clone(&store.connection_admission)
        .acquire_owned()
        .await
        .unwrap();
    let started = tokio::time::Instant::now();
    let result = store
        .search_file_stash_recipients(
            super::super::AccessPrincipalId::for_test("owner"),
            "Rec".into(),
            20,
            Duration::from_millis(10),
        )
        .await;
    assert!(matches!(
        result,
        Err(AccessStoreError::Unavailable(message)) if message.contains("deadline")
    ));
    assert!(started.elapsed() < Duration::from_millis(100));
    drop(held);
}

#[tokio::test]
async fn file_stash_active_principal_lease_linearizes_deactivation() {
    let directory = super::super::test_support::secure_tempdir();
    let store = AccessStore::open(secure_test_path(&directory))
        .await
        .unwrap();
    store.execute_test_statement("INSERT INTO organizations VALUES('org','Org','active',0,1,1); INSERT INTO principals VALUES('recipient','org','user','active',NULL,1,1); INSERT INTO principal_links VALUES('link','recipient','local_credential',NULL,NULL,'credential','active',1,1,1,1);").await.unwrap();
    let identity = labby_auth::VerifiedIdentity::local_credential(
        labby_auth::Authenticator::StaticBearer,
        "credential",
    )
    .unwrap();
    let lease = store
        .resolve_and_lease_file_stash_principal(identity)
        .await
        .unwrap()
        .1;
    tokio::time::timeout(Duration::from_millis(25), store.metadata_for_test())
        .await
        .expect("a Stash lease must not monopolize AccessStore admission")
        .unwrap();
    let mutation_store = store.clone();
    let mut mutation = tokio::spawn(async move {
        mutation_store
            .deactivate_principal_for_test("recipient")
            .await
            .unwrap();
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut mutation)
            .await
            .is_err()
    );
    drop(lease);
    mutation.await.unwrap();
    assert!(matches!(
        store
            .lease_active_file_stash_principal(super::super::AccessPrincipalId::for_test(
                "recipient"
            ))
            .await,
        Err(AccessStoreError::IdentityUnavailable)
    ));
}

#[tokio::test]
async fn open_existing_current_does_not_rewrite_principal_labels() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let store = AccessStore::open(path.clone()).await.unwrap();
    let input = BootstrapOwnerInput::new(
        labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:primary",
        )
        .unwrap(),
        "Acme",
        "Default",
    )
    .unwrap();
    store.bootstrap_owner(input).await.unwrap();
    store
        .execute_test_statement(
            "UPDATE principals SET display_name=NULL WHERE principal_id='bootstrap-owner'",
        )
        .await
        .unwrap();
    drop(store);

    let reopened = AccessStore::open_existing_current(path).await.unwrap();
    let label = reopened
        .with_connection(|connection| {
            connection
                .query_row(
                    "SELECT display_name FROM principals WHERE principal_id='bootstrap-owner'",
                    [],
                    |row| row.get::<_, Option<String>>(0),
                )
                .map_err(map_sqlite_error)
        })
        .await
        .unwrap();
    assert_eq!(label, None);
}

#[tokio::test]
async fn startup_backfill_labels_only_active_human_project_owners() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    let store = AccessStore::open(path).await.unwrap();
    store.execute_test_statement("INSERT INTO organizations VALUES('org','Acme','active',0,1,1); INSERT INTO principals VALUES('owner','org','user','active',NULL,1,1),('service','org','service_account','active',NULL,1,1),('disabled','org','user','disabled',NULL,1,1),('viewer','org','user','active',NULL,1,1),('inactive-project-owner','org','user','active',NULL,1,1); INSERT INTO projects VALUES('project','org','Project','active',0,1,1),('inactive-project','org','Inactive','disabled',0,1,1); INSERT INTO project_memberships VALUES('m1','org','project','owner','owner','active','owner',1,1),('m2','org','project','service','owner','active','owner',1,1),('m3','org','project','disabled','owner','active','owner',1,1),('m4','org','project','viewer','viewer','active','owner',1,1),('m5','org','inactive-project','inactive-project-owner','owner','active','owner',1,1);").await.unwrap();
    store
        .with_connection(|connection| backfill_owner_display_labels(connection))
        .await
        .unwrap();
    let labels = store.with_connection(|connection| {
            let mut statement = connection.prepare("SELECT principal_id,display_name FROM principals WHERE organization_id='org' ORDER BY principal_id").map_err(map_sqlite_error)?;
            let rows = statement.query_map([], |row| Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?))).map_err(map_sqlite_error)?;
            rows.collect::<Result<Vec<_>,_>>().map_err(map_sqlite_error)
        }).await.unwrap();
    assert_eq!(
        labels,
        vec![
            ("disabled".into(), None),
            ("inactive-project-owner".into(), None),
            ("owner".into(), Some("Acme owner".into())),
            ("service".into(), None),
            ("viewer".into(), None)
        ]
    );
}
