use super::*;

fn rewrite_manifest(bundle: &Path, mutate: impl FnOnce(&mut DurableStateManifest)) {
    let path = bundle.join("manifest.json");
    let mut manifest: DurableStateManifest =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    mutate(&mut manifest);
    fs::write(path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
}

#[test]
fn external_file_discovery_ignores_unrelated_dotenv_values() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    let external_db = temp.path().join("auth.db");
    write_private(&external_db, b"auth").unwrap();
    write_private(
        &root.join(".env"),
        format!(
            "LABBY_BIND_ADDR=127.0.0.1:3030\nUNRELATED_ABSOLUTE='{}'\nLABBY_AUTH_SQLITE_PATH='{}'\n",
            temp.path().join("unrelated").display(),
            external_db.display()
        )
        .as_bytes(),
    )
    .unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();

    let files = configured_external_files(&paths).unwrap();

    assert!(files.contains(&fs::canonicalize(&external_db).unwrap()));
    assert!(!files.contains(&temp.path().join("unrelated")));
}

#[cfg(unix)]
#[test]
fn bundle_location_rejects_direct_and_symlinked_installation_descendants() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let direct = root.join("backup");
    assert!(
        ensure_bundle_outside_installation_root(&direct, &paths)
            .unwrap_err()
            .to_string()
            .contains("outside")
    );

    let alias = temp.path().join("installation-alias");
    symlink(&root, &alias).unwrap();
    assert!(ensure_bundle_outside_installation_root(&alias.join("backup"), &paths).is_err());
    ensure_bundle_outside_installation_root(&temp.path().join("backup"), &paths).unwrap();
}

#[test]
fn browser_ownership_lock_is_neither_exported_nor_restorable() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    private_dir(&root.join("browser")).unwrap();
    let lock = root.join("browser/browser.db.lock");
    write_private(&lock, b"owner").unwrap();
    let mut files = Vec::new();
    collect_files(&root, &root, &mut files).unwrap();
    assert!(!files.contains(&lock));
    let paths = InstallationPaths::from_root(&root).unwrap();
    let manifest = DurableStateManifest {
        manifest_version: MANIFEST_VERSION,
        labby_version: env!("CARGO_PKG_VERSION").to_string(),
        installation_root: root.clone(),
        entries: vec![DurableStateEntry {
            source: lock,
            payload: PathBuf::from("payload/lock"),
            size: 5,
            sha256: String::new(),
            mode: 0o600,
        }],
    };
    assert!(trusted_restore_destinations(&paths, &manifest, &[]).is_err());
}

#[test]
fn full_state_and_external_auth_files_round_trip_with_integrity() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    let external_db = temp.path().join("external-auth.db");
    let external_key = temp.path().join("external-auth.pem");
    write_private(&external_db, b"auth-v1").unwrap();
    write_private(&external_key, b"key-v1").unwrap();
    write_private(&root.join("state.db"), b"state-v1").unwrap();
    private_dir(&root.join("snippets")).unwrap();
    write_private(&root.join("snippets/operator.ts"), b"durable").unwrap();
    let config = format!(
        "config_version = 1\n[auth]\nsqlite_path = {:?}\nkey_path = {:?}\n",
        external_db.display().to_string(),
        external_key.display().to_string()
    );
    write_private(&root.join("config.toml"), config.as_bytes()).unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let _lock = InstallationLifecycleLock::acquire_offline(&paths).unwrap();
    let bundle = temp.path().join("backup");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    let manifest = export_locked(&paths, &bundle).unwrap();
    assert!(
        manifest
            .entries
            .iter()
            .any(|entry| entry.source == fs::canonicalize(&external_db).unwrap())
    );
    assert!(
        !manifest
            .entries
            .iter()
            .any(|entry| entry.source == paths.lifecycle_lock())
    );

    fs::write(root.join("state.db"), b"broken").unwrap();
    fs::write(&external_db, b"broken").unwrap();
    let external_wal = external_db.with_extension("db-wal");
    let external_shm = external_db.with_extension("db-shm");
    write_private(&external_wal, b"post-backup WAL").unwrap();
    write_private(&external_shm, b"post-backup shared memory").unwrap();
    write_private(&root.join("post-backup"), b"remove-me").unwrap();
    restore_bundle_locked(&paths, &bundle).unwrap();
    assert_eq!(fs::read(root.join("state.db")).unwrap(), b"state-v1");
    assert_eq!(fs::read(external_db).unwrap(), b"auth-v1");
    assert!(!root.join("post-backup").exists());
    assert!(!external_wal.exists());
    assert!(!external_shm.exists());

    let payload = bundle.join(&manifest.entries[0].payload);
    fs::write(payload, b"tampered").unwrap();
    assert!(
        verify_bundle_locked(&bundle, None)
            .unwrap_err()
            .to_string()
            .contains("integrity mismatch")
    );
}

