use super::*;

#[tokio::test]
async fn the_installation_volume_is_measured_and_written() {
    let root = tempfile::tempdir().unwrap();
    let findings = findings(root.path().to_path_buf()).await;
    let write = findings
        .iter()
        .find(|finding| finding.check == "disk:installation-root:write")
        .unwrap();
    assert!(matches!(write.severity, Severity::Ok), "{}", write.message);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    let missing = check("logs", &root.path().join("missing"));
    assert!(matches!(missing.last().unwrap().severity, Severity::Fail));
}
