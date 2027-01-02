use super::*;

#[test]
fn credential_literal_dollar_roundtrips_through_restore_and_draft_decoder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    for value in [
        r"prefix${LABBY_TEST_LITERAL_SECRET_UNSET_91B09}slash\$suffix",
        r"$",
        r"\$",
        r"\\$",
        r#"quote\"$suffix"#,
        "first\n${LABBY_TEST_LITERAL_SECRET_UNSET_91B09}\nlast",
    ] {
        restore_key(&path, "TOKEN", Some(value)).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        let (_, loaded) = dotenvy::from_read_iter(raw.as_bytes())
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(loaded, value);
        assert_eq!(strip_quotes(&quote_value(value)), value);
    }
}

#[test]
fn multiline_credential_restore_preserves_unrelated_assignment_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    let unrelated = "# operator comment\r\nNOTE=\"first\r\nTOKEN=keep-this-value\r\nlast\"\r\n";
    let raw = format!("{unrelated}TOKEN=abc\n");
    fs::write(&path, &raw).unwrap();
    assert_eq!(restore_key(&path, "TOKEN", Some("abc")).unwrap().written, 0);
    assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    restore_key(&path, "TOKEN", Some("replacement")).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{unrelated}TOKEN=replacement\n")
    );
    remove_key(&path, "TOKEN").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), unrelated);
}

#[test]
fn multiline_credential_restore_removes_complete_target_assignments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    let raw =
        "# top\nexport TOKEN=\"old\nOTHER=inside-token\nlast\"\nTOKEN=duplicate\nKEEP=unchanged";
    fs::write(&path, raw).unwrap();
    restore_key(&path, "TOKEN", Some("new")).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# top\nTOKEN=new\nKEEP=unchanged"
    );
    remove_key(&path, "TOKEN").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "# top\nKEEP=unchanged");
}

#[test]
fn multiline_credential_restore_rejects_unclosed_values_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    let raw = "NOTE=\"first\nTOKEN=continuation\n";
    fs::write(&path, raw).unwrap();
    assert!(restore_key(&path, "TOKEN", Some("new")).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    assert!(fs::read_dir(dir.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".env.bak.")
    }));
}

fn write_initial(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    path
}

#[test]
fn merge_preserves_multiline_values_and_exported_assignments() {
    let directory = labby_access::test_support::secure_tempdir();
    let path = directory.path().join(".env");
    let note = "NOTE=\"first\nTOKEN=embedded\nlast\"\n";
    fs::write(&path, format!("{note}export TOKEN=old\nTOKEN=duplicate\n")).unwrap();
    let request = MergeRequest {
        entries: vec![EnvEntry::new("TOKEN", "new")],
        force: true,
        ..Default::default()
    };
    assert_eq!(merge(&path, request.clone()).unwrap().written, 1);
    let raw = fs::read_to_string(&path).unwrap();
    assert!(
        raw.starts_with(note),
        "unrelated multiline bytes changed: {raw:?}"
    );
    let values: Vec<_> = dotenvy::from_read_iter(raw.as_bytes())
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        values,
        vec![
            ("NOTE".into(), "first\nTOKEN=embedded\nlast".into()),
            ("TOKEN".into(), "new".into())
        ]
    );
    assert_eq!(merge(&path, request).unwrap().written, 0);
    assert_eq!(fs::read_to_string(path).unwrap(), raw);
}

#[test]
fn merge_name_resolution_uses_explicit_platform_case_semantics() {
    let values = HashMap::from([("Token".into(), "old".into())]);
    assert_eq!(
        find_env_value(&values, "TOKEN", true).map(String::as_str),
        Some("old")
    );
    assert_eq!(find_env_value(&values, "TOKEN", false), None);
    let entries = [
        EnvEntry::new("Token", "first"),
        EnvEntry::new("TOKEN", "last").force(),
    ];
    let windows = collapse_request_entries(&entries, true);
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].value, "last");
    assert!(windows[0].force);
    assert_eq!(collapse_request_entries(&entries, false).len(), 2);
}

