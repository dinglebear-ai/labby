#[cfg(target_os = "linux")]
use super::*;

/// The store follows `LABBY_HOME`, so it opens, writes, and reads back below
/// a shared root.
#[cfg(target_os = "linux")]
#[test]
fn store_works_below_a_shared_root() {
    let home = tempfile::tempdir_in("/var/tmp").unwrap();
    let store = ArtifactStore::new(home.path().join("artifacts")).unwrap();
    let source = tempdir().unwrap();
    let file = source.path().join("prompt.md");
    std::fs::write(&file, "text").unwrap();
    let record = store
        .import_local(ArtifactImportRequest::new("prompt", "test", "home"), &file)
        .unwrap();
    assert_eq!(store.get(&record.descriptor.id).unwrap(), record);
    assert!(matches!(
        ArtifactStore::new("/etc/labby-test/artifacts"),
        Err(ArtifactError::UnsafePath("store_root"))
    ));
    assert!(!Path::new("/etc/labby-test").exists());
}
