use super::*;

#[test]
fn a_missing_config_needs_no_backup() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("config.toml");
    assert!(write_config_backup(&source).unwrap().is_none());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn old_copies_that_cannot_be_removed_do_not_block_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("config.toml");
    std::fs::write(&source, "a = 1\n").unwrap();
    for index in 0..11 {
        std::fs::create_dir(dir.path().join(format!("config.toml.bak.{index:02}"))).unwrap();
    }
    let backup = write_config_backup(&source).unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(backup).unwrap(), "a = 1\n");
}

#[test]
fn an_unreadable_config_stops_the_edit() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("config.toml");
    std::fs::create_dir(&source).unwrap();
    let error = write_config_backup(&source).unwrap_err();
    assert!(error.to_string().contains("failed to back up"), "{error}");
}