#[cfg(unix)]
#[test]
fn agent_session_folders_are_left_out_of_export_and_kept_by_restore() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root.join("agent-host")).unwrap();
    write_private(&root.join("agent-host/sessions.sqlite3"), b"index-v1").unwrap();
    let project = root.join("agent-host/workspaces/61");
    private_dir(&project.join("node_modules/.bin")).unwrap();
    let link = project.join("node_modules/.bin/x");
    symlink("../x.js", &link).unwrap();
    write_private(&project.join("main.rs"), b"before").unwrap();
    fs::hard_link(project.join("main.rs"), project.join("copy.rs")).unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let bundle = temp.path().join("backup");
    private_dir(&bundle.join("payload")).unwrap();

    let manifest = export_locked(&paths, &bundle).unwrap();
    let sources: Vec<_> = manifest.entries.iter().map(|entry| &entry.source).collect();
    assert_eq!(sources, [&root.join("agent-host/sessions.sqlite3")]);

    // Restore puts the index back and leaves live agent files alone,
    // including ones written after the backup.
    fs::write(root.join("agent-host/sessions.sqlite3"), b"broken").unwrap();
    fs::write(project.join("main.rs"), b"after").unwrap();
    restore_bundle_locked(&paths, &bundle).unwrap();
    assert_eq!(
        fs::read(root.join("agent-host/sessions.sqlite3")).unwrap(),
        b"index-v1"
    );
    assert_eq!(fs::read(project.join("main.rs")).unwrap(), b"after");
    assert_eq!(fs::read_link(&link).unwrap(), Path::new("../x.js"));

    // Only that folder is left out: a link beside it, or in its place, is
    // refused and not followed.
    let beside = root.join("agent-host/link");
    symlink(&project, &beside).unwrap();
    let mut files = Vec::new();
    assert!(collect_files(&root, &root, &mut files).is_err());
    fs::remove_file(&beside).unwrap();
    fs::rename(
        root.join("agent-host/workspaces"),
        temp.path().join("moved"),
    )
    .unwrap();
    symlink(
        temp.path().join("moved"),
        root.join("agent-host/workspaces"),
    )
    .unwrap();
    let error = collect_files(&root, &root, &mut files).unwrap_err();
    assert!(error.to_string().contains("symlink"), "{error}");
}

#[cfg(unix)]
#[test]
fn export_rejects_symlinked_state() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    write_private(&temp.path().join("secret"), b"secret").unwrap();
    symlink(temp.path().join("secret"), root.join("escape")).unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let bundle = temp.path().join("backup");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    assert!(
        export_locked(&paths, &bundle)
            .unwrap_err()
            .to_string()
            .contains("symlink")
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_ancestor_chain() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let actual = temp.path().join("actual");
    private_dir(&actual).unwrap();
    write_private(&actual.join("key"), &[7_u8; 32]).unwrap();
    let linked = temp.path().join("linked");
    symlink(&actual, &linked).unwrap();
    let error = reject_symlink_chain(&linked.join("key")).unwrap_err();
    assert!(error.to_string().contains("symlink path rejected"));
}

