use super::*;

struct Installation {
    _temp: tempfile::TempDir,
    paths: InstallationPaths,
    folder: PathBuf,
    key: PathBuf,
}

fn installation() -> Installation {
    let temp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    let root = base.join("installation");
    private_dir(&root).unwrap();
    super::super::write_private(&root.join("config.toml"), b"config_version = 1\n").unwrap();
    let paths = InstallationPaths::from_root(&root).unwrap();
    let folder = base.join("backups");
    prepare_folder(&paths, &folder).unwrap();
    let key = make_key(&paths).unwrap();
    Installation {
        _temp: temp,
        paths,
        folder,
        key,
    }
}

#[test]
fn a_request_becomes_a_backup_that_checks_out() {
    let at = installation();
    ask(&at.paths).unwrap();
    let lock = InstallationLifecycleLock::acquire_daemon(&at.paths).unwrap();
    let outcome = make_requested(&lock, Some(&at.folder), Some(&at.key)).unwrap();
    assert_eq!(outcome.problem, None);
    let name = outcome.name.clone().unwrap();
    assert_eq!(request(&at.paths), None);
    assert_eq!(last(&at.paths), Some(outcome));

    let stored = stored(&at.folder).unwrap();
    assert_eq!(stored.len(), 1);
    assert!(stored[0].complete);
    assert_eq!(stored[0].name, name);
    // Checked while the gateway still holds the installation.
    let manifest = check(&at.paths, &at.folder, &name, &at.key).unwrap();
    assert!(
        manifest
            .entries
            .iter()
            .all(|entry| !entry.source.ends_with(REQUEST)),
        "restoring must not ask for another backup"
    );
}

#[test]
fn nothing_happens_without_a_request() {
    let at = installation();
    let lock = InstallationLifecycleLock::acquire_daemon(&at.paths).unwrap();
    assert_eq!(make_requested(&lock, Some(&at.folder), Some(&at.key)), None);
    assert!(stored(&at.folder).unwrap().is_empty());
}

#[test]
fn a_failed_backup_is_recorded_and_not_tried_again() {
    let at = installation();
    ask(&at.paths).unwrap();
    let lock = InstallationLifecycleLock::acquire_daemon(&at.paths).unwrap();
    let outcome = make_requested(&lock, None, Some(&at.key)).unwrap();
    assert!(outcome.problem.unwrap().contains("folder"));
    assert_eq!(make_requested(&lock, None, Some(&at.key)), None);
    assert_eq!(last(&at.paths).unwrap().name, None);
}

#[test]
fn a_changed_file_fails_the_check() {
    let at = installation();
    ask(&at.paths).unwrap();
    let lock = InstallationLifecycleLock::acquire_daemon(&at.paths).unwrap();
    let name = make_requested(&lock, Some(&at.folder), Some(&at.key))
        .unwrap()
        .name
        .unwrap();
    let payload = at.folder.join(&name).join("payload");
    let file = fs::read_dir(payload).unwrap().next().unwrap().unwrap();
    fs::write(file.path(), b"something else").unwrap();
    assert!(check(&at.paths, &at.folder, &name, &at.key).is_err());
}

#[test]
fn a_backup_is_named_by_its_folder_alone() {
    let at = installation();
    for name in ["../installation", "/etc", ".", "..", ""] {
        assert!(
            check(&at.paths, &at.folder, name, &at.key).is_err(),
            "{name}"
        );
    }
}

#[test]
fn an_unfinished_bundle_is_listed_as_incomplete() {
    let at = installation();
    private_dir(&at.folder.join("labby-2026-01-01-000000")).unwrap();
    private_dir(&at.folder.join("holiday-pictures")).unwrap();
    let stored = stored(&at.folder).unwrap();
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].complete);
}

#[test]
fn an_existing_key_is_kept() {
    let at = installation();
    let before = fs::read(&at.key).unwrap();
    assert!(before.len() >= 32);
    assert_eq!(make_key(&at.paths).unwrap(), at.key);
    assert_eq!(fs::read(&at.key).unwrap(), before);
}

#[test]
fn a_request_can_be_withdrawn() {
    let at = installation();
    let first = ask(&at.paths).unwrap();
    assert_eq!(
        ask(&at.paths).unwrap(),
        first,
        "asking twice is one request"
    );
    assert!(cancel(&at.paths).unwrap());
    assert!(!cancel(&at.paths).unwrap());
}

#[test]
fn a_folder_served_after_the_request_is_not_written() {
    let at = installation();
    ask(&at.paths).unwrap();
    fs::write(
        at.paths.config_toml(),
        format!("[web]\nassets_dir = '{}'\n", at.folder.display()),
    )
    .unwrap();
    let lock = InstallationLifecycleLock::acquire_daemon(&at.paths).unwrap();
    let outcome = make_requested(&lock, Some(&at.folder), Some(&at.key)).unwrap();
    assert!(outcome.problem.unwrap().contains("browsers"));
    assert!(stored(&at.folder).unwrap().is_empty());
}
