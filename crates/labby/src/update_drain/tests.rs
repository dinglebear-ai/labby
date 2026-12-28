use super::*;

fn request_only_fixture() -> Arc<DrainGate> {
    Arc::new(DrainGate {
        inner: Mutex::default(),
        request_only_proven: true,
        quarantine: None,
    })
}
fn prepare(gate: &DrainGate, id: &str) -> Observation {
    gate.observe(
        Command::Prepare {
            id: id.into(),
            candidate_sha256: "a".repeat(64),
            timeout_ms: 1000,
        },
        None,
    )
}
fn status(gate: &DrainGate, id: &str) -> Observation {
    gate.observe(Command::Status { id: id.into() }, None)
}
fn cancel(gate: &DrainGate, id: &str) -> Observation {
    gate.observe(Command::Cancel { id: id.into() }, None)
}

#[test]
fn full_gateway_never_claims_zero_from_ingress_observation() {
    let gate = DrainGate::unsupported();
    let idle = prepare(&gate, "candidate");
    assert_eq!(idle.phase, Phase::Unsupported);
    assert_eq!(idle.http_requests, Some(0));
    assert_eq!(idle.active_work, ActiveWork::Unknown);
    let request = gate.enter().unwrap();
    let active = status(&gate, "candidate");
    assert_eq!(active.http_requests, Some(1));
    assert_eq!(active.active_work, ActiveWork::Unknown);
    // Unsupported prepare never interrupted normal admission.
    assert!(gate.enter().is_some());
    drop(request);
}

#[test]
fn admission_is_fenced_before_zero_and_upgrade_keeps_a_lease() {
    let gate = request_only_fixture();
    let request = gate.enter().unwrap();
    assert_eq!(prepare(&gate, "candidate").phase, Phase::Draining);
    assert!(gate.enter().is_none());
    let tunnel = request.upgrade().unwrap();
    drop(request);
    let busy = status(&gate, "candidate");
    assert_eq!(busy.http_requests, Some(0));
    assert_eq!(busy.upgraded_connections, Some(1));
    assert_eq!(busy.active_work, ActiveWork::Busy);
    assert_eq!(busy.phase, Phase::Draining);
    drop(tunnel);
    let drained = status(&gate, "candidate");
    assert_eq!(drained.phase, Phase::Drained);
    assert_eq!(drained.active_work, ActiveWork::Zero);
    assert!(gate.enter().is_none());
    assert_eq!(cancel(&gate, "other").phase, Phase::Unsupported);
    assert!(gate.enter().is_none());
    // A committed zero-proof observation cannot spontaneously reopen after its
    // initial drain deadline; explicit cancel remains possible.
    gate.inner
        .lock()
        .unwrap()
        .transaction
        .as_mut()
        .unwrap()
        .deadline = Instant::now();
    assert_eq!(status(&gate, "candidate").phase, Phase::Drained);
    assert!(gate.enter().is_none());
    assert_eq!(cancel(&gate, "candidate").phase, Phase::Open);
    assert!(gate.enter().is_some());
}

#[test]
fn timed_out_busy_drain_reopens_without_terminating_work() {
    let gate = request_only_fixture();
    let lease = gate.enter().unwrap();
    assert_eq!(prepare(&gate, "candidate").phase, Phase::Draining);
    gate.inner
        .lock()
        .unwrap()
        .transaction
        .as_mut()
        .unwrap()
        .deadline = Instant::now();
    // A late status cannot claim drained after expiry, even if the operation
    // finished together with the deadline.
    drop(lease);
    assert_eq!(status(&gate, "candidate").phase, Phase::Open);
    assert!(gate.enter().is_some());
}

#[test]
fn concurrent_admission_and_prepare_share_the_same_lock_domain() {
    use std::sync::Barrier;
    let gate = request_only_fixture();
    let start = Arc::new(Barrier::new(2));
    let worker = std::thread::spawn({
        let gate = Arc::clone(&gate);
        let start = Arc::clone(&start);
        move || {
            start.wait();
            gate.enter()
        }
    });
    start.wait();
    let observed = prepare(&gate, "candidate");
    let admitted = worker.join().unwrap();
    if admitted.is_some() {
        assert_eq!(observed.phase, Phase::Draining);
    } else {
        assert_eq!(observed.phase, Phase::Drained);
    }
    assert!(gate.enter().is_none());
    drop(admitted);
    assert_eq!(status(&gate, "candidate").phase, Phase::Drained);
}

#[test]
fn startup_quarantine_never_fakes_application_readiness_or_releases() {
    let gate = DrainGate::quarantined(Quarantine {
        version: 1,
        id: "candidate".into(),
        expected_sha256: "a".repeat(64),
    });
    assert!(gate.enter().is_none());
    assert_eq!(status(&gate, "different").phase, Phase::Unsupported);
    let observed = status(&gate, "candidate");
    assert_eq!(observed.phase, Phase::Quarantined);
    assert!(!observed.application_ready);
    assert_eq!(observed.active_work, ActiveWork::Unknown);
    let release = gate.observe(
        Command::Release {
            id: "candidate".into(),
        },
        None,
    );
    assert_eq!(release.phase, Phase::Quarantined);
    assert!(gate.enter().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn local_control_is_private_and_reports_unknown_without_stopping() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::UnixStream;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let gate = DrainGate::unsupported();
    let control = local::Control::start(root.path(), Arc::clone(&gate))
        .await
        .unwrap();
    let path = root.path().join(local::SOCKET_NAME);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut client = UnixStream::connect(&path).await.unwrap();
    client.write_all(b"{\"action\":\"prepare\",\"id\":\"candidate\",\"candidate_sha256\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"timeout_ms\":1000}\n").await.unwrap();
    let mut response = Vec::new();
    client.read_to_end(&mut response).await.unwrap();
    let response: serde_json::Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(response["id"], "candidate");
    assert_eq!(response["phase"], "unsupported");
    assert_eq!(response["active_work"], "unknown");
    assert!(gate.enter().is_some());
    drop(control);
    assert!(!path.exists());
    // Do not remove an unrelated file occupying the control path.
    std::fs::write(&path, b"fixture").unwrap();
    assert!(local::Control::start(root.path(), gate).await.is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"fixture");
}

#[cfg(unix)]
#[test]
fn malformed_quarantine_marker_is_refused_before_startup() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.path().join(local::MARKER_NAME);
    assert!(local::quarantine(root.path()).unwrap().is_none());
    std::fs::write(
        &path,
        b"{\"version\":1,\"id\":\"candidate\",\"expected_sha256\":\"wrong\"}",
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(local::quarantine(root.path()).is_err());
}
