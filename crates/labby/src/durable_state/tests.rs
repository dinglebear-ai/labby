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

    let files = configured_external_files(&paths, Unreadable::Refuse).unwrap();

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

/// The journal of releases that rewrote it at every step and recorded no
/// digests. An installation can still hold one after an update.
fn write_format_1_journal(
    paths: &InstallationPaths,
    committed: bool,
    target: &Path,
    prior: Option<&PathBuf>,
    staged: Option<&PathBuf>,
    phase: &str,
) {
    let entry = serde_json::json!({
        "target": target, "prior": prior, "staged": staged, "phase": phase,
    });
    let journal = serde_json::json!({ "committed": committed, "entries": [entry] });
    write_private(
        &paths.root().join("restore.journal.json"),
        journal.to_string().as_bytes(),
    )
    .unwrap();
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
    write_format_1_journal(
        &paths,
        false,
        &target,
        Some(&prior),
        Some(&staged),
        "activated",
    );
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
    write_format_1_journal(
        &paths,
        false,
        &target,
        Some(&prior),
        Some(&staged),
        "planned",
    );
    recover_interrupted_restore(&paths).unwrap();
    assert_eq!(fs::read(target).unwrap(), b"original");
}

#[test]
fn journal_recovery_is_safe_at_every_existing_and_new_target_boundary() {
    struct Case {
        name: &'static str,
        committed: bool,
        phase: &'static str,
        target: Option<&'static [u8]>,
        prior: Option<&'static [u8]>,
        staged: bool,
        expected: Option<&'static [u8]>,
    }
    let cases = [
        Case {
            name: "existing-planned",
            committed: false,
            phase: "planned",
            target: Some(b"old"),
            prior: None,
            staged: false,
            expected: Some(b"old"),
        },
        Case {
            name: "existing-renamed-before-phase",
            committed: false,
            phase: "planned",
            target: None,
            prior: Some(b"old"),
            staged: true,
            expected: Some(b"old"),
        },
        Case {
            name: "existing-prior-moved",
            committed: false,
            phase: "prior_moved",
            target: None,
            prior: Some(b"old"),
            staged: true,
            expected: Some(b"old"),
        },
        Case {
            name: "existing-activated",
            committed: false,
            phase: "activated",
            target: Some(b"new"),
            prior: Some(b"old"),
            staged: false,
            expected: Some(b"old"),
        },
        Case {
            name: "new-planned",
            committed: false,
            phase: "planned",
            target: None,
            prior: None,
            staged: true,
            expected: None,
        },
        Case {
            name: "new-planned-then-created-by-someone",
            committed: false,
            phase: "planned",
            target: Some(b"theirs"),
            prior: None,
            staged: true,
            expected: Some(b"theirs"),
        },
        Case {
            name: "new-prior-moved",
            committed: false,
            phase: "prior_moved",
            target: None,
            prior: None,
            staged: true,
            expected: None,
        },
        Case {
            name: "new-activated",
            committed: false,
            phase: "activated",
            target: Some(b"new"),
            prior: None,
            staged: false,
            expected: None,
        },
        Case {
            name: "committed-activated",
            committed: true,
            phase: "activated",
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
        write_format_1_journal(
            &paths,
            case.committed,
            &target,
            // Both paths are recorded before anything exists there.
            (!case.name.starts_with("new-")).then_some(&prior),
            Some(&staged),
            case.phase,
        );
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
    write_format_1_journal(&paths, false, &target, None, Some(&staged), "prior_moved");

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
        &mut |path| {
            if path.to_string_lossy().contains(".labby-rollback-") {
                moved += 1;
                ensure!(moved != 2, "injected failure after moving a second file");
            }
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
    write_format_1_journal(&paths, true, &target, Some(&prior), None, "activated");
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
            &mut |path| {
                ensure!(
                    !path.to_string_lossy().contains(".labby-rollback-"),
                    "injected failure before directory sync"
                );
                Ok(())
            },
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

/// A bundle of `backup` and an installation holding `live`, by relative path.
fn installation_and_bundle(
    temp: &Path,
    backup: &[(&str, &str)],
    live: &[(&str, &str)],
) -> (InstallationPaths, PathBuf) {
    let root = temp.join("installation");
    private_dir(&root).unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let fill = |files: &[(&str, &str)]| {
        for (name, bytes) in files {
            let path = paths.root().join(name);
            private_dir(path.parent().unwrap()).unwrap();
            write_private(&path, bytes.as_bytes()).unwrap();
        }
    };
    fill(backup);
    let bundle = temp.join("bundle");
    private_dir(&bundle.join("payload")).unwrap();
    export_locked(&paths, &bundle).unwrap();
    for (name, _) in backup {
        fs::remove_file(paths.root().join(name)).unwrap();
    }
    fill(live);
    (paths, bundle)
}

/// Every file below `root` with its content.
fn tree(root: &Path) -> std::collections::BTreeMap<String, String> {
    fn walk(root: &Path, path: &Path, out: &mut std::collections::BTreeMap<String, String>) {
        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().display().to_string(),
                    String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned(),
                );
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

const BACKUP: &[(&str, &str)] = &[
    (".env", "TOKEN=backup"),
    ("access.db", "access backup"),
    ("access.db-wal", "wal backup"),
    ("only-in-backup", "backup"),
    ("snippets/a.ts", "a backup"),
];
const LIVE: &[(&str, &str)] = &[
    (".env", "TOKEN=live"),
    ("access.db", "access live"),
    ("access.db-wal", "wal live"),
    ("newer", "newer live"),
    ("snippets/a.ts", "a live"),
    ("snippets/newer.ts", "newer snippet"),
];

/// Run a restore whose process dies at its `at`th step. `None` when the
/// restore has fewer steps and finished.
fn die_at_step(paths: &InstallationPaths, bundle: &Path, at: usize) -> Option<()> {
    let mut step = 0;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        restore_bundle_locked_with_hooks(
            paths,
            bundle,
            &mut |path| fs::remove_file(path),
            &mut |_| {
                step += 1;
                assert_ne!(step, at, "process dies here");
                Ok(())
            },
        )
        .unwrap();
    }));
    outcome.is_err().then_some(())
}

fn committed(paths: &InstallationPaths) -> bool {
    fs::read_to_string(paths.root().join("restore.journal.json"))
        .is_ok_and(|journal| journal.contains("\"committed\":true"))
}

#[test]
fn recovery_keeps_changes_made_after_the_restore_was_interrupted() {
    let mut interrupted = 0;
    for at in 1.. {
        let temp = tempfile::tempdir().unwrap();
        let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
        if die_at_step(&paths, &bundle, at).is_none() {
            break;
        }
        interrupted += 1;
        // The installation is used again before anything settles the restore.
        for (name, _) in BACKUP.iter().chain(LIVE) {
            let path = paths.root().join(name);
            drop(fs::remove_file(&path));
            write_private(&path, b"written since").unwrap();
        }
        let changed = tree(paths.root());
        let outcome = recover_interrupted_restore(&paths);
        let after = tree(paths.root());
        for (name, _) in BACKUP.iter().chain(LIVE) {
            assert_eq!(
                after.get(*name).map(String::as_str),
                Some("written since"),
                "step {at}: {name}"
            );
        }
        if let Err(error) = outcome {
            assert_eq!(after, changed, "step {at}: a refusal changes nothing");
            assert!(format!("{error:#}").contains("changed after"), "{error:#}");
        }
    }
    assert!(interrupted > 4, "{interrupted}");
}

#[test]
fn a_new_write_ahead_log_counts_as_a_change_to_its_restored_database() {
    for at in 1.. {
        let temp = tempfile::tempdir().unwrap();
        let (paths, bundle) = installation_and_bundle(
            temp.path(),
            &[("access.db", "backup")],
            &[("access.db", "live")],
        );
        if die_at_step(&paths, &bundle, at).is_none() {
            assert!(at > 1);
            break;
        }
        let before = tree(paths.root());
        let settled = committed(&paths);
        let wal = paths.root().join("access.db-wal");
        write_private(&wal, b"committed since").unwrap();
        if recover_interrupted_restore(&paths).is_ok() {
            // Fine only while the database itself had not been touched, or
            // once it is there to stay.
            let database = before.get("access.db").map(String::as_str);
            assert!(
                settled || database == Some("live"),
                "step {at}: {database:?}"
            );
        }
        assert_eq!(fs::read(&wal).unwrap(), b"committed since", "step {at}");
    }
}

#[test]
fn an_interrupted_restore_is_undone_when_nothing_else_changed() {
    let restored = BACKUP
        .iter()
        .map(|(name, bytes)| (name.to_string(), bytes.to_string()))
        .collect();
    for at in 1.. {
        let temp = tempfile::tempdir().unwrap();
        let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
        let before = tree(paths.root());
        if die_at_step(&paths, &bundle, at).is_none() {
            assert!(at > 5);
            break;
        }
        let expected = if committed(&paths) {
            &restored
        } else {
            &before
        };
        recover_interrupted_restore(&paths).unwrap();
        assert_eq!(tree(paths.root()), *expected, "step {at}");
    }
}

#[test]
fn a_restore_that_fails_at_any_step_leaves_the_state_from_before_or_after() {
    for at in 1.. {
        let temp = tempfile::tempdir().unwrap();
        let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
        let before = tree(paths.root());
        let mut step = 0;
        let outcome = restore_bundle_locked_with_hooks(
            &paths,
            &bundle,
            &mut |path| fs::remove_file(path),
            &mut |_| {
                step += 1;
                ensure!(step != at, "injected failure");
                Ok(())
            },
        );
        if outcome.is_ok() {
            assert!(at > 5);
            break;
        }
        if committed(&paths) {
            continue; // Only the clean-up is left, covered above.
        }
        assert_eq!(tree(paths.root()), before, "step {at}");
        assert!(!restore_is_unfinished(&paths), "step {at}");
    }
}

#[test]
fn a_recovery_that_is_itself_interrupted_can_be_run_again() {
    for restore_dies_at in [4, 9, 12, 16] {
        for recovery_dies_at in 1.. {
            let temp = tempfile::tempdir().unwrap();
            let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
            let before = tree(paths.root());
            die_at_step(&paths, &bundle, restore_dies_at).unwrap();
            assert!(restore_is_unfinished(&paths));
            let mut step = 0;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                recover_interrupted_restore_with_hook(&paths, &mut |_| {
                    step += 1;
                    assert_ne!(step, recovery_dies_at, "process dies here");
                    Ok(())
                })
                .unwrap();
            }));
            if outcome.is_err() {
                assert!(restore_is_unfinished(&paths));
                recover_interrupted_restore(&paths).unwrap();
            }
            assert_eq!(
                tree(paths.root()),
                before,
                "{restore_dies_at} then {recovery_dies_at}"
            );
            if outcome.is_ok() {
                assert!(recovery_dies_at > 1);
                break;
            }
        }
    }
}

