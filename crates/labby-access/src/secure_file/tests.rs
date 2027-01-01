use super::*;

#[cfg(unix)]
#[test]
fn concurrent_reader_never_observes_partial_publication() {
    let directory = tempfile::tempdir().unwrap();
    create_private_dir(directory.path()).unwrap();
    let path = directory.path().join("identity");
    let (partial, observed) = std::sync::mpsc::channel();
    let (resume, proceed) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let path = &path;
        let writer = scope.spawn(move || {
            publish_new_with_writer(path, b"complete identity", |file| {
                file.write_all(b"complete ")?;
                partial.send(()).unwrap();
                proceed
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                file.write_all(b"identity")?;
                file.sync_all()
            })
        });
        observed
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(
            read_private(path).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        resume.send(()).unwrap();
        writer.join().unwrap().unwrap();
    });
    assert_eq!(read_private(&path).unwrap(), b"complete identity");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn publication_write_failure_and_lost_race_clean_temporary_files() {
    let directory = tempfile::tempdir().unwrap();
    create_private_dir(directory.path()).unwrap();
    let path = directory.path().join("identity");
    let failure = publish_new_with_writer(&path, b"complete", |file| {
        file.write_all(b"partial")?;
        Err(io::Error::other("injected sync failure"))
    });
    assert!(failure.is_err());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    publish_new(&path, b"winner").unwrap();
    assert_eq!(
        publish_new(&path, b"loser").unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(read_private(&path).unwrap(), b"winner");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn oversized_artifacts_are_refused_before_publication_and_during_read() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("secret");
    let oversized = vec![0; MAX_ARTIFACT_BYTES + 1];
    assert!(publish_new(&path, &oversized).is_err());
    assert!(!path.exists());
    let expected = publish_new(&path, b"valid").unwrap();
    fs::write(&path, &oversized).unwrap();
    assert!(read_private(&path).is_err());
    assert!(read_verified(&expected).is_err());
    assert!(delete_exact(&expected).is_err());
    assert!(path.exists());
}

#[cfg(unix)]
#[test]
fn fifo_is_refused_without_waiting_for_a_writer() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fifo");
    nix::unistd::mkfifo(
        &path,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    assert!(read_private(&path).is_err());
}

#[cfg(windows)]
#[test]
fn windows_failed_temporary_write_closes_handle_before_cleanup() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("secret");
    let result = write_private_temporary(&path, b"sensitive", |_| {
        Err(io::Error::other("injected synchronization failure"))
    });
    assert!(result.is_err());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn publication_never_overwrites() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("secret");
    publish_new(&path, b"first").unwrap();
    assert_eq!(
        publish_new(&path, b"second").unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(path).unwrap(), b"first");
}

#[cfg(unix)]
#[test]
fn unix_publication_records_restrictive_exact_identity() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("secret");
    let identity = publish_new(&path, b"secret").unwrap();
    assert_eq!(identity.mode, 0o600);
    assert_eq!(identity.links, 1);
    verify_identity(&identity).unwrap();
    fs::write(&path, b"changed").unwrap();
    assert!(verify_identity(&identity).is_err());
}

#[cfg(unix)]
#[test]
fn unix_delete_unlinks_only_the_recorded_inode() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("secret");
    let identity = publish_new(&path, b"secret").unwrap();
    delete_exact(&identity).unwrap();
    assert!(!path.exists());

    let identity = publish_new(&path, b"first").unwrap();
    fs::remove_file(&path).unwrap();
    publish_new(&path, b"replacement").unwrap();
    assert!(delete_exact(&identity).is_err());
    assert_eq!(fs::read(path).unwrap(), b"replacement");
}

#[cfg(unix)]
#[test]
fn unix_delete_refuses_a_replaced_parent_directory() {
    let base = tempfile::tempdir().unwrap();
    let parent = base.path().join("artifacts");
    create_private_dir(&parent).unwrap();
    let path = parent.join("secret");
    let identity = publish_new(&path, b"secret").unwrap();

    fs::rename(&parent, base.path().join("original-artifacts")).unwrap();
    create_private_dir(&parent).unwrap();
    let replacement = parent.join("secret");
    publish_new(&replacement, b"replacement").unwrap();

    assert!(delete_exact(&identity).is_err());
    assert_eq!(fs::read(replacement).unwrap(), b"replacement");
}

#[cfg(windows)]
#[test]
fn windows_publication_and_exact_deletion_preserve_replacements() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("secret");
    let original = publish_new(&path, b"secret").unwrap();
    assert_eq!(original.links, 1);
    assert_ne!(original.file_id, [0; 16]);
    verify_identity(&original).unwrap();
    delete_exact(&original).unwrap();
    assert!(!path.exists());

    let original = publish_new(&path, b"first").unwrap();
    fs::rename(&path, directory.path().join("retained-first")).unwrap();
    publish_new(&path, b"first").unwrap();
    assert!(delete_exact(&original).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"first");
}