#[test]
fn verification_rejects_schema_integrity_mode_and_payload_set_drift() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    write_private(&root.join("state"), b"value").unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let make = |name: &str| {
        let bundle = temp.path().join(name);
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        export_locked(&paths, &bundle).unwrap();
        bundle
    };
    let schema = make("schema");
    rewrite_manifest(&schema, |m| m.manifest_version += 1);
    assert!(
        verify_bundle_locked(&schema, None)
            .unwrap_err()
            .to_string()
            .contains("unsupported")
    );
    let size = make("size");
    rewrite_manifest(&size, |m| m.entries[0].size += 1);
    assert!(
        verify_bundle_locked(&size, None)
            .unwrap_err()
            .to_string()
            .contains("integrity mismatch")
    );
    let mode = make("mode");
    rewrite_manifest(&mode, |m| m.entries[0].mode = 0o666);
    assert!(
        verify_bundle_locked(&mode, None)
            .unwrap_err()
            .to_string()
            .contains("insecure manifest mode")
    );
    let missing = make("missing");
    let manifest = verify_bundle_locked(&missing, None).unwrap();
    fs::remove_file(missing.join(&manifest.entries[0].payload)).unwrap();
    assert!(verify_bundle_locked(&missing, None).is_err());
    let extra = make("extra");
    write_private(&extra.join("payload/extra"), b"extra").unwrap();
    assert!(
        verify_bundle_locked(&extra, None)
            .unwrap_err()
            .to_string()
            .contains("extra payload")
    );
}

#[test]
fn lifecycle_lock_contention_blocks_offline_dr() {
    let temp = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
    let _held = InstallationLifecycleLock::acquire_daemon(&paths).unwrap();
    assert!(
        InstallationLifecycleLock::acquire_offline(&paths)
            .unwrap_err()
            .to_string()
            .contains("already held")
    );
}

#[test]
fn duplicate_external_destination_mapping_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    write_private(&root.join("state"), b"value").unwrap();
    let paths = InstallationPaths::from_root(root).unwrap();
    let bundle = temp.path().join("bundle");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    export_locked(&paths, &bundle).unwrap();
    let source_bundle = bundle.clone();
    rewrite_manifest(&bundle, |m| {
        let original = &m.entries[0];
        let payload = PathBuf::from("payload/duplicate");
        fs::copy(
            source_bundle.join(&original.payload),
            source_bundle.join(&payload),
        )
        .unwrap();
        m.entries.push(DurableStateEntry {
            source: original.source.clone(),
            payload,
            size: original.size,
            sha256: original.sha256.clone(),
            mode: original.mode,
        });
    });
    assert!(
        verify_bundle_locked(&bundle, None)
            .unwrap_err()
            .to_string()
            .contains("duplicate manifest source")
    );
}

#[test]
fn restore_rejects_manifest_controlled_absolute_destination() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    write_private(&root.join("state"), b"value").unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let bundle = temp.path().join("bundle");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    export_locked(&paths, &bundle).unwrap();
    rewrite_manifest(&bundle, |manifest| {
        manifest.entries[0].source = temp.path().join("attacker-selected");
    });
    let error = restore_bundle_locked(&paths, &bundle).unwrap_err();
    assert!(format!("{error:#}").contains("unconfigured external"));
    assert!(!temp.path().join("attacker-selected").exists());
}

