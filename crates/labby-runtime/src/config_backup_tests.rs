use super::*;

fn candidate(path: &str, bytes: u64, modified: SystemTime) -> ConfigBackupCandidate {
    ConfigBackupCandidate {
        path: PathBuf::from(path),
        modified,
        bytes,
    }
}

fn save(target: &Path, contents: &str) -> PathBuf {
    create_config_backup(target, contents.as_bytes(), |_| Ok(())).unwrap()
}

#[test]
fn backup_retention_enforces_age_and_bytes_without_pruning_newest() {
    let now = UNIX_EPOCH + Duration::from_secs(10_000);
    let candidates = vec![
        candidate("old", 100, now - Duration::from_secs(5_000)),
        candidate("large", 900, now - Duration::from_secs(20)),
        candidate("newest", 900, now - Duration::from_secs(10)),
    ];

    let pruned = select_config_backups_to_prune(
        candidates,
        now,
        ConfigBackupRetention {
            max_count: 10,
            max_age: Duration::from_secs(1_000),
            max_bytes: 500,
        },
    );

    assert_eq!(pruned, vec![PathBuf::from("old"), PathBuf::from("large")]);
}

#[test]
fn backup_retention_is_deterministic_for_equal_timestamps() {
    let now = UNIX_EPOCH + Duration::from_secs(10_000);
    let modified = now - Duration::from_secs(10);
    let candidates = vec![
        candidate("c", 1, modified),
        candidate("a", 1, modified),
        candidate("b", 1, modified),
    ];

    let pruned = select_config_backups_to_prune(
        candidates,
        now,
        ConfigBackupRetention {
            max_count: 2,
            max_age: Duration::MAX,
            max_bytes: u64::MAX,
        },
    );

    assert_eq!(pruned, vec![PathBuf::from("a")]);
}

#[test]
fn changed_contents_get_their_own_copy_and_unchanged_contents_reuse_the_newest() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("config.toml");
    let first = save(&target, "a = 1\n");
    assert_eq!(save(&target, "a = 1\n"), first);
    let second = save(&target, "a = 2\n");
    assert_ne!(second, first);
    // Only the newest copy is reused, so the order of states stays readable.
    let third = save(&target, "a = 1\n");
    assert_ne!(third, first);
    assert_eq!(std::fs::read_to_string(first).unwrap(), "a = 1\n");
    assert_eq!(std::fs::read_to_string(second).unwrap(), "a = 2\n");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn a_reused_copy_counts_its_age_from_the_last_edit() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("config.toml");
    let copy = save(&target, "a = 1\n");
    let long_ago = SystemTime::now() - CONFIG_BACKUP_MAX_AGE * 2;
    OpenOptions::new()
        .write(true)
        .open(&copy)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    assert_eq!(save(&target, "a = 1\n"), copy);
    save(&target, "a = 2\n");
    assert_eq!(
        prune_config_backups(&target, CONFIG_BACKUP_RETENTION).unwrap(),
        0
    );
    assert!(copy.exists());
}

#[test]
fn pruning_leaves_files_that_are_not_numbered_copies_of_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("config.toml");
    for name in ["config.toml", "config.toml.bak", ".env.bak.1"] {
        std::fs::write(dir.path().join(name), name).unwrap();
    }
    for index in 0..13 {
        save(&target, &format!("a = {index}\n"));
    }
    assert_eq!(
        prune_config_backups(&target, CONFIG_BACKUP_RETENTION).unwrap(),
        3
    );
    for name in ["config.toml", "config.toml.bak", ".env.bak.1"] {
        assert!(dir.path().join(name).exists(), "{name}");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 13);
}

#[test]
fn a_copy_that_cannot_be_restricted_is_removed_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("config.toml");
    let error =
        create_config_backup(&target, b"secret", |_| Err(Error::other("refused"))).unwrap_err();
    assert!(error.to_string().contains("refused"), "{error}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn a_new_copy_outlives_copies_dated_in_the_future() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("config.toml");
    for index in 0..10 {
        let copy = save(&target, &format!("a = {index}\n"));
        let future = SystemTime::now() + Duration::from_secs(3_600 + index);
        let file = OpenOptions::new().write(true).open(copy).unwrap();
        file.set_modified(future).unwrap();
    }
    let latest = save(&target, "a = 99\n");
    assert_eq!(
        prune_config_backups(&target, CONFIG_BACKUP_RETENTION).unwrap(),
        1
    );
    assert!(latest.exists());
    assert_eq!(save(&target, "a = 99\n"), latest);
}

#[test]
fn a_folder_with_a_matching_name_neither_counts_nor_stops_pruning() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("config.toml");
    let folder = dir.path().join("config.toml.bak.mine");
    std::fs::create_dir(&folder).unwrap();
    for index in 0..12 {
        save(&target, &format!("a = {index}\n"));
    }
    assert_eq!(
        prune_config_backups(&target, CONFIG_BACKUP_RETENTION).unwrap(),
        2
    );
    assert!(folder.exists());
}

#[test]
fn writers_may_save_and_prune_at_the_same_time() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("config.toml");
    std::thread::scope(|scope| {
        for writer in 0..8 {
            let target = &target;
            scope.spawn(move || {
                for step in 0..20 {
                    save(target, &format!("a = \"{writer}.{step}\"\n"));
                    prune_config_backups(target, CONFIG_BACKUP_RETENTION).unwrap();
                }
            });
        }
    });
    prune_config_backups(&target, CONFIG_BACKUP_RETENTION).unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 10);
}

#[cfg(unix)]
#[test]
fn a_link_is_never_written_through() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("config.toml");
    let outside = dir.path().join("outside");
    std::fs::write(&outside, "a = 1\n").unwrap();
    let link = dir.path().join("config.toml.bak.9");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let before = std::fs::metadata(&outside).unwrap().modified().unwrap();
    let copy = save(&target, "a = 1\n");
    assert_ne!(copy, link);
    let after = std::fs::metadata(&outside).unwrap().modified().unwrap();
    assert_eq!(before, after);
    let only_newest = ConfigBackupRetention {
        max_count: 1,
        ..CONFIG_BACKUP_RETENTION
    };
    prune_config_backups(&target, only_newest).unwrap();
    assert!(!link.exists() && copy.exists());
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "a = 1\n");
}

#[cfg(unix)]
#[test]
fn copies_are_private_from_the_start() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    // `restrict` runs before any content is written: the file is already
    // private and still empty then.
    let copy = create_config_backup(&dir.path().join("config.toml"), b"a = 1\n", |path| {
        let created = std::fs::metadata(path)?;
        assert_eq!(created.permissions().mode() & 0o777, 0o600);
        assert_eq!(created.len(), 0);
        Ok(())
    })
    .unwrap();
    assert_eq!(std::fs::read(copy).unwrap(), b"a = 1\n");
}
