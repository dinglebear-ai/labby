#[cfg(target_os = "linux")]
use super::*;

/// The store follows `LABBY_HOME`, so it opens, writes, and reads back below
/// a shared root that exports refuse.
#[cfg(target_os = "linux")]
#[test]
fn store_works_below_a_shared_root_that_exports_refuse() {
    let home = tempfile::tempdir_in("/var/tmp").unwrap();
    let store = ArtifactStore::new(home.path().join("artifacts")).unwrap();
    let source = tempdir().unwrap();
    let file = source.path().join("prompt.md");
    std::fs::write(&file, "text").unwrap();
    let record = store
        .import_local(ArtifactImportRequest::new("prompt", "test", "home"), &file)
        .unwrap();
    let id = &record.descriptor.id;
    store
        .snapshot_workspace(
            id,
            super::super::super::ArtifactWorkspaceSnapshotRequest::default(),
        )
        .unwrap();
    assert!(matches!(
        store.export_local(
            id,
            None,
            &home.path().join("export"),
            ArtifactExportOptions::default(),
        ),
        Err(ArtifactError::UnsafePath("destination_root"))
    ));
    assert!(matches!(
        ArtifactStore::new("/etc/labby-test/artifacts"),
        Err(ArtifactError::UnsafePath("store_root"))
    ));
    assert!(!Path::new("/etc/labby-test").exists());
}