#[test]
fn future_minor_backup_is_rejected() {
    assert!(ensure_version_compatible("1.999.0").is_err());
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn same_major_backup_restores_and_migrates_real_databases() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    let auth = root.join("auth.db");
    let access = root.join("access.db");
    let usage = root.join("usage.db");
    {
        let connection = rusqlite::Connection::open(&auth).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE registered_clients (
                   client_id TEXT PRIMARY KEY, redirect_uris TEXT NOT NULL,
                   created_at INTEGER NOT NULL
                 );
                 CREATE TABLE refresh_tokens (
                   refresh_token_hash TEXT PRIMARY KEY, client_id TEXT NOT NULL,
                   subject TEXT NOT NULL, resource TEXT NOT NULL DEFAULT '',
                   scope TEXT NOT NULL, provider_refresh_token TEXT,
                   created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL
                 );
                 INSERT INTO registered_clients VALUES ('n1','[\"http://127.0.0.1/callback\"]',1);
                 PRAGMA user_version = 3;",
            )
            .unwrap();
    }
    {
        let connection = rusqlite::Connection::open(&usage).unwrap();
        connection
            .execute_batch(
                "PRAGMA user_version = 1;
                 CREATE TABLE upstream_calls (
                   id INTEGER PRIMARY KEY AUTOINCREMENT, ts_unix INTEGER NOT NULL,
                   upstream_name TEXT NOT NULL, tool_name TEXT NOT NULL,
                   actor TEXT NOT NULL DEFAULT 'unattributed', outcome TEXT NOT NULL,
                   elapsed_ms INTEGER NOT NULL
                 );
                 INSERT INTO upstream_calls
                   (ts_unix,upstream_name,tool_name,actor,outcome,elapsed_ms)
                   VALUES (1,'n1','probe','operator','ok',1);",
            )
            .unwrap();
    }
    {
        let connection = rusqlite::Connection::open(&access).unwrap();
        connection
            .execute_batch(crate::access::migration_fixture::V1_METADATA_SCHEMA)
            .unwrap();
        connection
            .execute_batch(crate::access::migration_fixture::DOMAIN_SCHEMA)
            .unwrap();
        connection
            .execute(
                "INSERT INTO access_metadata(
                   singleton, schema_version, schema_fingerprint, global_revision, updated_at
                 ) VALUES(1, ?1, ?2, 9, 123)",
                rusqlite::params![
                    crate::access::migration_fixture::V1_SCHEMA_VERSION,
                    crate::access::migration_fixture::V1_SCHEMA_FINGERPRINT
                ],
            )
            .unwrap();
        connection
            .pragma_update(
                None,
                "application_id",
                crate::access::migration_fixture::APPLICATION_ID,
            )
            .unwrap();
        connection
            .pragma_update(
                None,
                "user_version",
                crate::access::migration_fixture::V1_SCHEMA_VERSION,
            )
            .unwrap();
    }
    #[cfg(unix)]
    for database in [&auth, &access, &usage] {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(database, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let paths = InstallationPaths::from_root(&root).unwrap();
    let bundle = temp.path().join("bundle");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    export_locked(&paths, &bundle).unwrap();
    // Same major as this build, lowest minor/patch: the restore path must accept
    // any same-major producer, so the fixture must not pin a literal major.
    rewrite_manifest(&bundle, |manifest| {
        manifest.labby_version = format!("{}.0.0", env!("CARGO_PKG_VERSION_MAJOR"));
    });
    restore_bundle_locked(&paths, &bundle).unwrap();

    drop(
        labby_auth::sqlite::SqliteStore::open(auth.clone())
            .await
            .unwrap(),
    );
    // Restoring a same-major backup does not silently cross the access
    // store's ownership boundary: the restored legacy store is
    // checkpointed and approved, exactly as an operator would, and the
    // migration activates only against that approval.
    let evidence = crate::access::migration_fixture::approve_restored_store(
        &access,
        &temp.path().join("access-restore.checkpoint.db"),
        &temp.path().join("access-restore-approval.json"),
    );
    drop(
        crate::access::AccessStore::open_with_migration_evidence(access.clone(), evidence)
            .await
            .unwrap(),
    );
    drop(
        labby_gateway::usage::UsageStore::open(usage.clone())
            .await
            .unwrap(),
    );
    let auth_db = rusqlite::Connection::open(auth).unwrap();
    let access_db = rusqlite::Connection::open(access).unwrap();
    let usage_db = rusqlite::Connection::open(usage).unwrap();
    assert_eq!(
        auth_db
            .query_row(
                "SELECT client_id FROM registered_clients WHERE client_id='n1'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "n1"
    );
    assert_eq!(
        usage_db
            .query_row(
                "SELECT upstream_name FROM upstream_calls WHERE upstream_name='n1'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "n1"
    );
    assert!(
        auth_db
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
            > 3
    );
    assert!(
        access_db
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
            > crate::access::migration_fixture::V1_SCHEMA_VERSION
    );
    assert_eq!(
        access_db
            .query_row(
                "SELECT global_revision FROM access_metadata WHERE singleton=1",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        9
    );
    assert!(
        usage_db
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
            > 1
    );
}

#[test]
fn recovery_authentication_rejects_manifest_tamper_wrong_key_and_replayed_tag() {
    let key = [7_u8; 32];
    let wrong_key = [8_u8; 32];
    let original = br#"{"installation_root":"/trusted/a"}"#;
    let changed = br#"{"installation_root":"/trusted/b"}"#;
    let tag = authentication_tag(&key, original).unwrap();
    verify_authentication(&key, original, &tag).unwrap();
    assert!(verify_authentication(&key, changed, &tag).is_err());
    assert!(verify_authentication(&wrong_key, original, &tag).is_err());
    assert!(
        verify_authentication(&key, changed, &tag)
            .unwrap_err()
            .to_string()
            .contains("wrong key or modified manifest")
    );
}

#[test]
fn fsynced_journal_recovers_an_interrupted_activation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let target = paths.root().join("state");
    let prior = paths.root().join(".state.labby-rollback-test");
    let staged = paths.root().join(".state.labby-restore-test");
    write_private(&prior, b"prior").unwrap();
    write_private(&target, b"replacement").unwrap();
    write_private(&staged, b"staged").unwrap();
    persist_journal(
        &paths.root().join("restore.journal.json"),
        &RestoreJournal {
            committed: false,
            entries: vec![RestoreJournalEntry {
                target: target.clone(),
                prior: Some(prior.clone()),
                staged: Some(staged.clone()),
                phase: RestorePhase::Activated,
            }],
        },
    )
    .unwrap();
    recover_interrupted_restore(&paths).unwrap();
    assert_eq!(fs::read(target).unwrap(), b"prior");
    assert!(!prior.exists());
    assert!(!staged.exists());
    assert!(!paths.root().join("restore.journal.json").exists());
}

#[test]
fn planned_journal_recovery_never_removes_an_unmoved_existing_target() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let target = paths.root().join("state");
    let prior = paths.root().join(".state.labby-rollback-test");
    let staged = paths.root().join(".state.labby-restore-test");
    write_private(&target, b"original").unwrap();
    persist_journal(
        &paths.root().join("restore.journal.json"),
        &RestoreJournal {
            committed: false,
            entries: vec![RestoreJournalEntry {
                target: target.clone(),
                prior: Some(prior),
                staged: Some(staged),
                phase: RestorePhase::Planned,
            }],
        },
    )
    .unwrap();
    recover_interrupted_restore(&paths).unwrap();
    assert_eq!(fs::read(target).unwrap(), b"original");
}

#[test]
fn journal_recovery_is_safe_at_every_existing_and_new_target_boundary() {
    struct Case {
        name: &'static str,
        committed: bool,
        phase: RestorePhase,
        target: Option<&'static [u8]>,
        prior: Option<&'static [u8]>,
        staged: bool,
        expected: Option<&'static [u8]>,
    }
    let cases = [
        Case {
            name: "existing-planned",
            committed: false,
            phase: RestorePhase::Planned,
            target: Some(b"old"),
            prior: None,
            staged: false,
            expected: Some(b"old"),
        },
        Case {
            name: "existing-renamed-before-phase",
            committed: false,
            phase: RestorePhase::Planned,
            target: None,
            prior: Some(b"old"),
            staged: true,
            expected: Some(b"old"),
        },
        Case {
            name: "existing-prior-moved",
            committed: false,
            phase: RestorePhase::PriorMoved,
            target: None,
            prior: Some(b"old"),
            staged: true,
            expected: Some(b"old"),
        },
        Case {
            name: "existing-activated",
            committed: false,
            phase: RestorePhase::Activated,
            target: Some(b"new"),
            prior: Some(b"old"),
            staged: false,
            expected: Some(b"old"),
        },
        Case {
            name: "new-planned",
            committed: false,
            phase: RestorePhase::Planned,
            target: None,
            prior: None,
            staged: true,
            expected: None,
        },
        Case {
            name: "new-prior-moved",
            committed: false,
            phase: RestorePhase::PriorMoved,
            target: None,
            prior: None,
            staged: true,
            expected: None,
        },
        Case {
            name: "new-activated",
            committed: false,
            phase: RestorePhase::Activated,
            target: Some(b"new"),
            prior: None,
            staged: false,
            expected: None,
        },
        Case {
            name: "committed-activated",
            committed: true,
            phase: RestorePhase::Activated,
            target: Some(b"new"),
            prior: Some(b"old"),
            staged: false,
            expected: Some(b"new"),
        },
    ];
    for case in cases {
        let temp = tempfile::tempdir().unwrap();
        let paths = InstallationPaths::from_root(temp.path().join(case.name)).unwrap();
        private_dir(paths.root()).unwrap();
        let target = paths.root().join("state");
        let prior = paths.root().join(".state.labby-rollback-test");
        let staged = paths.root().join(".state.labby-restore-test");
        if let Some(bytes) = case.target {
            write_private(&target, bytes).unwrap();
        }
        if let Some(bytes) = case.prior {
            write_private(&prior, bytes).unwrap();
        }
        if case.staged {
            write_private(&staged, b"new").unwrap();
        }
        persist_journal(
            &paths.root().join("restore.journal.json"),
            &RestoreJournal {
                committed: case.committed,
                entries: vec![RestoreJournalEntry {
                    target: target.clone(),
                    prior: case.prior.map(|_| prior.clone()),
                    staged: case.staged.then_some(staged.clone()),
                    phase: case.phase,
                }],
            },
        )
        .unwrap();
        recover_interrupted_restore(&paths).unwrap();
        assert_eq!(target.exists(), case.expected.is_some(), "{}", case.name);
        if let Some(expected) = case.expected {
            assert_eq!(fs::read(&target).unwrap(), expected, "{}", case.name);
        }
        assert!(!prior.exists(), "{} retained prior", case.name);
        assert!(!staged.exists(), "{} retained staged", case.name);
    }
}

#[test]
fn new_target_activation_before_activated_phase_is_rolled_back() {
    let temp = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
    private_dir(paths.root()).unwrap();
    let target = paths.root().join("state");
    let staged = paths.root().join(".state.labby-restore-test");

    // Exact crash point: the staged file was renamed into place, but the
    // durable journal still records the preceding PriorMoved phase.
    write_private(&target, b"new").unwrap();
    persist_journal(
        &paths.root().join("restore.journal.json"),
        &RestoreJournal {
            committed: false,
            entries: vec![RestoreJournalEntry {
                target: target.clone(),
                prior: None,
                staged: Some(staged.clone()),
                phase: RestorePhase::PriorMoved,
            }],
        },
    )
    .unwrap();

    recover_interrupted_restore(&paths).unwrap();

    assert!(!target.exists());
    assert!(!staged.exists());
    assert!(!paths.root().join("restore.journal.json").exists());
}

#[test]
fn retained_journal_after_completed_rollback_preserves_original_target() {
    let temp = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
    private_dir(paths.root()).unwrap();
    for name in ["a", "b"] {
        write_private(&paths.root().join(name), b"backup").unwrap();
    }
    let bundle = temp.path().join("bundle");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    export_locked(&paths, &bundle).unwrap();
    for name in ["a", "b"] {
        fs::write(paths.root().join(name), b"current original").unwrap();
    }
    let mut moved = 0;
    let error = restore_bundle_locked_with_hooks(
        &paths,
        &bundle,
        &mut |path| {
            if path.exists() && path.to_string_lossy().contains(".labby-restore-") {
                Err(std::io::Error::other("injected staged cleanup failure"))
            } else {
                fs::remove_file(path)
            }
        },
        &mut |_| {
            moved += 1;
            ensure!(moved != 2, "injected failure after first target activation");
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("injected staged cleanup failure"));
    assert!(paths.root().join("restore.journal.json").exists());
    recover_interrupted_restore(&paths).unwrap();
    for name in ["a", "b"] {
        assert_eq!(
            fs::read(paths.root().join(name)).unwrap(),
            b"current original"
        );
    }
    assert!(!paths.root().join("restore.journal.json").exists());
    assert_eq!(fs::read_dir(paths.root()).unwrap().count(), 2);
}

#[test]
fn committed_journal_finishes_cleanup_without_rolling_back() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let target = paths.root().join("state");
    let prior = paths.root().join(".state.labby-rollback-test");
    write_private(&prior, b"prior").unwrap();
    write_private(&target, b"replacement").unwrap();
    persist_journal(
        &paths.root().join("restore.journal.json"),
        &RestoreJournal {
            committed: true,
            entries: vec![RestoreJournalEntry {
                target: target.clone(),
                prior: Some(prior.clone()),
                staged: None,
                phase: RestorePhase::Activated,
            }],
        },
    )
    .unwrap();
    recover_interrupted_restore(&paths).unwrap();
    assert_eq!(fs::read(target).unwrap(), b"replacement");
    assert!(!prior.exists());
}

#[test]
fn failure_after_moving_prior_restores_original_files() {
    for remove_extra in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("installation");
        private_dir(&root).unwrap();
        write_private(&root.join("state"), b"backup").unwrap();
        let paths = InstallationPaths::from_root(&root).unwrap();
        let bundle = temp.path().join("bundle");
        private_dir(&bundle).unwrap();
        private_dir(&bundle.join("payload")).unwrap();
        export_locked(&paths, &bundle).unwrap();
        fs::write(root.join("state"), b"current").unwrap();
        if remove_extra {
            write_private(&root.join("extra"), b"extra-current").unwrap();
        }
        let error = restore_bundle_locked_with_hooks(
            &paths,
            &bundle,
            &mut |path| fs::remove_file(path),
            &mut |_| bail!("injected failure before directory sync"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("prior files rolled back"));
        assert_eq!(fs::read(root.join("state")).unwrap(), b"current");
        if remove_extra {
            assert_eq!(fs::read(root.join("extra")).unwrap(), b"extra-current");
        }
        assert!(!root.join("restore.journal.json").exists());
        assert!(fs::read_dir(&root).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".labby-")
        }));
    }
}

