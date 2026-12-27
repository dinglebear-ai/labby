use super::*;

#[test]
fn documented_approval_example_migrates_a_store() {
    // ENV.md is where operators copy the approval document from. Its
    // example has to be accepted as written, apart from the checkpoint,
    // which only the operator's own store can supply.
    let docs = include_str!("../../../../../../docs/runtime/ENV.md").replace("\r\n", "\n");
    let section = docs
        .split_once("\n### Access-store migration approval\n")
        .expect("approval section")
        .1
        .split("\n## ")
        .next()
        .unwrap();
    let example = section
        .split_once("```json\n")
        .expect("approval section shows a JSON example")
        .1
        .split_once("```")
        .expect("closed JSON fence")
        .0;
    let documented: MigrationEvidence =
        serde_json::from_str(example).expect("the documented example parses as written");
    assert!(lowercase_sha256(&documented.checkpoint_sha256));

    let mut approval: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(example).unwrap();
    for key in approval.keys() {
        assert!(
            section.contains(&format!("\n| `{key}` | ")),
            "the approval section does not describe `{key}`"
        );
    }

    let directory = super::super::super::test_support::secure_tempdir();
    let database_path = directory.path().join("access.db");
    let checkpoint_path = directory.path().join("access.checkpoint.db");
    let evidence_path = directory.path().join("approval.json");
    snapshot_into(&canonical_v8_store(), &database_path);
    let mut live = Connection::open(&database_path).unwrap();
    live.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    snapshot_into(&live, &checkpoint_path);
    approval["checkpoint_sha256"] = sha256_file(&checkpoint_path).unwrap().into();
    approval["checkpoint_path"] = checkpoint_path.to_string_lossy().into();
    std::fs::write(&evidence_path, serde_json::to_vec(&approval).unwrap()).unwrap();

    migrate_with_evidence(&mut live, &MigrationEvidenceSource::Path(evidence_path)).unwrap();
    super::super::super::integrity::validate(&live).unwrap();
    assert_eq!(
        live.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION
    );

    // The runbook repeats the values an approval is bound to.
    let runbook = include_str!("../../../../../../docs/access-control/MIGRATION.md");
    for bound in [
        format!("`schema_version: {}`", documented.schema_version),
        format!("`target_version: {SCHEMA_VERSION}`"),
        format!("`target_fingerprint: {SCHEMA_FINGERPRINT}`"),
    ] {
        assert!(
            runbook.contains(&bound),
            "the runbook does not name {bound}"
        );
    }
}
