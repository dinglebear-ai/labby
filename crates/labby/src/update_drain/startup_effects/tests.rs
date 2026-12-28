use super::*;
use std::sync::Mutex;
#[cfg(unix)]
use std::time::Duration;

#[tokio::test]
async fn ordinary_startup_launches_immediately_and_keeps_order() {
    let gate = DrainGate::unsupported();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut effects = StartupEffects::new(gate);
    for label in [1, 2] {
        let seen = Arc::clone(&seen);
        effects.start_or_hold(move || seen.lock().unwrap().push(label));
    }
    assert_eq!(*seen.lock().unwrap(), [1, 2]);
    effects.start_after_admission().await;
    assert_eq!(*seen.lock().unwrap(), [1, 2]);
}

#[cfg(unix)]
fn quarantine_fixture() -> (
    tempfile::TempDir,
    Arc<DrainGate>,
    Vec<super::super::SourceRegistration>,
    String,
) {
    use super::super::{Quarantine, REQUIRED_SOURCES, local};
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(local::MARKER_NAME);
    let digest = "a".repeat(64);
    let marker = serde_json::json!({
        "version": 1,
        "id": "candidate",
        "expected_sha256": digest,
    });
    std::fs::write(&path, serde_json::to_vec(&marker).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let gate = DrainGate::quarantined(
        Quarantine {
            version: 1,
            id: "candidate".into(),
            expected_sha256: digest.clone(),
        },
        Some(path),
    );
    let owners = REQUIRED_SOURCES
        .iter()
        .map(|source| {
            let owner = gate.register_source(*source).unwrap();
            assert!(owner.mark_accounted());
            owner
        })
        .collect();
    (root, gate, owners, digest)
}

#[cfg(unix)]
#[tokio::test]
async fn quarantined_effects_wait_for_exact_release_and_launch_once() {
    use super::super::{Command, Phase, local};

    let (root, gate, _owners, digest) = quarantine_fixture();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut effects = StartupEffects::new(Arc::clone(&gate));
    for label in [1, 2] {
        let seen = Arc::clone(&seen);
        effects.start_or_hold(move || seen.lock().unwrap().push(label));
    }
    let mut pending = Box::pin(effects.start_after_admission());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut pending)
            .await
            .is_err()
    );
    assert!(seen.lock().unwrap().is_empty());

    let release = |id: &str| {
        gate.observe(
            Command::Release {
                id: id.into(),
                candidate_sha256: digest.clone(),
            },
            Some(digest.clone()),
        )
    };
    // Exact identity/settlement still cannot replace application readiness.
    assert_eq!(release("candidate").phase, Phase::Quarantined);
    assert!(gate.mark_application_ready());
    assert_eq!(release("wrong").phase, Phase::Unsupported);
    assert!(root.path().join(local::MARKER_NAME).exists());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut pending)
            .await
            .is_err()
    );
    assert!(seen.lock().unwrap().is_empty());

    assert_eq!(release("candidate").phase, Phase::Open);
    assert!(!root.path().join(local::MARKER_NAME).exists());
    tokio::time::timeout(Duration::from_secs(1), pending)
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), [1, 2]);
    assert_eq!(release("candidate").phase, Phase::Open);
    assert_eq!(*seen.lock().unwrap(), [1, 2]);
}

#[cfg(unix)]
#[tokio::test]
async fn abandoned_listener_drops_held_effects_without_delayed_launch() {
    use super::super::{Command, Phase};

    let (_root, gate, _owners, digest) = quarantine_fixture();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut effects = StartupEffects::new(Arc::clone(&gate));
    let counter = Arc::clone(&seen);
    effects.start_or_hold(move || counter.lock().unwrap().push(1));
    let mut pending = Box::pin(effects.start_after_admission());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut pending)
            .await
            .is_err()
    );
    drop(pending);
    assert!(gate.mark_application_ready());
    let report = gate.observe(
        Command::Release {
            id: "candidate".into(),
            candidate_sha256: digest.clone(),
        },
        Some(digest),
    );
    assert_eq!(report.phase, Phase::Open);
    tokio::task::yield_now().await;
    assert!(seen.lock().unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_late_registration_cannot_overtake_already_held_effects() {
    use super::super::{Command, Phase};

    let (_root, gate, _owners, digest) = quarantine_fixture();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut effects = StartupEffects::new(Arc::clone(&gate));
    let first = Arc::clone(&seen);
    effects.start_or_hold(move || first.lock().unwrap().push(1));
    assert!(gate.mark_application_ready());
    let report = gate.observe(
        Command::Release {
            id: "candidate".into(),
            candidate_sha256: digest.clone(),
        },
        Some(digest),
    );
    assert_eq!(report.phase, Phase::Open);
    let second = Arc::clone(&seen);
    effects.start_or_hold(move || second.lock().unwrap().push(2));
    assert!(seen.lock().unwrap().is_empty());
    effects.start_after_admission().await;
    assert_eq!(*seen.lock().unwrap(), [1, 2]);
}