#[test]
fn committed_restore_reports_deterministic_cleanup_failure() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    write_private(&root.join("state"), b"backup").unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let bundle = temp.path().join("bundle");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    export_locked(&paths, &bundle).unwrap();
    fs::write(root.join("state"), b"changed").unwrap();

    let mut cleanup = |path: &Path| {
        if path.to_string_lossy().contains(".labby-rollback-") {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected cleanup failure",
            ))
        } else {
            fs::remove_file(path)
        }
    };
    let outcome = restore_bundle_locked_with_cleanup(&paths, &bundle, &mut cleanup).unwrap();
    assert_eq!(fs::read(root.join("state")).unwrap(), b"backup");
    let warning = outcome
        .maintenance_warning
        .expect("committed cleanup warning");
    assert!(warning.contains("1 cleanup operation(s) failed"));
    assert!(!warning.contains("injected cleanup failure"));
    assert!(!warning.contains(root.to_string_lossy().as_ref()));
    assert!(!paths.root().join("restore.journal.json").exists());
}

#[cfg(unix)]
#[test]
fn export_rejects_hardlinked_state() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    write_private(&root.join("state"), b"value").unwrap();
    fs::hard_link(root.join("state"), root.join("alias")).unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let bundle = temp.path().join("bundle");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    assert!(format!("{:#}", export_locked(&paths, &bundle).unwrap_err()).contains("hard-linked"));
}