#[cfg(windows)]
#[test]
fn merge_and_preview_use_windows_environment_name_equivalence() {
    let directory = labby_access::test_support::secure_tempdir();
    let path = directory.path().join(".env");
    fs::write(&path, "Token=old\n").unwrap();
    let mut request = MergeRequest {
        entries: vec![EnvEntry::new("TOKEN", "new")],
        ..Default::default()
    };
    assert!(matches!(
        preview(&path, &request).unwrap().changes[0].status,
        PreviewStatus::Conflict
    ));
    assert_eq!(merge(&path, request.clone()).unwrap().written, 0);
    assert_eq!(fs::read_to_string(&path).unwrap(), "Token=old\n");
    request.force = true;
    assert_eq!(merge(&path, request).unwrap().written, 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), "TOKEN=new\n");

    fs::write(&path, "").unwrap();
    let request = MergeRequest {
        entries: vec![
            EnvEntry::new("Token", "first"),
            EnvEntry::new("TOKEN", "last"),
        ],
        ..Default::default()
    };
    assert_eq!(preview(&path, &request).unwrap().written, 1);
    assert_eq!(merge(&path, request).unwrap().written, 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), "Token=last\n");
}

#[cfg(windows)]
#[test]
fn merged_env_and_backup_support_protected_current_user_reads() {
    let directory = labby_access::test_support::secure_tempdir();
    let path = directory.path().join(".env");
    let assert_private_contents = |file_path: &Path, expected: &[u8]| {
        let parents = labby_winjob::fs::AncestorGuard::for_file(file_path).unwrap();
        parents.verify_parent_acl().expect("merged env parent ACL");
        let file = labby_winjob::fs::open_read(file_path, false).unwrap();
        labby_winjob::fs::verify_private_acl(&file).expect("merged env file owner and ACL");
        drop(file);
        drop(parents);
        let bytes = crate::installation::secure_file::read_private(file_path).unwrap();
        assert_eq!(bytes, expected);
    };

    let initial = merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("LABBY_LOG", "first")],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(initial.written, 1);
    assert!(initial.skipped.is_empty());
    assert!(initial.backup_path.is_none());
    assert_private_contents(&path, b"LABBY_LOG=first\n");

    let skipped = merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("LABBY_LOG", "second")],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(skipped.written, 0);
    assert_eq!(skipped.skipped, vec![conflict_warning("LABBY_LOG")]);
    assert!(skipped.backup_path.is_none());
    assert_private_contents(&path, b"LABBY_LOG=first\n");

    let overwritten = merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("LABBY_LOG", "second")],
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(overwritten.written, 1);
    assert!(overwritten.skipped.is_empty());
    let backup = overwritten
        .backup_path
        .expect("forced merge creates backup");
    assert_private_contents(&path, b"LABBY_LOG=second\n");
    assert_private_contents(&backup, b"LABBY_LOG=first\n");
}

#[test]
fn remove_key_preserves_comments_exports_and_unrelated_current_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    let raw = "# operator note\nexport\tTOKEN=one\nTOKEN=two\nexport=literal-key\nTOKEN_SUFFIX=keep\nOTHER=\"new writer\"\n";
    fs::write(&path, raw).unwrap();
    let outcome = remove_key(&path, "TOKEN").unwrap();
    assert_eq!(outcome.written, 1);
    assert_eq!(
        fs::read_to_string(outcome.backup_path.unwrap()).unwrap(),
        raw
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# operator note\nexport=literal-key\nTOKEN_SUFFIX=keep\nOTHER=\"new writer\"\n"
    );
    assert_eq!(remove_key(&path, "TOKEN").unwrap().written, 0);
}

#[test]
fn idempotent_no_change_skips_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_initial(dir.path(), ".env", "FOO=bar\n");
    let outcome = merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("FOO", "bar")],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(outcome.written, 0);
    assert!(outcome.backup_path.is_none());
}

#[test]
fn appends_new_key_with_blank_separator() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_initial(dir.path(), ".env", "FOO=bar\n");
    merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("BAR", "baz")],
            ..Default::default()
        },
    )
    .unwrap();
    let after = fs::read_to_string(&path).unwrap();
    assert!(after.contains("FOO=bar"));
    assert!(after.contains("BAR=baz"));
    // FOO must precede BAR (order preservation + append semantics).
    assert!(after.find("FOO=").unwrap() < after.find("BAR=").unwrap());
}