#[cfg(windows)]
#[test]
fn windows_verification_refuses_changed_parent_hardlinks_and_content() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("original");
    create_private_dir(&parent).unwrap();
    let path = parent.join("secret");
    let original = publish_new(&path, b"secret").unwrap();
    fs::rename(&parent, directory.path().join("retained-parent")).unwrap();
    create_private_dir(&parent).unwrap();
    publish_new(&path, b"secret").unwrap();
    assert!(delete_exact(&original).is_err());

    let expected = publish_new(&parent.join("linked"), b"private").unwrap();
    fs::hard_link(&expected.path, parent.join("alias")).unwrap();
    assert!(verify_identity(&expected).is_err());
    assert!(delete_exact(&expected).is_err());
    assert_eq!(fs::read(&expected.path).unwrap(), b"private");

    let expected = publish_new(&parent.join("changed"), b"before").unwrap();
    fs::write(&expected.path, b"after").unwrap();
    assert!(delete_exact(&expected).is_err());
    assert_eq!(fs::read(&expected.path).unwrap(), b"after");
}

#[cfg(windows)]
#[test]
fn windows_journal_replacement_remains_private_and_verifiable() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("journal");
    replace_journal(&path, b"first").unwrap();
    replace_journal(&path, b"second").unwrap();
    assert_eq!(read_private(&path).unwrap(), b"second");
}

#[cfg(windows)]
#[test]
fn windows_publication_refuses_junctions_and_alternate_data_streams() {
    let directory = tempfile::tempdir().unwrap();
    let real = directory.path().join("real");
    create_private_dir(&real).unwrap();
    let junction = directory.path().join("junction");
    let status = std::process::Command::new("cmd.exe")
        .args(["/c", "mklink", "/J"])
        .arg(&junction)
        .arg(&real)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(publish_new(&junction.join("secret"), b"secret").is_err());
    assert!(!real.join("secret").exists());
    assert!(publish_new(&real.join("base:stream"), b"secret").is_err());
}

#[cfg(windows)]
#[test]
fn windows_existing_inherited_acl_is_refused_without_rewriting() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("untrusted");
    fs::write(&path, b"unchanged").unwrap();
    assert!(read_private(&path).is_err());
    assert!(replace_journal(&path, b"replacement").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"unchanged");
}

#[cfg(windows)]
#[test]
fn windows_foreign_writable_parent_is_refused_without_rewriting() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("foreign-write");
    create_private_dir(&parent).unwrap();
    let sentinel = parent.join("sentinel");
    fs::write(&sentinel, b"unchanged").unwrap();
    let icacls = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/icacls.exe");
    assert!(
        std::process::Command::new(&icacls)
            .arg(&parent)
            .args(["/grant", "*S-1-1-0:(F)"])
            .status()
            .unwrap()
            .success()
    );
    let before = std::process::Command::new(&icacls)
        .arg(&parent)
        .output()
        .unwrap();
    assert!(before.status.success());
    assert!(create_private_dir(&parent).is_err());
    assert!(publish_new(&parent.join("secret"), b"secret").is_err());
    let after = std::process::Command::new(&icacls)
        .arg(&parent)
        .output()
        .unwrap();
    assert!(after.status.success());
    assert_eq!(before.stdout, after.stdout);
    assert_eq!(fs::read(sentinel).unwrap(), b"unchanged");
    assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
}

#[cfg(windows)]
#[test]
fn windows_pinned_parent_cannot_be_renamed_until_guard_is_released() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("parent");
    create_private_dir(&parent).unwrap();
    let guard = labby_winjob::fs::AncestorGuard::for_file(&parent.join("secret")).unwrap();
    guard.verify_parent_acl().unwrap();
    let moved = directory.path().join("moved");
    assert!(fs::rename(&parent, &moved).is_err());
    drop(guard);
    fs::rename(&parent, moved).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_legacy_identity_without_file_ids_cannot_authorize_deletion() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("secret");
    let expected = publish_new(&path, b"retained").unwrap();
    let mut legacy = serde_json::to_value(&expected).unwrap();
    for field in [
        "volume",
        "file_id",
        "parent_volume",
        "parent_file_id",
        "links",
    ] {
        legacy.as_object_mut().unwrap().remove(field);
    }
    let legacy = serde_json::from_value(legacy).unwrap();
    assert!(delete_exact(&legacy).is_err());
    assert_eq!(fs::read(path).unwrap(), b"retained");
}
