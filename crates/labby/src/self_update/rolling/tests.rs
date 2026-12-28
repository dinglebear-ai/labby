use super::*;

#[cfg(unix)]
#[tokio::test]
async fn control_response_is_bound_to_exact_local_transaction() {
    use std::os::unix::fs::PermissionsExt as _;
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    let root = tempfile::tempdir().unwrap();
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
