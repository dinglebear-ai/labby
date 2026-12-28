use std::{
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use super::*;

#[test]
#[ignore = "separate process holds fixture bridge locks until released"]
fn owned_bridge_child() {
    let paths = InstallationPaths::resolve().unwrap();
    let _lease = BridgeLease::acquire(&paths).unwrap();
    fs::write(paths.root().join("fixture-ready"), b"ready").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !paths.root().join("fixture-release").exists() {
        assert!(Instant::now() < deadline, "bridge fixture deadline");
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
fn independent_bridge_blocks_transition_and_recovery_without_nested_deadlock() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let paths = InstallationPaths::from_root(directory.path()).unwrap();
    prepare(&paths).unwrap();
    let mut child = ChildOwner(
        Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("LABBY_HOME", paths.root())
            .args([
                "--exact",
                "installation::bridge_lock::tests::owned_bridge_child",
                "--ignored",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !paths.root().join("fixture-ready").exists() {
        assert!(child.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let uid = nix::unistd::Uid::effective();
    assert!(TransitionLease::acquire(paths.root(), uid).is_err());
    assert!(!transition_excluded(paths.root()));
    assert!(RecoveryLease::acquire(&paths).is_err());
    // A second ordinary bridge can coexist with the first.
    drop(BridgeLease::acquire(&paths).unwrap());
    fs::write(paths.root().join("fixture-release"), b"release").unwrap();
    assert!(child.0.wait().unwrap().success());
    let transition = TransitionLease::acquire(paths.root(), uid).unwrap();
    assert!(transition_excluded(paths.root()));
    assert!(BridgeLease::acquire(&paths).is_err());
    // The offline child uses the distinct store lock while controller owns
    // the admission lock. No inheritance, bypass, or nested reacquire.
    let recovery = RecoveryLease::acquire(&paths).unwrap();
    drop(recovery);
    drop(transition);
    assert!(!transition_excluded(paths.root()));
    assert!(BridgeLease::acquire(&paths).is_ok());

    // Missing service-owned proof never creates a file as controller root.
    fs::remove_file(paths.root().join(STORE_FILE)).unwrap();
    assert!(TransitionLease::acquire(paths.root(), uid).is_err());
    assert!(!paths.root().join(STORE_FILE).exists());
}