#[cfg(unix)]
#[test]
fn restore_rejects_symlinked_destination_ancestor() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    write_private(&root.join("state"), b"value").unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let bundle = temp.path().join("bundle");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    export_locked(&paths, &bundle).unwrap();
    fs::remove_file(root.join("state")).unwrap();
    private_dir(&temp.path().join("outside")).unwrap();
    symlink(temp.path().join("outside"), root.join("linked")).unwrap();
    rewrite_manifest(&bundle, |manifest| {
        manifest.entries[0].source = paths.root().join("linked/state");
    });
    let error = restore_bundle_locked(&paths, &bundle).unwrap_err();
    assert!(format!("{error:#}").contains("symlink"));
    assert!(!temp.path().join("outside/state").exists());
}

#[cfg(unix)]
#[test]
fn insecure_bundle_and_destination_symlink_are_rejected() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    write_private(&root.join("state"), b"value").unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let bundle = temp.path().join("bundle");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    export_locked(&paths, &bundle).unwrap();
    fs::set_permissions(&bundle, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(
        verify_bundle_locked(&bundle, None)
            .unwrap_err()
            .to_string()
            .contains("world-writable")
    );
    fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(root.join("state")).unwrap();
    let outside = temp.path().join("outside");
    write_private(&outside, b"outside").unwrap();
    symlink(&outside, root.join("state")).unwrap();
    let error = restore_bundle_locked(&paths, &bundle).unwrap_err();
    assert!(format!("{error:#}").contains("symlink"));
    assert_eq!(fs::read(outside).unwrap(), b"outside");
}

