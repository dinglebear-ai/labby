use super::*;

fn installation() -> (tempfile::TempDir, InstallationPaths) {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("labby");
    std::fs::create_dir(&root).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let paths = InstallationPaths::from_root(&root).unwrap();
    (temp, paths)
}

#[test]
fn the_list_says_what_is_missing_until_a_folder_is_chosen() {
    let (_temp, paths) = installation();
    let place = Place::default();
    let before = list(&paths, &place).unwrap();
    assert!(!before.ready);
    assert!(before.missing.unwrap().contains("folder"));
    assert!(request(&paths, &place).is_err());

    let prepared = prepare(&paths, &place, None).unwrap();
    assert!(prepared.folder.ends_with("labby-backups"));
    let place = Place {
        folder: Some(prepared.folder),
        key: prepared.new_key,
    };
    assert!(list(&paths, &place).unwrap().ready);
    assert!(request(&paths, &place).unwrap().requested_at.is_some());
    assert_eq!(cancel(&paths, &place).unwrap().requested_at, None);
}

#[test]
fn preparing_again_keeps_the_key() {
    let (_temp, paths) = installation();
    let first = prepare(&paths, &Place::default(), None).unwrap();
    let place = Place {
        folder: Some(first.folder),
        key: first.new_key,
    };
    assert_eq!(prepare(&paths, &place, None).unwrap().new_key, None);
}

#[test]
fn a_folder_that_would_lose_or_show_the_backups_is_refused() {
    let (_temp, paths) = installation();
    let inside = paths.root().join("backups").display().to_string();
    assert!(prepare(&paths, &Place::default(), Some(&inside)).is_err());
    assert!(prepare(&paths, &Place::default(), Some("backups")).is_err());

    let served = paths.root().parent().unwrap().join("console");
    std::fs::create_dir(&served).unwrap();
    std::fs::write(
        paths.config_toml(),
        format!("[web]\nassets_dir = \"{}\"\n", served.display()),
    )
    .unwrap();
    let (ok, says) = try_folder_in(&paths, &served.join("backups"));
    assert!(!ok);
    assert!(says.contains("browsers"), "{says}");
}

#[test]
fn a_backup_that_is_not_listed_cannot_be_checked() {
    let (_temp, paths) = installation();
    let prepared = prepare(&paths, &Place::default(), None).unwrap();
    let place = Place {
        folder: Some(prepared.folder),
        key: prepared.new_key,
    };
    let error = check(&paths, &place, "../labby").unwrap_err();
    assert_eq!(error.kind(), "not_found");
}

#[test]
fn restore_commands_name_the_bundle_as_one_word() {
    let steps = restore_steps(&StoredBackup {
        name: "it's one".to_owned(),
        path: PathBuf::from("/backups/it's one"),
        made_at: None,
        version: None,
        files: 1,
        bytes: 1,
        complete: true,
    });
    assert_eq!(
        steps[2].command.as_deref(),
        Some(r"labby state restore --bundle '/backups/it'\''s one'")
    );
}
