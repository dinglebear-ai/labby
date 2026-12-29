use super::*;
use crate::installation::InstallationLifecycleLock;
use std::{
    fs,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn fixture() -> (
    tempfile::TempDir,
    InstallationPaths,
    InstallationLifecycleLock,
    String,
) {
    let dir = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(dir.path().join("installation")).unwrap();
    let lifecycle = InstallationLifecycleLock::acquire_daemon(&paths).unwrap();
    bridge_lock::prepare(&paths).unwrap();
    let installation = identity::installation_id(&paths).unwrap();
    (dir, paths, lifecycle, installation)
}

#[test]
#[ignore = "owned fixture child retains local manager admission until process exit"]
fn independent_cli_child() {
    let paths = InstallationPaths::resolve().unwrap();
    ensure_owner(&paths).unwrap();
    // The real process-static owner must survive returning from the
    // constructor, even when its command future is no longer alive.
    ensure_owner(&paths).unwrap();
    fs::write(paths.root().join("fixture-cli-ready"), b"ready").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !paths.root().join("fixture-cli-exit").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct ChildOwner(Child);
impl Drop for ChildOwner {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            drop(self.0.kill());
            drop(self.0.wait());
        }
    }
}

#[test]
fn actual_cli_lifetime_excludes_transition_and_exit_retains_unsettled_history() {
    let (_dir, paths, lifecycle, installation) = fixture();
    let image = "a".repeat(64);
    let generation = super::super::generation::GenerationOwner::begin(
        &lifecycle,
        &installation,
        true,
        Some(image),
        None,
    )
    .unwrap();
    assert!(generation.baseline_known());
    assert!(generation.external_local_clear());
    let mut child = ChildOwner(
        Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("LABBY_HOME", paths.root())
            .args([
                "--exact",
                "update_drain::external_local::tests::independent_cli_child",
                "--ignored",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !paths.root().join("fixture-cli-ready").exists() {
        assert!(child.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let uid = nix::unistd::Uid::effective();
    assert!(bridge_lock::TransitionLease::acquire(paths.root(), uid).is_err());
    assert!(bridge_lock::RecoveryLease::acquire(&paths).is_err());
    // A simultaneous ordinary local manager is still admitted.
    let concurrent = LocalOwner::acquire(&paths).unwrap();
    assert!(!generation.external_local_clear());
    assert_eq!(
        read(paths.root(), &installation)
            .unwrap()
            .unwrap()
            .pending
            .len(),
        2
    );
    drop(concurrent);
    fs::write(paths.root().join("fixture-cli-exit"), b"exit").unwrap();
    assert!(child.0.wait().unwrap().success());
    let transition = bridge_lock::TransitionLease::acquire(paths.root(), uid).unwrap();
    assert!(LocalOwner::acquire(&paths).is_err());
    assert!(!generation.external_local_clear());
    // Process exit removes the live lock, not the durable outcome record.
    assert_eq!(
        read(paths.root(), &installation)
            .unwrap()
            .unwrap()
            .pending
            .len(),
        2
    );
    let recovery = bridge_lock::RecoveryLease::acquire(&paths).unwrap();
    drop(recovery);
    drop(transition);
    assert!(LocalOwner::acquire(&paths).is_ok());
}

#[test]
fn receipt_saturation_stays_unknown_and_never_rejects_new_local_owner() {
    let (_dir, paths, _lifecycle, installation) = fixture();
    initialize(&paths, &installation, true).unwrap();
    for index in 0..MAX_PENDING + 2 {
        bridge_lock::with_local_cli_journal(&paths, || {
            let mut record = read(paths.root(), &installation)?.unwrap();
            record.register(format!("fixture-{index}"))?;
            write(&paths, &record)
        })
        .unwrap();
    }
    let record = read(paths.root(), &installation).unwrap().unwrap();
    assert!(record.unresolved);
    assert_eq!(record.pending.len(), 2);
    assert!(!record.clean());
    assert!(!initialize(&paths, &installation, true).unwrap());
}

#[test]
fn missing_existing_history_and_wrong_installation_cannot_be_qualified() {
    let (_dir, paths, _lifecycle, installation) = fixture();
    assert!(!clean(paths.root(), &installation));
    assert!(!initialize(&paths, &installation, false).unwrap());
    assert!(!clean(paths.root(), &installation));
    assert!(read(paths.root(), "other-installation").is_err());
    assert!(initialize(&paths, "other-installation", true).is_err());
}

#[test]
fn exact_terminal_receipt_never_clears_another_owner_or_reopens_admission() {
    let (_dir, paths, _lifecycle, installation) = fixture();
    assert!(initialize(&paths, &installation, true).unwrap());
    let mut first = LocalOwner::acquire(&paths).unwrap();
    let mut second = LocalOwner::acquire(&paths).unwrap();
    let second_id = second.id.clone().unwrap();
    first.settle(&paths).unwrap();
    assert!(!clean(paths.root(), &installation));
    assert_eq!(
        read(paths.root(), &installation).unwrap().unwrap().pending,
        vec![second_id]
    );
    assert!(first.settle(&paths).is_err());
    second.settle(&paths).unwrap();
    assert!(clean(paths.root(), &installation));
    // Both actual local owners remain live until their process exits.
    assert!(
        bridge_lock::TransitionLease::acquire(paths.root(), nix::unistd::Uid::effective()).is_err()
    );
    first.register(&paths).unwrap();
    assert!(!clean(paths.root(), &installation));
    first.settle(&paths).unwrap();
    drop(first);
    drop(second);
    assert!(
        bridge_lock::TransitionLease::acquire(paths.root(), nix::unistd::Uid::effective()).is_ok()
    );
}

#[test]
fn settling_new_owner_preserves_missing_legacy_history() {
    let (_dir, paths, _lifecycle, installation) = fixture();
    let mut owner = LocalOwner::acquire(&paths).unwrap();
    owner.settle(&paths).unwrap();
    let record = read(paths.root(), &installation).unwrap().unwrap();
    assert!(record.pending.is_empty());
    assert!(record.unresolved);
    assert!(!record.clean());
}

#[test]
fn second_builder_refuses_first_managers_terminal_receipt() {
    let (_dir, paths, _lifecycle, installation) = fixture();
    assert!(initialize(&paths, &installation, true).unwrap());
    let mut owner = LocalOwner::acquire(&paths).unwrap();
    owner.register(&paths).unwrap();
    assert!(owner.settle(&paths).is_err());
    assert!(!clean(paths.root(), &installation));
    assert_eq!(
        read(paths.root(), &installation)
            .unwrap()
            .unwrap()
            .pending
            .len(),
        1
    );
}

#[test]
fn malformed_external_receipts_do_not_prevent_ordinary_unknown_generation() {
    let (_dir, paths, lifecycle, installation) = fixture();
    secure_file::replace_journal(&paths.root().join(RECORD_FILE), b"invalid").unwrap();
    let generation = super::super::generation::GenerationOwner::begin(
        &lifecycle,
        &installation,
        true,
        Some("a".repeat(64)),
        None,
    )
    .unwrap();
    assert!(!generation.baseline_known());
    assert!(!generation.external_local_clear());
    assert_eq!(
        secure_file::read_private(&paths.root().join(RECORD_FILE)).unwrap(),
        b"invalid"
    );
}