#[test]
fn an_interrupted_restore_of_external_files_is_undone_without_the_live_config() {
    for at in 1.. {
        let temp = tempfile::tempdir().unwrap();
        let external = fs::canonicalize(temp.path()).unwrap().join("ext");
        private_dir(&external).unwrap();
        let (database, key) = (external.join("auth.db"), external.join("auth.pem"));
        write_private(&database, b"auth backup").unwrap();
        write_private(&key, b"key backup").unwrap();
        let config = format!("config_version = 1\n[auth]\nsqlite_path = {database:?}\n");
        let dotenv = format!("LABBY_AUTH_KEY_PATH={}\n", key.display());
        let files = [("config.toml", config.as_str()), (".env", dotenv.as_str())];
        let (paths, bundle) = installation_and_bundle(temp.path(), &files, &files);
        fs::write(&database, b"auth live").unwrap();
        fs::write(&key, b"key live").unwrap();
        write_private(&external.join("auth.db-wal"), b"wal live").unwrap();
        let before = tree(temp.path());
        if die_at_step(&paths, &bundle, at).is_none() {
            assert!(at > 5);
            assert_eq!(fs::read(&database).unwrap(), b"auth backup");
            assert!(!external.join("auth.db-wal").exists());
            break;
        }
        let settled = committed(&paths);
        recover_interrupted_restore(&paths).unwrap();
        assert!(settled || tree(temp.path()) == before, "step {at}");
    }
}

