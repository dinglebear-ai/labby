use super::*;

fn fixture() -> (
    tempfile::TempDir,
    InstallationPaths,
    InstallationLifecycleLock,
    String,
) {
    let temp = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(temp.path().join("installation")).unwrap();
    let lifecycle = InstallationLifecycleLock::acquire_daemon(&paths).unwrap();
    let identity = crate::installation::identity::installation_id(&paths).unwrap();
    (temp, paths, lifecycle, identity)
}

#[test]
fn only_fresh_or_exact_settled_predecessor_qualifies() {
    let (_temp, paths, lifecycle, identity) = fixture();
    let old = "a".repeat(64);
    let next = "b".repeat(64);
    let mut owner =
        GenerationOwner::begin(&lifecycle, &identity, true, Some(old.clone()), None).unwrap();
    assert!(owner.baseline_known());
    owner.fence("transaction", &next, &old).unwrap();
    #[cfg(target_os = "linux")]
    assert!(
        verify_stopped_generation(
            paths.root(),
            nix::unistd::Uid::effective(),
            "transaction",
            &old,
            &next
        )
        .is_err()
    );
    owner.settle("transaction", &next).unwrap();
    #[cfg(target_os = "linux")]
    assert!(
        verify_stopped_generation(
            paths.root(),
            nix::unistd::Uid::effective(),
            "transaction",
            &old,
            &next
        )
        .is_ok()
    );
    let candidate = GenerationOwner::begin(
        &lifecycle,
        &identity,
        false,
        Some(next.clone()),
        Some(CandidateGeneration {
            transaction: "transaction",
            image: &next,
        }),
    )
    .unwrap();
    assert!(candidate.baseline_known());
    // A crash/unclean restart never reuses the prior clean receipt.
    let restarted = GenerationOwner::begin(&lifecycle, &identity, false, Some(next), None).unwrap();
    assert!(!restarted.baseline_known());
}

#[test]
fn legacy_fenced_crash_and_wrong_transaction_are_unknown() {
    let (_temp, _paths, lifecycle, identity) = fixture();
    let old = "a".repeat(64);
    let next = "b".repeat(64);
    let legacy =
        GenerationOwner::begin(&lifecycle, &identity, false, Some(old.clone()), None).unwrap();
    assert!(!legacy.baseline_known());
    assert!(GenerationOwner::begin(&lifecycle, &identity, true, Some(old.clone()), None).is_ok());
    let restarted = GenerationOwner::begin(&lifecycle, &identity, true, Some(old), None).unwrap();
    assert!(!restarted.baseline_known());

    let (_temp, _paths, lifecycle, identity) = fixture();
    let old = "a".repeat(64);
    let mut owner =
        GenerationOwner::begin(&lifecycle, &identity, true, Some(old.clone()), None).unwrap();
    owner.fence("transaction", &next, &old).unwrap();
    let crash = GenerationOwner::begin(
        &lifecycle,
        &identity,
        false,
        Some(next.clone()),
        Some(CandidateGeneration {
            transaction: "transaction",
            image: &next,
        }),
    )
    .unwrap();
    assert!(!crash.baseline_known());

    let (_temp, _paths, lifecycle, identity) = fixture();
    let mut owner =
        GenerationOwner::begin(&lifecycle, &identity, true, Some(old.clone()), None).unwrap();
    owner.fence("transaction", &next, &old).unwrap();
    owner.settle("transaction", &next).unwrap();
    let wrong = GenerationOwner::begin(
        &lifecycle,
        &identity,
        false,
        Some(next.clone()),
        Some(CandidateGeneration {
            transaction: "wrong",
            image: &next,
        }),
    )
    .unwrap();
    assert!(!wrong.baseline_known());
}

#[test]
fn cancel_reopens_durably_and_cannot_settle_old_fence() {
    let (_temp, _paths, lifecycle, identity) = fixture();
    let old = "a".repeat(64);
    let next = "b".repeat(64);
    let mut owner =
        GenerationOwner::begin(&lifecycle, &identity, true, Some(old.clone()), None).unwrap();
    owner.fence("transaction", &next, &old).unwrap();
    owner.reopen().unwrap();
    assert!(owner.settle("transaction", &next).is_err());
    let reopened = GenerationOwner::begin(
        &lifecycle,
        &identity,
        false,
        Some(next.clone()),
        Some(CandidateGeneration {
            transaction: "transaction",
            image: &next,
        }),
    )
    .unwrap();
    assert!(!reopened.baseline_known());
}

#[test]
fn qualified_ordinary_maintenance_restart_preserves_only_same_image_baseline() {
    let (_temp, paths, lifecycle, identity) = fixture();
    let image = "a".repeat(64);
    let mut owner =
        GenerationOwner::begin(&lifecycle, &identity, true, Some(image.clone()), None).unwrap();
    owner
        .maintenance_fence("maintenance-fixture", &image)
        .unwrap();
    owner.settle("maintenance-fixture", &image).unwrap();
    #[cfg(target_os = "linux")]
    assert!(
        verify_stopped_generation(
            paths.root(),
            nix::unistd::Uid::effective(),
            "maintenance-fixture",
            &image,
            &image
        )
        .is_err()
    );
    let mut restarted =
        GenerationOwner::begin(&lifecycle, &identity, false, Some(image.clone()), None).unwrap();
    assert!(restarted.baseline_known());
    restarted
        .maintenance_fence("maintenance-next", &image)
        .unwrap();
    restarted.settle("maintenance-next", &image).unwrap();
    let different =
        GenerationOwner::begin(&lifecycle, &identity, false, Some("b".repeat(64)), None).unwrap();
    assert!(!different.baseline_known());
}
