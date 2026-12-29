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
        backup_manifest_sha256: None,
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

#[test]
fn quarantined_readiness_is_exact_private_evidence_not_public_admission() {
    fn observation() -> Observation {
        Observation {
            version: 1,
            id: "fixture".into(),
            phase: "quarantined".into(),
            active_work: "zero".into(),
            baseline_known: Some(true),
            bridge_excluded: Some(true),
            external_local_clear: Some(true),
            accounted_sources: Vec::new(),
            unaccounted_sources: Vec::new(),
            http_requests: Some(0),
            upgraded_connections: Some(0),
            pid: 42,
            binary_sha256: Some("a".repeat(64)),
            application_ready: Some(true),
            recovery_precondition: Some(true),
            storage_precondition: Some(true),
            reason: None,
            handoff_ready: Some(false),
            candidate_sha256: Some("a".repeat(64)),
        }
    }
    let digest = "a".repeat(64);
    assert!(quarantined_readiness_proof(&observation(), 42, &digest));
    assert!(!quarantined_readiness_proof(&observation(), 43, &digest));
    assert!(!quarantined_readiness_proof(
        &observation(),
        42,
        &"b".repeat(64)
    ));
    let mut report = observation();
    report.phase = "open".into();
    assert!(!quarantined_readiness_proof(&report, 42, &digest));
    report = observation();
    report.recovery_precondition = None;
    assert!(!quarantined_readiness_proof(&report, 42, &digest));
    report = observation();
    report.storage_precondition = None;
    assert!(!quarantined_readiness_proof(&report, 42, &digest));
    report = observation();
    report.bridge_excluded = None;
    assert!(!quarantined_readiness_proof(&report, 42, &digest));
    report = observation();
    report.external_local_clear = None;
    assert!(!quarantined_readiness_proof(&report, 42, &digest));
    report = observation();
    report.external_local_clear = Some(false);
    assert!(!quarantined_readiness_proof(&report, 42, &digest));
    report = observation();
    report.application_ready = None;
    assert!(!quarantined_readiness_proof(&report, 42, &digest));
    report = observation();
    report.active_work = "unknown".into();
    assert!(!quarantined_readiness_proof(&report, 42, &digest));
    report = observation();
    report.upgraded_connections = Some(1);
    assert!(!quarantined_readiness_proof(&report, 42, &digest));
}

#[test]
fn state_helpers_carry_only_the_external_recovery_key_path() {
    let root = Path::new("/fixture/install");
    let key = Path::new("/fixture/private.key");
    let command = service_user_command(root, key);
    let command = command.as_std();
    assert_eq!(command.get_program(), RUNUSER);
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["-u", "labby", "--", SYSTEM_BINARY]
    );
    let envs: BTreeMap<_, _> = command.get_envs().collect();
    assert_eq!(
        envs.get(std::ffi::OsStr::new("LABBY_HOME"))
            .copied()
            .flatten(),
        Some(root.as_os_str())
    );
    assert_eq!(
        envs.get(std::ffi::OsStr::new(crate::durable_state::RECOVERY_KEY_ENV))
            .copied()
            .flatten(),
        Some(key.as_os_str())
    );
    assert_eq!(envs.len(), 7);
}
