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
            #[cfg(unix)]
            recovery: None,
        },
        Some(path),
    );
    gate.allow_synthetic_generation_fixture();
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
    assert!(!effects.can_start_eagerly());
    let second = Arc::clone(&seen);
    effects.start_or_hold(move || second.lock().unwrap().push(2));
    assert!(seen.lock().unwrap().is_empty());
    effects.start_after_admission().await;
    assert_eq!(*seen.lock().unwrap(), [1, 2]);
}

#[cfg(unix)]
#[tokio::test]
async fn owned_worker_cancelled_while_held_never_starts_after_release() {
    use super::super::{Command, Phase};
    use tokio_util::sync::CancellationToken;

    let (_root, gate, _owners, digest) = quarantine_fixture();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let counter = Arc::clone(&seen);
    let cancel = CancellationToken::new();
    let worker_cancel = cancel.clone();
    let worker_gate = Arc::clone(&gate);
    let worker = tokio::spawn(async move {
        worker_gate
            .run_owned_after_startup_admission(&worker_cancel, async move {
                counter.lock().unwrap().push(1);
            })
            .await;
    });
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(gate.mark_application_ready());
    assert_eq!(
        gate.observe(
            Command::Release {
                id: "candidate".into(),
                candidate_sha256: digest.clone(),
            },
            Some(digest)
        )
        .phase,
        Phase::Open
    );
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn admitted_owned_worker_finishes_its_own_cancellation_cleanup() {
    use tokio_util::sync::CancellationToken;

    let gate = DrainGate::unsupported();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let counter = Arc::clone(&seen);
    let cancel = CancellationToken::new();
    let worker_cancel = cancel.clone();
    let (started, entered) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(async move {
        gate.run_owned_after_startup_admission(&worker_cancel, async {
            started.send(()).unwrap();
            worker_cancel.cancelled().await;
            // The outer admission waiter must not race cancellation against
            // this worker and discard its owned cleanup.
            tokio::task::yield_now().await;
            counter.lock().unwrap().push(1);
        })
        .await;
    });
    entered.await.unwrap();
    cancel.cancel();
    worker.await.unwrap();
    assert_eq!(*seen.lock().unwrap(), [1]);
}

#[tokio::test]
async fn ordinary_async_startup_effect_is_awaited_in_registration_order() {
    let gate = DrainGate::unsupported();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut effects = StartupEffects::new(gate);
    let one = seen.clone();
    effects.start_or_hold(move || one.lock().unwrap().push(1));
    let two = seen.clone();
    effects
        .run_or_hold(async move {
            tokio::task::yield_now().await;
            two.lock().unwrap().push(2);
        })
        .await;
    let three = seen.clone();
    effects.start_or_hold(move || three.lock().unwrap().push(3));
    assert_eq!(*seen.lock().unwrap(), [1, 2, 3]);
}

#[cfg(unix)]
#[tokio::test]
async fn held_async_effect_waits_for_release_and_preserves_registration_order() {
    use super::super::{Command, Phase};
    let (_root, gate, _owners, digest) = quarantine_fixture();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut effects = StartupEffects::new(gate.clone());
    let one = seen.clone();
    effects.start_or_hold(move || one.lock().unwrap().push(1));
    let two = seen.clone();
    effects
        .run_or_hold(async move {
            tokio::task::yield_now().await;
            two.lock().unwrap().push(2);
        })
        .await;
    let three = seen.clone();
    effects.start_or_hold(move || three.lock().unwrap().push(3));
    assert!(seen.lock().unwrap().is_empty());
    assert!(gate.mark_application_ready());
    assert_eq!(
        gate.observe(
            Command::Release {
                id: "candidate".into(),
                candidate_sha256: digest.clone()
            },
            Some(digest)
        )
        .phase,
        Phase::Open
    );
    effects.start_after_admission().await;
    assert_eq!(*seen.lock().unwrap(), [1, 2, 3]);
}
