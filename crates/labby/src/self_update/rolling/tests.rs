use super::*;

#[cfg(unix)]
#[tokio::test]
async fn control_response_is_bound_to_exact_local_transaction() {
    use std::os::unix::fs::PermissionsExt as _;
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.path().join("rolling-update.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let server = tokio::spawn(async move {
        for returned_id in ["request", "another-request"] {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["id"], "request");
            let mut answer = serde_json::to_vec(&json!({
                "version": 1, "id": returned_id, "phase": "unsupported", "active_work": "unknown",
                "http_requests": 0, "upgraded_connections": 0, "pid": 1
            }))
            .unwrap();
            answer.push(b'\n');
            reader.get_mut().write_all(&answer).await.unwrap();
        }
    });
    let request = ControlRequest {
        action: "prepare",
        id: "request",
        candidate_sha256: None,
        timeout_ms: Some(1000),
    };
    let answer = control(root.path(), &request).await.unwrap();
    assert_eq!(answer.phase, "unsupported");
    assert_eq!(answer.active_work, "unknown");
    assert!(control(root.path(), &request).await.is_err());
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn bounded_prepare_checks_generation_and_cancels_exact_lease() {
    use std::os::unix::fs::PermissionsExt as _;
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.path().join("rolling-update.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let stage = StagedRelease {
        channel: UpdateChannel::Stable,
        version: "v9.9.9".into(),
        candidate: root.path().join("candidate"),
        sha256: "a".repeat(64),
        previous_sha256: Some("b".repeat(64)),
        installed: false,
        deferred: true,
        reason: "fixture",
    };
    let server = tokio::spawn(async move {
        for (action, phase, active, requests) in [
            ("status", "open", "busy", 1),
            ("prepare", "draining", "busy", 1),
            ("status", "drained", "zero", 0),
            ("cancel", "open", "zero", 0),
        ] {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["action"], action);
            assert_eq!(request["id"], "own-request");
            if action == "prepare" {
                assert_eq!(request["candidate_sha256"], "a".repeat(64));
            }
            let mut answer = serde_json::to_vec(&json!({
                "version": 1, "id": "own-request", "phase": phase, "active_work": active,
                "http_requests": requests, "upgraded_connections": 0, "pid": 123,
                "binary_sha256": "b".repeat(64)
            }))
            .unwrap();
            answer.push(b'\n');
            reader.get_mut().write_all(&answer).await.unwrap();
        }
    });
    let (observation, reason) =
        prepare_control(root.path(), &stage, "own-request", Duration::from_secs(2)).await;
    assert_eq!(observation.unwrap().phase, "drained");
    assert!(reason.contains("rollback contract"));
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn different_running_generation_never_requests_admission_change() {
    use std::os::unix::fs::PermissionsExt as _;
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.path().join("rolling-update.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let stage = StagedRelease {
        channel: UpdateChannel::Stable,
        version: "v9.9.9".into(),
        candidate: root.path().join("candidate"),
        sha256: "a".repeat(64),
        previous_sha256: Some("b".repeat(64)),
        installed: false,
        deferred: true,
        reason: "fixture",
    };
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["action"], "status");
        let mut answer = serde_json::to_vec(&json!({
            "version": 1, "id": "request", "phase": "open", "active_work": "zero",
            "http_requests": 0, "upgraded_connections": 0, "pid": 123,
            "binary_sha256": "c".repeat(64)
        }))
        .unwrap();
        answer.push(b'\n');
        reader.get_mut().write_all(&answer).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    });
    let (_observation, reason) =
        prepare_control(root.path(), &stage, "request", Duration::from_secs(1)).await;
    assert!(reason.contains("generation"));
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn busy_prepare_deadline_still_cancels_without_activation() {
    use std::os::unix::fs::PermissionsExt as _;
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.path().join("rolling-update.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let stage = StagedRelease {
        channel: UpdateChannel::Stable,
        version: "v9.9.9".into(),
        candidate: root.path().join("candidate"),
        sha256: "a".repeat(64),
        previous_sha256: Some("b".repeat(64)),
        installed: false,
        deferred: true,
        reason: "fixture",
    };
    let server = tokio::spawn(async move {
        for (action, phase) in [
            ("status", "open"),
            ("prepare", "draining"),
            ("cancel", "open"),
        ] {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["action"], action);
            assert_eq!(request["id"], "request");
            let mut answer = serde_json::to_vec(&json!({
                "version": 1, "id": "request", "phase": phase, "active_work": "busy",
                "http_requests": 1, "upgraded_connections": 0, "pid": 123,
                "binary_sha256": "b".repeat(64)
            }))
            .unwrap();
            answer.push(b'\n');
            reader.get_mut().write_all(&answer).await.unwrap();
        }
    });
    let (observation, reason) =
        prepare_control(root.path(), &stage, "request", Duration::from_millis(100)).await;
    assert!(observation.is_none());
    assert!(reason.contains("deadline"));
    server.await.unwrap();
}
