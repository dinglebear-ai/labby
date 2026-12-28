use super::*;

#[test]
fn readiness_requires_exact_healthy_standalone_process_and_ready_status() {
    let health = br#"{"status":"ok","pid":42,"mode":"gateway-host","capability_profile":"standalone-gateway-v1"}"#;
    assert!(readiness_proof(health, br#"{"status":"ready"}"#, 42).is_ok());
    assert!(readiness_proof(health, br#"{"status":"ready"}"#, 43).is_err());
    assert!(readiness_proof(health, br#"{"status":"degraded"}"#, 42).is_err());
    assert!(readiness_proof(health, br#"{"status":"ready","pending":["access"]}"#, 42).is_err());
    assert!(
        readiness_proof(
            br#"{"status":"ok","pid":42,"mode":"integrated"}"#,
            br#"{"status":"ready"}"#,
            42
        )
        .is_err()
    );
}

#[test]
fn durable_evidence_must_be_complete_and_expected_operation() {
    let verified = br#"{"operation":"verify","committed":false,"entries_verified":2,"manifest_version":1,"undid_interrupted_restore":false,"maintenance_warning":null}"#;
    assert!(state_proof("verify", verified).is_ok());
    assert!(state_proof("restore", verified).is_err());
    let uncommitted = br#"{"operation":"restore","committed":false,"entries_verified":2,"manifest_version":1,"undid_interrupted_restore":false,"maintenance_warning":null}"#;
    assert!(state_proof("restore", uncommitted).is_err());
    let warning = br#"{"operation":"verify","committed":false,"entries_verified":2,"manifest_version":1,"undid_interrupted_restore":false,"maintenance_warning":"uncertain"}"#;
    assert!(state_proof("verify", warning).is_err());
}

#[test]
fn pending_journal_blocks_mutation_until_terminal_and_guard_retired() {
    let temporary = tempfile::tempdir().unwrap();
    let journal = temporary.path().join("journal");
    let guard = temporary.path().join("guard");
    assert!(!pending_journal_at(&journal, &guard));
    fs::DirBuilder::new().mode(0o700).create(&journal).unwrap();
    assert!(pending_journal_at(&journal, &guard));
    let mut record = Journal {
        version: 1,
        id: "fixture".into(),
        phase: Phase::ReleaseIntent,
        old_pid: 42,
        previous_sha256: "a".repeat(64),
        candidate_sha256: "b".repeat(64),
        candidate: journal.join("candidate"),
        backup: journal.join("backup"),
    };
    let path = journal.join("transaction.json");
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(pending_journal_at(&journal, &guard));
    record.phase = Phase::Committed;
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(!pending_journal_at(&journal, &guard));
    fs::write(&guard, "fixture").unwrap();
    assert!(pending_journal_at(&journal, &guard));
    fs::remove_file(&guard).unwrap();
    fs::write(&path, b"invalid").unwrap();
    assert!(pending_journal_at(&journal, &guard));
}

#[test]
fn unprivileged_status_does_not_warn_for_absent_journal_and_private_installer() {
    use std::io::{Error, ErrorKind};
    assert_eq!(
        unprivileged_journal_status(
            Err(Error::from(ErrorKind::NotFound)),
            Err(Error::from(ErrorKind::PermissionDenied))
        ),
        None
    );
    assert_eq!(
        unprivileged_journal_status(Ok(()), Err(Error::from(ErrorKind::PermissionDenied))),
        Some("rolling_update_journal_unverified")
    );
    assert_eq!(
        unprivileged_journal_status(Err(Error::from(ErrorKind::NotFound)), Ok(())),
        Some("rolling_update_recovery_required")
    );
}