#[test]
fn preserves_comments_and_blank_lines() {
    let dir = tempfile::tempdir().unwrap();
    let initial = "# top comment\n\nFOO=1\n# inline\nBAR=2\n";
    let path = write_initial(dir.path(), ".env", initial);
    merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("FOO", "1.5")],
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    let after = fs::read_to_string(&path).unwrap();
    assert!(after.contains("# top comment"));
    assert!(after.contains("# inline"));
    assert!(after.contains("FOO=1.5"));
    assert!(after.contains("BAR=2"));
    // Blank line preserved between comment and FOO.
    assert!(after.contains("# top comment\n\nFOO="));
}

#[test]
fn skip_and_warn_on_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_initial(dir.path(), ".env", "FOO=bar\n");
    let outcome = merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("FOO", "baz")],
            force: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(outcome.written, 0);
    assert_eq!(outcome.skipped.len(), 1);
    assert!(!outcome.skipped[0].contains("bar"));
    assert!(fs::read_to_string(&path).unwrap().contains("FOO=bar"));
}

#[test]
fn preview_classifies_without_writing_or_leaking_existing_value() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_initial(dir.path(), ".env", "FOO=secret\nBAR=same\n");
    let outcome = preview(
        &path,
        &MergeRequest {
            entries: vec![
                EnvEntry::new("FOO", "new-secret"),
                EnvEntry::new("BAR", "same"),
                EnvEntry::new("BAZ", "new"),
            ],
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(outcome.written, 1);
    assert_eq!(outcome.skipped.len(), 1);
    assert!(!outcome.skipped[0].contains("secret"));
    assert!(fs::read_to_string(&path).unwrap().contains("FOO=secret"));
}

#[test]
fn force_overwrite_replaces_value() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_initial(dir.path(), ".env", "FOO=bar\n");
    let outcome = merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("FOO", "baz")],
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(outcome.written, 1);
    assert!(outcome.backup_path.is_some());
    assert!(fs::read_to_string(&path).unwrap().contains("FOO=baz"));
}

