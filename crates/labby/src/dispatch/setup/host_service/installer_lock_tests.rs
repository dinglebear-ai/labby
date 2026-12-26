use std::cell::Cell;

use super::*;

const DEAD: i32 = 12345;
const LIVE: i32 = 23456;

fn probe(pid: i32) -> InstallerOwnerProbe {
    if pid == DEAD {
        InstallerOwnerProbe::Dead
    } else {
        InstallerOwnerProbe::Alive
    }
}

fn lock_owned_by(lock: &Path, pid: i32) {
    std::fs::create_dir_all(lock).unwrap();
    std::fs::write(lock.join("pid"), format!("{pid}\n")).unwrap();
}

fn make_old(path: &Path) {
    let then = std::time::SystemTime::now() - ABANDONED_LOCK_AGE - Duration::from_secs(60);
    std::fs::File::open(path)
        .unwrap()
        .set_modified(then)
        .unwrap();
}

#[test]
fn a_lock_that_another_command_just_took_over_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("transaction-lock");
    lock_owned_by(&lock, DEAD);
    let raced = Cell::new(false);
    let error = acquire_installer_transaction_lock_with(&lock, |pid| {
        // Between this command's look at the dead owner and its takeover,
        // another command replaces the lock with its own.
        if !raced.replace(true) {
            std::fs::remove_dir_all(&lock).unwrap();
            lock_owned_by(&lock, LIVE);
        }
        probe(pid)
    })
    .unwrap_err();
    assert_eq!(error.kind(), "host_service_installer_transaction_busy");
    assert_eq!(
        std::fs::read_to_string(lock.join("pid")).unwrap(),
        format!("{LIVE}\n")
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn only_one_command_at_a_time_recovers_a_lock() {
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("transaction-lock");
    lock_owned_by(&lock, DEAD);
    let guard = dir.path().join("transaction-lock.takeover");
    std::fs::create_dir(&guard).unwrap();
    assert!(acquire_installer_transaction_lock_with(&lock, probe).is_err());
    assert!(guard.exists() && lock.exists());

    make_old(&guard);
    let held = acquire_installer_transaction_lock_with(&lock, probe).unwrap();
    assert!(!guard.exists());
    drop(held);
    assert!(!lock.exists());
}

#[test]
fn a_lock_without_an_owner_is_recovered_once_it_is_old() {
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("transaction-lock");
    std::fs::create_dir(&lock).unwrap();
    let error = acquire_installer_transaction_lock_with(&lock, probe).unwrap_err();
    assert!(error.user_message().contains("is starting"));
    make_old(&lock);
    drop(acquire_installer_transaction_lock_with(&lock, probe).unwrap());
    assert!(!lock.exists());
}
