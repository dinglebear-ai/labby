use super::*;

fn request_only_fixture() -> Arc<DrainGate> {
    Arc::new(DrainGate {
        inner: Mutex::new(Inner {
            application_ready: true,
            synthetic_generation: true,
            ..Inner::default()
        }),
        required_sources: &[],
        quarantine: None,
        marker_path: None,
        initial_startup_admitted: initial_startup_admission(true),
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
    // The correct controller may explicitly cancel while its reversible
    // lease remains active. Expiry after Drained is checked separately.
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
fn timed_out_drained_lease_also_reopens_without_controller_cancel() {
    let gate = request_only_fixture();
    assert_eq!(prepare(&gate, "candidate").phase, Phase::Drained);
    assert!(gate.enter().is_none());
    gate.inner
        .lock()
        .unwrap()
        .transaction
        .as_mut()
        .unwrap()
        .deadline = Instant::now();
    assert!(gate.enter().is_some());
    assert_eq!(status(&gate, "candidate").phase, Phase::Open);
    assert!(!gate.inner.lock().unwrap().drained);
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
    let gate = DrainGate::quarantined(
        Quarantine {
            version: 1,
            id: "candidate".into(),
            expected_sha256: "a".repeat(64),
            #[cfg(unix)]
            recovery: None,
        },
        None,
    );
    assert!(gate.enter().is_none());
    assert_eq!(status(&gate, "different").phase, Phase::Unsupported);
    let observed = status(&gate, "candidate");
    assert_eq!(observed.phase, Phase::Quarantined);
    assert!(!observed.application_ready);
    assert_eq!(observed.active_work, ActiveWork::Unknown);
    let release = gate.observe(
        Command::Release {
            id: "candidate".into(),
            candidate_sha256: "a".repeat(64),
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

#[tokio::test]
async fn actual_listener_keeps_body_and_upgrade_leases_until_finished() {
    use crate::http_connections::{
        BoundedListener, ConnectionLimits, LoggedTcpListener, bounded_service_with_drain,
    };
    use axum::{Router, body::Body, extract::Request, http::StatusCode, routing::get};
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Notify;

    let gate = request_only_fixture();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route(
            "/stream",
            get({
                let entered = Arc::clone(&entered);
                let release = Arc::clone(&release);
                move || {
                    let entered = Arc::clone(&entered);
                    let release = Arc::clone(&release);
                    async move {
                        entered.notify_one();
                        Body::from_stream(futures::stream::once(async move {
                            release.notified().await;
                            Ok::<_, Infallible>("fixture stream done")
                        }))
                    }
                }
            }),
        )
        .route(
            "/echo",
            get(|request: Request| async move {
                tokio::spawn(async move {
                    if let Ok(upgraded) = hyper::upgrade::on(request).await {
                        let mut io = hyper_util::rt::TokioIo::new(upgraded);
                        let mut byte = [0];
                        while io.read_exact(&mut byte).await.is_ok() {
                            if io.write_all(&byte).await.is_err() {
                                break;
                            }
                        }
                    }
                });
                axum::http::Response::builder()
                    .status(StatusCode::SWITCHING_PROTOCOLS)
                    .header("connection", "upgrade")
                    .header("upgrade", "echo")
                    .body(Body::empty())
                    .unwrap()
            }),
        )
        .route(
            "/work",
            get({
                let calls = Arc::clone(&calls);
                move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, Ordering::Relaxed);
                        "unexpected"
                    }
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = bounded_service_with_drain(router, Arc::clone(&gate));
    let task = tokio::spawn(async move {
        axum::serve(
            BoundedListener::new(LoggedTcpListener(listener), ConnectionLimits::for_process()),
            service,
        )
        .await
    });

    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let mut echo = TcpStream::connect(address).await.unwrap();
        echo.write_all(
            b"GET /echo HTTP/1.1\r\nHost: fixture\r\nConnection: upgrade\r\nUpgrade: echo\r\n\r\n",
        )
        .await
        .unwrap();
        let mut response = Vec::new();
        while !response.ends_with(b"\r\n\r\n") {
            response.push(echo.read_u8().await.unwrap());
        }
        assert!(String::from_utf8_lossy(&response).contains("101"));
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream
            .write_all(b"GET /stream HTTP/1.1\r\nHost: fixture\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        entered.notified().await;

        let proof = gate.observe(
            Command::Prepare {
                id: "candidate".into(),
                candidate_sha256: "a".repeat(64),
                timeout_ms: 30_000,
            },
            None,
        );
        assert_eq!(proof.phase, Phase::Draining);
        assert_eq!(proof.http_requests, Some(1));
        assert_eq!(proof.upgraded_connections, Some(1));

        let mut refused = TcpStream::connect(address).await.unwrap();
        refused
            .write_all(b"GET /work HTTP/1.1\r\nHost: fixture\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut denied = Vec::new();
        refused.read_to_end(&mut denied).await.unwrap();
        assert!(String::from_utf8_lossy(&denied).contains("503"));
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        release.notify_one();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await.unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("fixture stream done"));
        drop(stream);
        assert_eq!(status(&gate, "candidate").phase, Phase::Draining);
        echo.write_all(b"!").await.unwrap();
        assert_eq!(echo.read_u8().await.unwrap(), b'!');
        drop(echo);
        loop {
            if status(&gate, "candidate").phase == Phase::Drained {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(status(&gate, "candidate").upgraded_connections, Some(0));
        assert_eq!(cancel(&gate, "candidate").phase, Phase::Open);
    })
    .await;
    task.abort();
    result.expect("isolated listener drain completed");
}

#[test]
fn safe_automatic_staging_is_explicit_opt_in() {
    use clap::Parser as _;
    #[derive(clap::Parser)]
    struct Fixture {
        #[command(flatten)]
        args: crate::cli::serve::ServeArgs,
    }
    let ordinary = Fixture::try_parse_from(["fixture", "--auto-update"]).unwrap();
    assert!(ordinary.args.auto_update);
    assert!(!ordinary.args.stage_updates);
    let staged = Fixture::try_parse_from(["fixture", "--auto-update", "--stage-updates"]).unwrap();
    assert!(staged.args.stage_updates);
    assert!(Fixture::try_parse_from(["fixture", "--stage-updates"]).is_err());
}

fn fully_accounted_fixture() -> (Arc<DrainGate>, Vec<SourceRegistration>) {
    let gate = DrainGate::unsupported();
    gate.allow_synthetic_generation_fixture();
    let owners = REQUIRED_SOURCES
        .iter()
        .map(|source| {
            let owner = gate.register_source(*source).unwrap();
            assert!(owner.mark_accounted());
            owner
        })
        .collect();
    assert!(gate.mark_application_ready());
    (gate, owners)
}

#[test]
fn missing_source_or_withdrawn_owner_never_proves_idle() {
    let gate = DrainGate::unsupported();
    assert!(gate.mark_application_ready());
    gate.allow_synthetic_generation_fixture();
    let owners: Vec<_> = REQUIRED_SOURCES
        .iter()
        .skip(1)
        .map(|source| {
            let owner = gate.register_source(*source).unwrap();
            assert!(owner.mark_accounted());
            owner
        })
        .collect();
    assert_eq!(prepare(&gate, "candidate").phase, Phase::Unsupported);
    let last = gate.register_source(REQUIRED_SOURCES[0]).unwrap();
    assert_eq!(prepare(&gate, "candidate").phase, Phase::Unsupported);
    assert!(last.mark_accounted());
    assert_eq!(prepare(&gate, "candidate").phase, Phase::Drained);
    assert!(last.enter().is_none());
    drop(last);
    assert_eq!(status(&gate, "candidate").active_work, ActiveWork::Unknown);
    assert!(gate.enter().is_none());
    assert_eq!(cancel(&gate, "candidate").phase, Phase::Open);
    assert!(gate.enter().is_some());
    drop(owners);
}

#[test]
fn source_leases_remain_busy_until_actual_completion() {
    let (gate, owners) = fully_accounted_fixture();
    let running = owners[0].enter().unwrap();
    assert_eq!(prepare(&gate, "candidate").phase, Phase::Draining);
    assert!(owners[0].enter().is_none());
    drop(running);
    assert_eq!(status(&gate, "candidate").phase, Phase::Drained);
    assert_eq!(cancel(&gate, "candidate").phase, Phase::Open);
    assert!(owners[0].enter().is_some());
}

#[test]
fn committed_fence_survives_lease_deadline() {
    let (gate, owners) = fully_accounted_fixture();
    let digest = "a".repeat(64);
    let old_digest = "b".repeat(64);
    let observed = gate.observe(
        Command::Prepare {
            id: "candidate".into(),
            candidate_sha256: digest.clone(),
            timeout_ms: 1000,
        },
        Some(old_digest.clone()),
    );
    assert_eq!(observed.phase, Phase::Drained);
    assert!(observed.handoff_ready);
    let committed = gate.observe(
        Command::Commit {
            id: "candidate".into(),
            candidate_sha256: digest.clone(),
        },
        Some(old_digest.clone()),
    );
    assert_eq!(committed.phase, Phase::Committed);
    assert_eq!(committed.candidate_sha256.as_deref(), Some(digest.as_str()));
    assert!(committed.handoff_ready);
    gate.inner
        .lock()
        .unwrap()
        .transaction
        .as_mut()
        .unwrap()
        .deadline = Instant::now();
    assert!(gate.enter().is_none());
    assert!(owners[0].enter().is_none());
    assert_eq!(
        gate.observe(
            Command::Status {
                id: "candidate".into()
            },
            Some(old_digest)
        )
        .phase,
        Phase::Committed
    );
    assert_eq!(cancel(&gate, "candidate").phase, Phase::Open);
    assert!(owners[0].enter().is_some());
}

#[cfg(unix)]
#[test]
fn candidate_requires_application_and_source_readiness_before_release() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(local::MARKER_NAME);
    let digest = "a".repeat(64);
    let marker_bytes =
        serde_json::json!({"version": 1, "id": "candidate", "expected_sha256": digest});
    std::fs::write(&path, serde_json::to_vec(&marker_bytes).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let gate = DrainGate::quarantined(
        Quarantine {
            version: 1,
            id: "candidate".into(),
            expected_sha256: digest.clone(),
            #[cfg(unix)]
            recovery: None,
        },
        Some(path.clone()),
    );
    gate.allow_synthetic_generation_fixture();
    let owners: Vec<_> = REQUIRED_SOURCES
        .iter()
        .map(|source| {
            let owner = gate.register_source(*source).unwrap();
            assert!(owner.mark_accounted());
            owner
        })
        .collect();
    assert!(owners[0].enter().is_none());
    let release = || {
        gate.observe(
            Command::Release {
                id: "candidate".into(),
                candidate_sha256: digest.clone(),
            },
            Some(digest.clone()),
        )
    };
    assert_eq!(release().phase, Phase::Quarantined);
    assert!(gate.mark_application_ready());
    assert_eq!(release().phase, Phase::Open);
    assert!(!path.exists());
    assert_eq!(release().phase, Phase::Open);
    assert!(gate.enter().is_some());
    assert!(owners[0].enter().is_some());
}

#[cfg(unix)]
#[test]
fn candidate_never_opens_when_marker_retirement_is_unconfirmed() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(local::MARKER_NAME);
    let digest = "a".repeat(64);
    let gate = DrainGate::quarantined(
        Quarantine {
            version: 1,
            id: "candidate".into(),
            expected_sha256: digest.clone(),
            #[cfg(unix)]
            recovery: None,
        },
        Some(path.clone()),
    );
    gate.allow_synthetic_generation_fixture();
    let owners: Vec<_> = REQUIRED_SOURCES
        .iter()
        .map(|source| {
            let owner = gate.register_source(*source).unwrap();
            assert!(owner.mark_accounted());
            owner
        })
        .collect();
    assert!(gate.mark_application_ready());
    let release = || {
        gate.observe(
            Command::Release {
                id: "candidate".into(),
                candidate_sha256: digest.clone(),
            },
            Some(digest.clone()),
        )
    };

    // Missing marker cannot establish a definitive retirement.
    assert_eq!(release().phase, Phase::Quarantined);
    assert!(gate.enter().is_none());
    assert!(!gate.startup_admitted());

    // A different staged generation is not this transaction's marker.
    let bytes = serde_json::to_vec(&serde_json::json!({
        "version": 1, "id": "other", "expected_sha256": digest,
    }))
    .unwrap();
    std::fs::write(&path, &bytes).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(release().phase, Phase::Quarantined);
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert!(gate.enter().is_none());
    assert!(!gate.startup_admitted());
    assert!(owners[0].enter().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn private_readiness_tracks_actual_health_and_listener_lifetime_without_work_proof() {
    use crate::api::state::AppState;
    use crate::self_update::rolling::{ControlRequest, control};
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let health = Arc::new(crate::runtime_health::SubsystemHealth::default());
    let mut registry = crate::registry::ToolRegistry::new();
    for service in AppState::new().registry.services() {
        if service.name != "stash" {
            registry.register(service.clone());
        }
    }
    let access = Arc::new(
        crate::access::AccessRuntime::initialize(
            root.path().canonicalize().unwrap().join("access.db"),
        )
        .await,
    );
    let state = Arc::new(
        AppState::from_registry(registry)
            .with_subsystem_health(Arc::clone(&health))
            .with_access_runtime(access),
    );
    let gate = DrainGate::unsupported();
    let _control = local::Control::start(root.path(), Arc::clone(&gate))
        .await
        .unwrap();
    let request = ControlRequest {
        action: "status",
        id: "candidate",
        candidate_sha256: None,
        timeout_ms: None,
    };
    let before = control(root.path(), &request).await.unwrap();
    assert_eq!(before.application_ready, Some(false));
    let registration = gate.attach_readiness_state(&state).unwrap();
    let ready = control(root.path(), &request).await.unwrap();
    assert_eq!(ready.application_ready, Some(true));
    assert_eq!(ready.active_work, "unknown");
    assert_eq!(ready.handoff_ready, Some(false));
    assert_eq!(ready.phase, "unsupported");
    assert!(gate.enter().is_some());

    health.record_degraded(
        crate::runtime_health::ARTIFACTS_UNAVAILABLE,
        "synthetic fixture".into(),
    );
    let degraded = control(root.path(), &request).await.unwrap();
    assert_eq!(degraded.application_ready, Some(false));
    // A stale listener guard must not detach a replacement registration
    // even when the same state is attached again.
    let replacement = gate.attach_readiness_state(&state).unwrap();
    drop(registration);
    assert!(gate.inner.lock().unwrap().readiness_state.is_some());
    drop(replacement);
    let stopped = control(root.path(), &request).await.unwrap();
    assert_eq!(stopped.application_ready, Some(false));
    assert!(gate.inner.lock().unwrap().readiness_state.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn integrated_readiness_is_not_a_local_rolling_probe() {
    use crate::api::state::AppState;
    let gate = DrainGate::unsupported();
    let verifier = Arc::new(labby_auth::trusted_host::TrustedHostVerifier::new(1, []));
    let state = Arc::new(AppState::new().with_trusted_host_verifier(verifier));
    let _registration = gate.attach_readiness_state(&state).unwrap();
    gate.refresh_application_readiness().await;
    assert!(!status(&gate, "candidate").application_ready);
}

#[cfg(target_os = "linux")]
#[test]
fn actual_generation_receipt_requires_each_explicit_shutdown_owner() {
    let directory = tempfile::tempdir().unwrap();
    let paths =
        crate::installation::InstallationPaths::from_root(directory.path().join("installation"))
            .unwrap();
    let lifecycle = crate::installation::InstallationLifecycleLock::acquire_daemon(&paths).unwrap();
    let installation = crate::installation::identity::installation_id(&paths).unwrap();
    let gate = DrainGate::unsupported();
    let old = "a".repeat(64);
    let next = "b".repeat(64);
    gate.begin_generation(&lifecycle, &installation, true, Some(old.clone()))
        .unwrap();
    crate::installation::bridge_lock::prepare(&paths).unwrap();
    let _bridge = crate::installation::bridge_lock::TransitionLease::acquire(
        paths.root(),
        nix::unistd::Uid::effective(),
    )
    .unwrap();
    #[cfg(feature = "gateway")]
    {
        gate.inner.lock().unwrap().event_receipts_observed = Some(false);
    }
    let owners: Vec<_> = REQUIRED_SOURCES
        .iter()
        .map(|source| {
            let owner = gate.register_source(*source).unwrap();
            assert!(owner.mark_accounted());
            owner
        })
        .collect();
    assert!(gate.mark_application_ready());
    assert_eq!(
        gate.observe(
            Command::Prepare {
                id: "fixture".into(),
                candidate_sha256: next.clone(),
                timeout_ms: 1000
            },
            Some(old.clone())
        )
        .phase,
        Phase::Drained
    );
    assert_eq!(
        gate.observe(
            Command::Commit {
                id: "fixture".into(),
                candidate_sha256: next.clone()
            },
            Some(old.clone())
        )
        .phase,
        Phase::Committed
    );
    for owner in owners.iter().skip(1) {
        assert!(owner.mark_shutdown_settled());
    }
    assert!(!gate.finish_generation());
    assert!(
        generation::verify_stopped_generation(
            paths.root(),
            nix::unistd::Uid::effective(),
            "fixture",
            &old,
            &next
        )
        .is_err()
    );
    assert!(owners[0].mark_shutdown_settled());
    drop(owners);
    assert!(gate.finish_generation());
    assert!(
        generation::verify_stopped_generation(
            paths.root(),
            nix::unistd::Uid::effective(),
            "fixture",
            &old,
            &next
        )
        .is_ok()
    );
}

#[test]
fn explicit_unknown_cannot_be_cleared_by_accounting_again() {
    let (gate, owners) = fully_accounted_fixture();
    owners[0].mark_unknown();
    assert!(!owners[0].mark_accounted());
    assert_eq!(prepare(&gate, "candidate").active_work, ActiveWork::Unknown);
}

#[test]
fn reversible_transport_dispatch_preserves_admitted_work_but_withdraws_proof() {
    let (gate, owners) = fully_accounted_fixture();
    let owner = &owners[0];
    let prior = owner.enter().unwrap();
    assert_eq!(prepare(&gate, "candidate").phase, Phase::Draining);
    assert!(owner.enter().is_none());
    let actual = owner
        .enter_transport()
        .expect("queued send remains possible");
    drop(prior);
    assert_eq!(status(&gate, "candidate").active_work, ActiveWork::Unknown);
    assert_eq!(gate.inner.lock().unwrap().sources[&owner.source].active, 1);
    drop(actual);
    assert_eq!(status(&gate, "candidate").active_work, ActiveWork::Unknown);
    assert_eq!(cancel(&gate, "candidate").phase, Phase::Open);
    assert!(owner.enter_transport().is_some());
    assert!(!owner.mark_accounted());
}

#[test]
fn actual_transport_admission_and_commit_are_serialized() {
    use std::sync::Barrier;
    let (gate, mut owners) = fully_accounted_fixture();
    let owner = Arc::new(owners.pop().unwrap());
    let digest = "a".repeat(64);
    let old = "b".repeat(64);
    assert_eq!(
        gate.observe(
            Command::Prepare {
                id: "candidate".into(),
                candidate_sha256: digest.clone(),
                timeout_ms: 1000,
            },
            Some(old.clone()),
        )
        .phase,
        Phase::Drained,
    );
    let barrier = Arc::new(Barrier::new(2));
    let worker = std::thread::spawn({
        let owner = owner.clone();
        let barrier = barrier.clone();
        move || {
            barrier.wait();
            owner.enter_transport()
        }
    });
    barrier.wait();
    let committed = gate.observe(
        Command::Commit {
            id: "candidate".into(),
            candidate_sha256: digest,
        },
        Some(old),
    );
    let admitted = worker.join().unwrap();
    if admitted.is_some() {
        assert_eq!(committed.phase, Phase::Unsupported);
        assert_eq!(status(&gate, "candidate").active_work, ActiveWork::Unknown);
        drop(admitted);
    } else {
        assert_eq!(committed.phase, Phase::Committed);
        assert!(owner.enter_transport().is_none());
    }
}