#[cfg(unix)]
#[test]
fn mid_transaction_failure_restores_exact_prior_bytes_and_mode() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    let first = root.join("first");
    write_private(&first, b"prior").unwrap();
    fs::set_permissions(&first, fs::Permissions::from_mode(0o600)).unwrap();
    let blocker = root.join("blocker");
    write_private(&blocker, b"not-a-directory").unwrap();
    let bundle = temp.path().join("bundle");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    write_private(&bundle.join("payload/one"), b"replacement").unwrap();
    write_private(&bundle.join("payload/two"), b"unreachable").unwrap();
    let entry = |source: PathBuf, payload: &str, bytes: &[u8]| DurableStateEntry {
        source,
        payload: PathBuf::from(payload),
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(bytes)),
        mode: 0o600,
    };
    let manifest = DurableStateManifest {
        manifest_version: MANIFEST_VERSION,
        labby_version: env!("CARGO_PKG_VERSION").into(),
        installation_root: root.clone(),
        entries: vec![
            entry(first.clone(), "payload/one", b"replacement"),
            entry(blocker.join("child"), "payload/two", b"unreachable"),
        ],
    };
    write_private(
        &bundle.join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let paths = InstallationPaths::from_root(root).unwrap();
    assert!(restore_bundle_locked(&paths, &bundle).is_err());
    assert_eq!(fs::read(&first).unwrap(), b"prior");
    assert_eq!(fs::metadata(first).unwrap().mode() & 0o777, 0o600);
}

