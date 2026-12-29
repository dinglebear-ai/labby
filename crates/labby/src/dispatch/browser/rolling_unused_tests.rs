use super::browser_inventory_absent;

#[test]
fn unused_browser_inventory_requires_all_store_artifacts_absent() {
    let dir = tempfile::tempdir().unwrap();
    let browser = dir.path().join("browser");
    std::fs::create_dir(&browser).unwrap();
    assert!(browser_inventory_absent(dir.path()));
    for name in [
        "browser.db",
        "browser.db-wal",
        "browser.db-shm",
        "browser.db-journal",
    ] {
        let path = browser.join(name);
        std::fs::write(&path, b"fixture").unwrap();
        assert!(!browser_inventory_absent(dir.path()));
        std::fs::remove_file(path).unwrap();
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(browser.join("missing"), browser.join("browser.db")).unwrap();
        assert!(!browser_inventory_absent(dir.path()));
    }
}