#[test]
fn restore_never_overwrites_a_file_that_appears_while_it_runs() {
    let temp = tempfile::tempdir().unwrap();
    let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
    let target = paths.root().join("only-in-backup");
    let error = restore_bundle_locked_with_hooks(
        &paths,
        &bundle,
        &mut |path| fs::remove_file(path),
        &mut |_| {
            if !target.exists() {
                write_private(&target, b"someone else's")?;
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("appeared"), "{error:#}");
    assert_eq!(fs::read(&target).unwrap(), b"someone else's");
}

#[test]
fn recovery_keeps_changes_made_after_an_older_labbys_restore_was_interrupted() {
    let later = SystemTime::now() + std::time::Duration::from_secs(5);
    for name in ["state", "state-wal"] {
        let temp = tempfile::tempdir().unwrap();
        let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
        private_dir(paths.root()).unwrap();
        let target = paths.root().join("state");
        let prior = paths.root().join(".state.labby-rollback-test");
        write_private(&prior, b"prior").unwrap();
        write_private(&target, b"restored").unwrap();
        let staged = paths.root().join(".state.labby-restore-test");
        write_format_1_journal(
            &paths,
            false,
            &target,
            Some(&prior),
            Some(&staged),
            "activated",
        );
        let changed = paths.root().join(name);
        fs::write(&changed, b"written since").unwrap();
        let file = OpenOptions::new().write(true).open(&changed).unwrap();
        file.set_modified(later).unwrap();
        let error = recover_interrupted_restore(&paths).unwrap_err();
        assert!(format!("{error:#}").contains(name), "{error:#}");
        assert_eq!(fs::read(&changed).unwrap(), b"written since");
        assert_eq!(fs::read(&prior).unwrap(), b"prior");
    }
}

#[test]
fn a_journal_that_is_foreign_or_from_a_newer_labby_is_not_acted_on() {
    let temp = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
    private_dir(paths.root()).unwrap();
    let live = paths.root().join("state");
    write_private(&live, b"live").unwrap();
    let entry = |target: &Path, prior: &Path| serde_json::json!({ "target": target, "prior": prior, "staged": null });
    let outside = temp.path().join("outside");
    let copy = temp.path().join(".outside.labby-rollback-test");
    for (format, entry, message) in [
        (3, entry(&live, &live), "newer Labby"),
        (2, entry(&live, &live), "escaped destination parent"),
        (2, entry(&outside, &copy), "untrusted destination"),
    ] {
        let journal = serde_json::json!({
            "format": format, "committed": false, "entries": [entry],
        });
        let path = paths.root().join("restore.journal.json");
        drop(fs::remove_file(&path));
        write_private(&path, journal.to_string().as_bytes()).unwrap();
        let error = recover_interrupted_restore(&paths).unwrap_err();
        assert!(format!("{error:#}").contains(message), "{error:#}");
        assert!(restore_is_unfinished(&paths));
        assert_eq!(fs::read(&live).unwrap(), b"live");
    }
}

#[test]
fn restore_writes_its_journal_once_before_the_first_change() {
    let temp = tempfile::tempdir().unwrap();
    let (paths, bundle) = installation_and_bundle(temp.path(), BACKUP, LIVE);
    let mut seen = BTreeSet::new();
    restore_bundle_locked_with_hooks(
        &paths,
        &bundle,
        &mut |path| fs::remove_file(path),
        &mut |_| {
            let journal = fs::read_to_string(paths.root().join("restore.journal.json"))?;
            // The one other write records the commit, before the clean-up.
            if !journal.contains("\"committed\":true") {
                seen.insert(journal);
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(seen.len(), 1, "{seen:#?}");
    for (name, _) in BACKUP.iter().chain(LIVE) {
        assert!(seen.first().unwrap().contains(name), "{name}");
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

#[test]
fn restore_replaces_a_damaged_config_and_dotenv() {
    for (name, damaged) in [("config.toml", "[mcp"), (".env", "FOO=\"unterminated")] {
        let temp = tempfile::tempdir().unwrap();
        let (paths, bundle) = installation_and_bundle(
            temp.path(),
            &[("config.toml", "config_version = 1\n"), (".env", "A=b\n")],
            &[("config.toml", "config_version = 1\n"), (".env", "A=b\n")],
        );
        let live = paths.root().join(name);
        fs::write(&live, damaged).unwrap();
        // Export cannot tell which external files belong to the state.
        let refused = temp.path().join("refused");
        private_dir(&refused.join("payload")).unwrap();
        let error = export_locked(&paths, &refused).unwrap_err();
        assert!(format!("{error:#}").contains(name), "{error:#}");

        restore_bundle_locked(&paths, &bundle).unwrap();
        assert_ne!(fs::read_to_string(&live).unwrap(), damaged, "{name}");
    }
}

#[test]
fn a_fresh_host_restores_the_external_files_its_bundle_configures() {
    let temp = tempfile::tempdir().unwrap();
    let external = fs::canonicalize(temp.path()).unwrap().join("ext/labby");
    private_dir(&external).unwrap();
    write_private(&external.join("auth.db"), b"auth").unwrap();
    write_private(&external.join("auth.pem"), b"key").unwrap();
    let config = format!(
        "config_version = 1\n[auth]\nsqlite_path = {:?}\n",
        external.join("auth.db")
    );
    let dotenv = format!(
        "LABBY_AUTH_KEY_PATH={}\n",
        external.join("auth.pem").display()
    );
    let backup = [("config.toml", config.as_str()), (".env", dotenv.as_str())];
    let (paths, bundle) = installation_and_bundle(temp.path(), &backup, &[]);
    fs::remove_dir_all(temp.path().join("ext")).unwrap();

    restore_bundle_locked(&paths, &bundle).unwrap();

    assert_eq!(fs::read(external.join("auth.db")).unwrap(), b"auth");
    assert_eq!(fs::read(external.join("auth.pem")).unwrap(), b"key");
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

#[test]
fn an_unreadable_setting_is_named_without_the_contents_of_its_file() {
    let temp = tempfile::tempdir().unwrap();
    for (name, contents) in [
        (
            ".env",
            "UPSTREAM_TOKEN=\"hidden-value\nLABBY_AUTH_KEY_PATH=/k\n",
        ),
        ("config.toml", "[auth]\nkey_path = [\"hidden-value\"]\n"),
        ("config.toml", "[auth]\nkey_path = \"hidden-value\n"),
    ] {
        let path = temp.path().join(name);
        fs::write(&path, contents).unwrap();
        let read = if name == ".env" {
            AuthFiles::from_dotenv
        } else {
            AuthFiles::from_config
        };
        let error = format!("{:#}", read(&path, Unreadable::Refuse).unwrap_err());
        assert!(error.contains(name), "{error}");
        assert!(!error.contains("hidden-value"), "{error}");
        assert!(read(&path, Unreadable::Ignore).is_ok());
    }
}

#[cfg(unix)]
#[test]
fn logs_are_left_out_of_export_and_kept_by_restore() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root.join("logs")).unwrap();
    write_private(&root.join("notes.json"), b"saved").unwrap();
    write_private(&root.join("logs/lab.2026-12-25.log"), b"before\n").unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let bundle = temp.path().join("bundle");
    private_dir(&bundle.join("payload")).unwrap();

    let manifest = export_locked(&paths, &bundle).unwrap();
    let sources: Vec<_> = manifest.entries.iter().map(|entry| &entry.source).collect();
    assert_eq!(sources, [&root.join("notes.json")]);

    // The restore command logs too, so its own file must not be undone.
    fs::write(root.join("logs/lab.2026-12-25.log"), b"before\nrestoring\n").unwrap();
    restore_bundle_locked(&paths, &bundle).unwrap();
    assert_eq!(
        fs::read(root.join("logs/lab.2026-12-25.log")).unwrap(),
        b"before\nrestoring\n"
    );
}

#[cfg(unix)]
#[test]
fn rolling_control_paths_are_not_durable_data_or_restore_destinations() {
    use std::os::unix::{
        fs::{FileTypeExt as _, PermissionsExt as _},
        net::UnixListener,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installation");
    private_dir(&root).unwrap();
    let socket = root.join("rolling-update.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    drop(listener); // stopped daemon's stale socket
    let marker = root.join("rolling-update-quarantine.json");
    write_private(&marker, b"test quarantine fence").unwrap();
    write_private(&root.join("state.db"), b"before").unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    crate::installation::bridge_lock::prepare(&paths).unwrap();
    let bridge_gate = root.join(crate::installation::bridge_lock::ADMISSION_FILE);
    let bridge_store = root.join(crate::installation::bridge_lock::STORE_FILE);
    let _lock = InstallationLifecycleLock::acquire_offline(&paths).unwrap();
    let bundle = temp.path().join("backup");
    private_dir(&bundle).unwrap();
    private_dir(&bundle.join("payload")).unwrap();
    let mut manifest = export_locked(&paths, &bundle).unwrap();
    assert!(!manifest.entries.iter().any(|entry| entry.source == socket
        || entry.source == marker
        || entry.source == bridge_gate
        || entry.source == bridge_store));
    fs::write(root.join("state.db"), b"after").unwrap();
    restore_bundle_locked(&paths, &bundle).unwrap();
    assert_eq!(fs::read(root.join("state.db")).unwrap(), b"before");
    assert!(
        fs::symlink_metadata(&socket)
            .unwrap()
            .file_type()
            .is_socket()
    );
    assert_eq!(fs::read(&marker).unwrap(), b"test quarantine fence");
    assert!(bridge_gate.is_file() && bridge_store.is_file());
    manifest.entries[0].source = bridge_gate;
    assert!(trusted_restore_destinations(&paths, &manifest, &[]).is_err());

    // Even a manifest entry for a reserved control path must not authorize restore.
    manifest.entries[0].source = marker.clone();
    assert!(trusted_restore_destinations(&paths, &manifest, &[]).is_err());
    // Foreign-root bundles may name configured external files. An allowed
    // external name still must not resolve to a reserved control destination.
    manifest.installation_root = temp.path().join("foreign");
    manifest.entries.truncate(1);
    assert!(trusted_restore_destinations(&paths, &manifest, &[marker]).is_err());
}

#[cfg(all(target_os = "linux", feature = "gateway"))]
#[test]
fn offline_recovery_refuses_active_bridge_even_without_daemon() {
    use crate::installation::bridge_lock::{BridgeLease, TransitionLease};
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::tempdir().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let paths = InstallationPaths::from_root(temp.path()).unwrap();
    let bridge = BridgeLease::acquire(&paths).unwrap();
    assert!(lock_for_recovery(&paths).is_err());
    drop(bridge);
    let transition = TransitionLease::acquire(paths.root(), nix::unistd::Uid::effective()).unwrap();
    // The controller's admission owner does not conflict with the actual
    // lifecycle+store+browser acquisition used by offline export/restore.
    let locks = lock_for_recovery(&paths).unwrap();
    drop(locks);
    drop(transition);
    assert!(BridgeLease::acquire(&paths).is_ok());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn candidate_recovery_requires_exact_authenticated_live_inventory_under_lifecycle() {
    let temp = tempfile::tempdir().unwrap();
    let (paths, bundle) = installation_and_bundle(
        temp.path(),
        &[("config.toml", "# fixture")],
        &[("config.toml", "# fixture")],
    );
    let key = temp.path().join("recovery.key");
    write_private(&key, &[7; 32]).unwrap();
    write_bundle_authentication(&bundle, &[7; 32]).unwrap();
    let reference = CandidateRecoveryReference {
        bundle: fs::canonicalize(&bundle).unwrap(),
        manifest_sha256: digest_file(&bundle.join("manifest.json")).unwrap().1,
        key_path: key,
    };
    let lifecycle = InstallationLifecycleLock::acquire_daemon(&paths).unwrap();
    let proof = std::sync::Arc::new(verify_candidate_recovery(&lifecycle, &reference).unwrap());
    assert_eq!(proof.reference, reference);
    for path in [paths.config_toml(), paths.dotenv()] {
        assert!(
            crate::config::host_write::HostConfigLock::acquire_with_timeout(
                &path,
                std::time::Duration::from_millis(1)
            )
            .is_err()
        );
    }
    let marker = serde_json::from_value(serde_json::json!({
        "version":2,"id":"fixture","expected_sha256":"a".repeat(64),"recovery": &reference
    }))
    .unwrap();
    let gate = crate::update_drain::local::gate(paths.root(), Some(marker));
    let _control = crate::update_drain::local::Control::start(paths.root(), gate.clone())
        .await
        .unwrap();
    assert!(gate.record_candidate_recovery(&proof));
    let status = crate::self_update::rolling::ControlRequest {
        action: "status",
        id: "fixture",
        candidate_sha256: None,
        timeout_ms: None,
    };
    let report = crate::self_update::rolling::control(paths.root(), &status)
        .await
        .unwrap();
    assert_eq!(report.recovery_precondition, Some(true));
    assert_eq!(report.storage_precondition, Some(false));
    assert_eq!(report.application_ready, Some(false));
    let mut storage = proof.start_storage(None).unwrap();
    assert!(storage.observe().await);
    let report = crate::self_update::rolling::control(paths.root(), &status)
        .await
        .unwrap();
    assert_eq!(report.storage_precondition, Some(true));
    assert_eq!(report.application_ready, Some(false));
    drop(storage);
    #[cfg(feature = "gateway")]
    assert!(crate::installation::bridge_lock::BridgeLease::acquire(&paths).is_err());
    assert!(proof.release_owners());
    assert!(!proof.release_owners());
    let report = crate::self_update::rolling::control(paths.root(), &status)
        .await
        .unwrap();
    assert_eq!(report.recovery_precondition, Some(false));
    assert_eq!(report.storage_precondition, Some(false));
    drop(proof);
    let next = std::sync::Arc::new(verify_candidate_recovery(&lifecycle, &reference).unwrap());
    assert!(gate.record_candidate_recovery(&next));
    assert_eq!(
        crate::self_update::rolling::control(paths.root(), &status)
            .await
            .unwrap()
            .recovery_precondition,
        Some(true)
    );
    drop(next);
    for path in [paths.config_toml(), paths.dotenv()] {
        assert!(
            crate::config::host_write::HostConfigLock::acquire_with_timeout(
                &path,
                std::time::Duration::from_millis(1)
            )
            .is_ok()
        );
    }
    let report = crate::self_update::rolling::control(paths.root(), &status)
        .await
        .unwrap();
    assert_eq!(report.recovery_precondition, Some(false));
    assert_eq!(report.storage_precondition, Some(false));
    assert_eq!(report.application_ready, Some(false));
    let mut wrong = reference.clone();
    wrong.manifest_sha256 = "0".repeat(64);
    assert!(verify_candidate_recovery(&lifecycle, &wrong).is_err());
    write_private(&paths.root().join("extra-local-state"), b"extra").unwrap();
    assert!(verify_candidate_recovery(&lifecycle, &reference).is_err());
    fs::remove_file(paths.root().join("extra-local-state")).unwrap();
    fs::write(paths.root().join("config.toml"), b"# changed").unwrap();
    assert!(verify_candidate_recovery(&lifecycle, &reference).is_err());
    fs::write(paths.root().join("config.toml"), b"# fixture").unwrap();
    assert!(verify_candidate_recovery(&lifecycle, &reference).is_ok());
    #[cfg(feature = "gateway")]
    {
        let bridge = crate::installation::bridge_lock::BridgeLease::acquire(&paths).unwrap();
        assert!(verify_candidate_recovery(&lifecycle, &reference).is_err());
        drop(bridge);
    }
    fs::write(&reference.key_path, &[8; 32]).unwrap();
    assert!(verify_candidate_recovery(&lifecycle, &reference).is_err());
}