#[test]
fn only_bundles_of_the_same_major_that_are_not_newer_are_compatible() {
    for (producer, current, compatible) in [
        ("3.0.0-dev.3", "3.0.0-dev.3", true),
        ("3.0.0-dev.2", "3.0.0-dev.10", true),
        ("3.0.0-dev.3", "3.0.0", true),
        ("3.0.0", "3.1.0-dev.1", true),
        ("3.0.0-dev.3", "3.0.0-dev.1", false),
        ("3.0.0", "3.0.0-dev.1", false),
        ("3.0.1-dev.1", "3.0.0", false),
        ("2.11.0", "3.0.0", false),
        ("3.0.0-other", "3.0.0", false),
    ] {
        assert_eq!(
            ensure_compatible(producer, current).is_ok(),
            compatible,
            "{producer} on {current}"
        );
    }
}

#[cfg(unix)]
#[test]
fn caches_that_labby_recreates_are_left_out_of_export_and_kept_by_restore() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    let account = root.join("agent-host/codex/0b0c");
    let checkout = root.join("skill-sources/team/checkouts/abc");
    private_dir(&account.join("tmp/arg0-linux")).unwrap();
    private_dir(&checkout).unwrap();
    write_private(&account.join("auth.json"), b"login").unwrap();
    symlink("/bin/true", account.join("tmp/arg0-linux/applypatch")).unwrap();
    write_private(&checkout.join("AGENTS.md"), b"skill").unwrap();
    symlink("AGENTS.md", checkout.join("CLAUDE.md")).unwrap();
    let plugins = account.join(".tmp/plugins");
    private_dir(&plugins).unwrap();
    write_private(&plugins.join("README.md"), b"plugins").unwrap();
    symlink("README.md", plugins.join("AGENTS.md")).unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let bundle = temp.path().join("bundle");
    private_dir(&bundle.join("payload")).unwrap();

    let manifest = export_locked(&paths, &bundle).unwrap();
    let sources: Vec<_> = manifest.entries.iter().map(|entry| &entry.source).collect();
    assert_eq!(sources, [&account.join("auth.json")]);

    fs::write(account.join("auth.json"), b"newer login").unwrap();
    restore_bundle_locked(&paths, &bundle).unwrap();
    assert_eq!(fs::read(account.join("auth.json")).unwrap(), b"login");
    assert!(checkout.join("CLAUDE.md").is_file());
    assert!(account.join("tmp/arg0-linux/applypatch").is_file());
    assert!(plugins.join("AGENTS.md").is_file());

    // A link anywhere else in an account's home is still refused.
    symlink("/etc/passwd", account.join("link")).unwrap();
    let mut files = Vec::new();
    let error = collect_files(&root, &root, &mut files).unwrap_err();
    assert!(error.to_string().contains("symlink"), "{error}");
}
