use super::*;
use crate::installation::identity::INSTALLATION_ID_FILE;

fn root() -> (
    tempfile::TempDir,
    InstallationPaths,
    InstallationLifecycleLock,
) {
    let temp = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(temp.path().join("home")).unwrap();
    let lifecycle = InstallationLifecycleLock::acquire_daemon(&paths).unwrap();
    publish_new(&paths.root().join(INSTALLATION_ID_FILE), b"fixture-install").unwrap();
    (temp, paths, lifecycle)
}

fn journal(paths: &InstallationPaths, output: &Path, state: PrepareJournalState) -> PrepareJournal {
    let directory = paths.root().join(JOURNAL_DIR);
    create_private_dir(&directory).unwrap();
    let manifest = normalize_manifest(
        "fixture-install",
        "credential-1",
        "idem-1",
        AccessBootstrapPrepare {
            proof_file: output.to_path_buf(),
            credential_file: output.with_extension("credential"),
            organization_name: "Example".into(),
            project_name: "Project".into(),
            subject: "operator".into(),
            loadout_id: "loadout-1".into(),
            route_id: "route-1".into(),
            resource: "https://example.test/mcp".into(),
            scopes: vec!["lab:read".into()],
            ttl_seconds: 600,
        },
    )
    .unwrap();
    let digest = digest_hex(&serde_json::to_vec(&manifest).unwrap());
    let proof_file = publish_new(output, b"synthetic-output").unwrap();
    PrepareJournal {
        version: 1,
        prepare_id: "prepare-1".into(),
        installation_id: "fixture-install".into(),
        proof_id: "proof-1".into(),
        proof_digest_hex: digest_hex(b"synthetic-output"),
        credential_id: "credential-1".into(),
        credential_digest_hex: digest_hex(b"synthetic-credential"),
        manifest,
        manifest_digest_hex: digest.clone(),
        request_digest_hex: digest,
        idempotency_digest_hex: digest_hex(b"idem-1"),
        state,
        created_at: 1,
        expires_at: 600,
        proof_path: output.to_path_buf(),
        credential_path: output.with_extension("credential"),
        proof_file: Some(proof_file),
        credential_file: None,
    }
}

#[test]
fn candidate_accepts_missing_or_terminal_journals_without_reacquiring_lifecycle() {
    let (temp, paths, lifecycle) = root();
    assert!(!paths.root().join(JOURNAL_DIR).exists());
    check_candidate_prepare_journals(&lifecycle).unwrap();
    let mut record = journal(
        &paths,
        &temp.path().join("output"),
        PrepareJournalState::Consumed,
    );
    write_journal(&paths, &record).unwrap();
    check_candidate_prepare_journals(&lifecycle).unwrap();
    record.state = PrepareJournalState::Cleaned;
    write_journal(&paths, &record).unwrap();
    check_candidate_prepare_journals(&lifecycle).unwrap();
    assert_eq!(fs::read(record.proof_path).unwrap(), b"synthetic-output");
    assert!(!paths.access_db().exists());
}

#[test]
fn candidate_refuses_nonterminal_journal_without_mutating_output_or_store() {
    let (temp, paths, lifecycle) = root();
    let output = temp.path().join("output");
    let mut record = journal(&paths, &output, PrepareJournalState::Allocating);
    let path = paths.root().join(JOURNAL_DIR).join("prepare-1.json");
    for state in [
        PrepareJournalState::Allocating,
        PrepareJournalState::FilesPublished,
        PrepareJournalState::ProofActive,
        PrepareJournalState::Revoked,
        PrepareJournalState::ManualFileCleanupRequired,
    ] {
        record.state = state;
        write_journal(&paths, &record).unwrap();
        let before = fs::read(&path).unwrap();
        assert!(check_candidate_prepare_journals(&lifecycle).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read(&output).unwrap(), b"synthetic-output");
        assert!(!paths.access_db().exists());
    }
}

#[test]
fn candidate_refuses_incomplete_unverified_or_oversized_inventory() {
    let (temp, paths, lifecycle) = root();
    let mut record = journal(
        &paths,
        &temp.path().join("output"),
        PrepareJournalState::Cleaned,
    );
    let directory = paths.root().join(JOURNAL_DIR);
    record.installation_id = "other-install".into();
    write_journal(&paths, &record).unwrap();
    assert!(check_candidate_prepare_journals(&lifecycle).is_err());
    record.installation_id = "fixture-install".into();
    record.version = 2;
    write_journal(&paths, &record).unwrap();
    assert!(check_candidate_prepare_journals(&lifecycle).is_err());
    record.version = 1;
    write_journal(&paths, &record).unwrap();
    let unexpected = directory.join("unexpected.tmp");
    publish_new(&unexpected, b"unknown").unwrap();
    assert!(check_candidate_prepare_journals(&lifecycle).is_err());
    fs::remove_file(unexpected).unwrap();
    // More than the complete inventory budget must never pass merely
    // because the leading entries happen to be terminal.
    for index in 0..MAX_CANDIDATE_PREPARE_ENTRIES {
        record.prepare_id = format!("terminal-{index}");
        write_journal(&paths, &record).unwrap();
    }
    assert!(check_candidate_prepare_journals(&lifecycle).is_err());
}