#[cfg(unix)]
#[test]
fn merge_uses_private_persistent_lock() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let path = write_initial(dir.path(), ".env", "FOO=bar\n");
    merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("BAR", "baz")],
            ..Default::default()
        },
    )
    .unwrap();
    let lock_path = PathBuf::from(format!("{}.lock", path.display()));
    assert_eq!(
        fs::metadata(lock_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn entry_force_overwrites_only_selected_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_initial(dir.path(), ".env", "SERVER=old\nAUTH=oauth\n");
    let outcome = merge(
        &path,
        MergeRequest {
            entries: vec![
                EnvEntry::new("SERVER", "new").force(),
                EnvEntry::new("AUTH", "bearer"),
            ],
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(outcome.written, 1);
    assert_eq!(outcome.skipped.len(), 1);
    let after = fs::read_to_string(path).unwrap();
    assert!(after.contains("SERVER=new"));
    assert!(after.contains("AUTH=oauth"));
}

#[test]
fn merge_waits_for_path_lock_before_reading() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_initial(dir.path(), ".env", "FOO=initial\n");
    let lock_path = PathBuf::from(format!("{}.lock", path.display()));
    let lock_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .unwrap();
    lock_file.lock().unwrap();

    let merge_path = path.clone();
    let handle = std::thread::spawn(move || {
        merge(
            &merge_path,
            MergeRequest {
                entries: vec![EnvEntry::new("BAR", "added")],
                ..Default::default()
            },
        )
        .unwrap();
    });
    std::thread::sleep(std::time::Duration::from_millis(25));
    assert!(!handle.is_finished());
    fs::write(&path, "FOO=updated\n").unwrap();
    fs::File::unlock(&lock_file).unwrap();
    handle.join().unwrap();

    let after = fs::read_to_string(path).unwrap();
    assert!(after.contains("FOO=updated"));
    assert!(after.contains("BAR=added"));
}

#[test]
fn quotes_values_with_whitespace_and_metachars() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    merge(
        &path,
        MergeRequest {
            entries: vec![
                EnvEntry::new("WITH_SPACES", "hello world"),
                EnvEntry::new("WITH_HASH", "abc#def"),
                EnvEntry::new("PLAIN", "alphanum"),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let after = fs::read_to_string(&path).unwrap();
    assert!(after.contains(r#"WITH_SPACES="hello world""#));
    assert!(after.contains(r#"WITH_HASH="abc#def""#));
    assert!(after.contains("PLAIN=alphanum"));
}

#[test]
fn mtime_skew_returns_write_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_initial(dir.path(), ".env", "FOO=bar\n");
    let stale = SystemTime::UNIX_EPOCH;
    let err = merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("FOO", "baz")],
            force: true,
            expected_mtime: Some(stale),
        },
    )
    .unwrap_err();
    assert_eq!(err.kind(), "merge_write_conflict");
    match err {
        MergeError::WriteConflict { reason, .. } => {
            assert!(matches!(reason, WriteConflictReason::MtimeSkew));
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn deleted_snapshotted_target_returns_write_conflict_without_recreating_env() {
    for force in [false, true] {
        let dir = labby_access::test_support::secure_tempdir();
        let path = dir.path().join(".env");
        crate::installation::secure_file::publish_new(&path, b"FOO=before\n")
            .expect("publish private original env");
        let expected = snapshot_mtime(&path).expect("snapshot the existing target");
        fs::remove_file(&path).expect("delete target after its snapshot");

        let error = merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", "after")],
                force,
                expected_mtime: Some(expected),
            },
        )
        .expect_err("a deleted snapshot target cannot be recreated by a stale merge");
        assert_eq!(error.kind(), "merge_write_conflict");
        assert!(matches!(
            error,
            MergeError::WriteConflict {
                reason: WriteConflictReason::MtimeSkew,
                ..
            }
        ));
        assert!(!path.exists(), "force={force}: stale merge recreated env");
        assert!(
            fs::read_dir(dir.path())
                .unwrap()
                .all(|entry| entry.unwrap().file_name() == ".env.lock"),
            "force={force}: rejected merge created a backup or temporary artifact"
        );
    }
}

#[test]
fn merge_without_expected_mtime_recreates_deleted_target() {
    let dir = labby_access::test_support::secure_tempdir();
    let path = dir.path().join(".env");
    crate::installation::secure_file::publish_new(&path, b"FOO=before\n")
        .expect("publish private original env");
    fs::remove_file(&path).expect("delete the original env");

    let outcome = merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("FOO", "after")],
            expected_mtime: None,
            ..Default::default()
        },
    )
    .expect("an unconditional merge may recreate a deleted target");
    assert_eq!(outcome.written, 1);
    assert!(outcome.backup_path.is_none());
    assert_eq!(fs::read(&path).unwrap(), b"FOO=after\n");
}

#[test]
fn backup_pruning_keeps_last_ten() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_initial(dir.path(), ".env", "FOO=0\n");
    for i in 1..=15 {
        // Force a backup each iteration by changing the value.
        merge(
            &path,
            MergeRequest {
                entries: vec![EnvEntry::new("FOO", i.to_string())],
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        // Tweak mtime so each backup has a unique timestamp.
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let backups: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".env.bak."))
        .collect();
    assert_eq!(
        backups.len(),
        BACKUP_RETENTION,
        "expected {BACKUP_RETENTION} backups, got {}",
        backups.len()
    );
}

#[test]
fn dotenv_backup_pruning_applies_byte_budget_and_preserves_newest() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join(".env");
    let oldest = dir.path().join(".env.bak.1");
    let newest = dir.path().join(".env.bak.2");
    fs::write(&oldest, vec![b'a'; 32]).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    fs::write(&newest, vec![b'b'; 32]).unwrap();

    let stats = prune_backups_with_retention(
        dir.path(),
        &target,
        super::super::ConfigBackupRetention {
            max_count: 10,
            max_age: std::time::Duration::MAX,
            max_bytes: 16,
        },
    )
    .unwrap();

    assert_eq!(stats.removed, 1);
    assert!(!oldest.exists());
    assert!(newest.exists(), "newest known-good backup must survive");
}

#[test]
fn merge_reports_committed_with_recovery_metadata_when_backup_pruning_fails() {
    let dir = tempfile::tempdir().unwrap();
    let target = write_initial(dir.path(), ".env", "FOO=before\n");
    for index in 0..=BACKUP_RETENTION {
        let backup = dir.path().join(format!(".env.bak.{index:02}"));
        if index == 0 {
            fs::create_dir(&backup).unwrap();
        } else {
            fs::write(&backup, "backup").unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }

    let error = merge(
        &target,
        MergeRequest {
            entries: vec![EnvEntry::new("FOO", "after")],
            force: true,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(fs::read_to_string(&target).unwrap(), "FOO=after\n");
    match error {
        MergeError::CommittedMaintenanceFailed { backup_path, .. } => {
            assert!(backup_path.is_some(), "recovery backup must be reported");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn parent_directory_sync_failure_is_visible() {
    let missing = tempfile::tempdir().unwrap().path().join("missing-parent");

    assert!(sync_parent_directory(&missing).is_err());
}

#[test]
fn dedupes_within_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    merge(
        &path,
        MergeRequest {
            entries: vec![
                EnvEntry::new("FOO", "first"),
                EnvEntry::new("FOO", "second"),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let after = fs::read_to_string(&path).unwrap();
    assert!(after.contains("FOO=second"));
    assert_eq!(after.matches("FOO=").count(), 1);
}

#[cfg(unix)]
#[test]
fn copy_file_contents_creates_destination_with_secure_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let source = write_initial(dir.path(), "source.env", "SECRET=value\n");
    let dest = dir.path().join("dest.env");

    copy_file_contents(&source, &dest).unwrap();

    let mode = fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "expected 0600, got {mode:o}");
}

#[test]
fn error_kind_strings_are_stable() {
    // Pin the public stable kind strings used in docs/dev/ERRORS.md.
    let cases: &[(&str, MergeError)] = &[
        (
            "merge_write_conflict",
            MergeError::WriteConflict {
                path: PathBuf::from("/x"),
                reason: WriteConflictReason::MtimeSkew,
            },
        ),
        (
            "write_failed",
            MergeError::WriteFailed {
                path: PathBuf::from("/x"),
                reason: WriteFailReason::Other("e".into()),
            },
        ),
    ];
    for (expected, err) in cases {
        assert_eq!(err.kind(), *expected);
    }
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config {
        cases: 64,
        ..proptest::test_runner::Config::default()
    })]

    /// merge(merge(empty, X), X) is identical to merge(empty, X) — no churn.
    #[test]
    fn idempotent_under_repeat_application(
        entries in proptest::collection::vec(
            (
                "[A-Z][A-Z0-9_]{0,15}",
                "[a-zA-Z0-9 _.-]{0,32}",
            ),
            0..8,
        )
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");

        let to_entries = |v: &Vec<(String, String)>| -> Vec<EnvEntry> {
            v.iter().map(|(k, val)| EnvEntry::new(k.clone(), val.clone())).collect()
        };

        merge(&path, MergeRequest {
            entries: to_entries(&entries),
            force: true,
            ..Default::default()
        }).unwrap();

        let snapshot = fs::read_to_string(&path).unwrap_or_default();

        let outcome = merge(&path, MergeRequest {
            entries: to_entries(&entries),
            force: true,
            ..Default::default()
        }).unwrap();

        // Second application must be a no-op.
        assert_eq!(outcome.written, 0);
        assert!(outcome.backup_path.is_none());
        let after = fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(after, snapshot, "file mutated on idempotent reapply");
    }

    /// Comments and blank lines from the original file survive merge.
    #[test]
    fn preserves_comments_property(
        tail in "[a-zA-Z0-9_=.\\- ]{0,40}",
    ) {
        let dir = tempfile::tempdir().unwrap();
        let initial = format!(
            "# top comment\n\nFOO=existing\n# inline {tail}\nBAR=baz\n"
        );
        let path = dir.path().join(".env");
        fs::write(&path, &initial).unwrap();

        merge(&path, MergeRequest {
            entries: vec![EnvEntry::new("NEW_KEY", "value")],
            ..Default::default()
        }).unwrap();

        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("# top comment"));
        assert!(after.contains(&format!("# inline {tail}")));
    }
}

// Inherently unix-only: asserts 0o600 mode bits. Whole-fn gated rather than
// wrapping the body in `#[cfg(unix)] { ... }` (which would compile to an
// empty test that still counts on Windows).
#[cfg(unix)]
#[test]
fn unix_perms_set_to_0600() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    merge(
        &path,
        MergeRequest {
            entries: vec![EnvEntry::new("FOO", "bar")],
            ..Default::default()
        },
    )
    .unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "expected 0600, got {mode:o}");
}
