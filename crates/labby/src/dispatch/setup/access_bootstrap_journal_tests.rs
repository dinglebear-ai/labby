//! Journals of finished prepares stay on disk; they must not hide a live one.

use super::*;

/// An installation with `states.len()` prepares. The proof of each is its ID.
fn prepares(temp: &tempfile::TempDir, states: &[PrepareJournalState]) -> InstallationPaths {
    let paths = InstallationPaths::from_root(temp.path().join("home")).unwrap();
    let outputs = temp.path().join("outputs");
    create_private_dir(&outputs).unwrap();
    let template = tests::crashed_allocating_prepare(&paths, &outputs.join("proof.json"));
    fs::remove_dir_all(paths.root().join(JOURNAL_DIR)).unwrap();
    create_private_dir(&paths.root().join(JOURNAL_DIR)).unwrap();
    for (index, state) in states.iter().enumerate() {
        let mut journal = template.clone();
        journal.prepare_id = format!("prepare-{index}");
        journal.proof_digest_hex = digest_hex(journal.prepare_id.as_bytes());
        journal.state = *state;
        write_journal(&paths, &journal).unwrap();
    }
    paths
}

/// Which files a folder lists first differs, so every one is asked for.
#[test]
fn every_prepare_is_found_among_more_than_the_active_limit() {
    let temp = tempfile::tempdir().unwrap();
    let count = 2 * MAX_ACTIVE_PREPARES;
    let paths = prepares(&temp, &vec![PrepareJournalState::Consumed; count]);
    let _home = crate::dispatch::helpers::TestLabHomeGuard::set(paths.root().to_path_buf());
    for index in 0..count {
        let id = format!("prepare-{index}");
        let found = authenticate_daemon_prepare(&id, None, Some(&id));
        assert_eq!(found.expect("a valid proof").prepare_id, id);
    }
}

#[test]
fn finished_prepares_do_not_hide_active_ones_from_the_limit() {
    let temp = tempfile::tempdir().unwrap();
    let mut states = vec![PrepareJournalState::Cleaned; 2 * MAX_ACTIVE_PREPARES];
    let paths = prepares(&temp, &states);
    let directory = paths.root().join(JOURNAL_DIR);
    enforce_active_bound(&directory).expect("finished prepares do not count");

    let temp = tempfile::tempdir().unwrap();
    states.extend(vec![PrepareJournalState::ProofActive; MAX_ACTIVE_PREPARES]);
    let paths = prepares(&temp, &states);
    enforce_active_bound(&paths.root().join(JOURNAL_DIR)).expect_err("the limit is reached");
}
