#[cfg(target_os = "linux")]
use super::*;

#[cfg(target_os = "linux")]
fn capture_events() -> (
    crate::test_support::SharedBuf,
    tracing::dispatcher::DefaultGuard,
) {
    let logs = crate::test_support::SharedBuf::default();
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .json()
            .with_ansi(false)
            .without_time()
            .with_writer(logs.clone()),
    );
    let guard = tracing::dispatcher::set_default(&tracing::Dispatch::new(subscriber));
    crate::test_support::rebuild_tracing_interest_cache();
    (logs, guard)
}

/// Terminal download events as `(object_id, result, kind, byte_count)`.
#[cfg(target_os = "linux")]
fn download_events(
    logs: &crate::test_support::SharedBuf,
) -> Vec<(String, String, Option<String>, u64)> {
    crate::test_support::captured_logs(logs)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .map(|event| event["fields"].clone())
        .filter(|fields| fields["action"] == "stash.download")
        .map(|fields| {
            (
                fields["object_id"].as_str().unwrap().to_owned(),
                fields["result"].as_str().unwrap().to_owned(),
                fields["kind"].as_str().map(str::to_owned),
                fields["byte_count"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[cfg(target_os = "linux")]
async fn wait_for_download_events(
    logs: &crate::test_support::SharedBuf,
    count: usize,
) -> Vec<(String, String, Option<String>, u64)> {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let events = download_events(logs);
            if events.len() >= count {
                return events;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("terminal download events")
}

#[cfg(target_os = "linux")]
async fn store_file(
    service: &FileStashService,
    principal: &crate::access::AccessPrincipalId,
    size: usize,
) -> String {
    let (reservation, admission) = service
        .reserve_upload(
            principal,
            &format!("{}.bin", ulid::Ulid::new()),
            size as u64,
        )
        .await
        .unwrap();
    service
        .finalize_upload(
            reservation,
            admission,
            vec![7_u8; size].as_slice(),
            CancellationToken::new(),
        )
        .await
        .unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn http_download_records_success_once_the_declared_bytes_are_handed_over() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let _lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
    let (logs, _guard) = capture_events();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await });

    let mut expected = Vec::new();
    for (method, size) in [
        ("GET", 0),
        ("GET", 14),
        ("GET", 4096),
        ("GET", 300_001),
        ("HEAD", 0),
        ("HEAD", 14),
    ] {
        let file_id = store_file(&service, &principal, size).await;
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        client
                .write_all(
                    format!(
                        "{method} /v1/stash/files/{file_id}/content HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap();
        let head = String::from_utf8(response[..split].to_vec()).unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(head.contains(&format!("content-length: {size}")), "{head}");
        let delivered = if method == "HEAD" { 0 } else { size };
        assert_eq!(response.len() - split - 4, delivered);
        expected.push((file_id, "success".to_owned(), None, delivered as u64));
        wait_for_download_events(&logs, expected.len()).await;
    }

    assert_eq!(download_events(&logs), expected);
    server.abort();
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn http_download_abandoned_by_the_client_records_cancelled() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    // Well beyond what loopback socket buffers can absorb unread.
    const SIZE: usize = 48 * 1024 * 1024;
    let _lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
    let file_id = store_file(&service, &principal, SIZE).await;
    let (logs, _guard) = capture_events();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
    client
        .write_all(
            format!("GET /v1/stash/files/{file_id}/content HTTP/1.1\r\nhost: localhost\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    client.read_exact(&mut [0_u8; 1024]).await.unwrap();
    drop(client);

    let events = wait_for_download_events(&logs, 1).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].1, "error");
    assert_eq!(events[0].2.as_deref(), Some("cancelled"));
    assert!(events[0].3 < SIZE as u64);
    server.abort();
    runtime.shutdown().await;
}

/// One download slot and a one-second idle deadline.
#[cfg(target_os = "linux")]
fn one_slot_with_short_idle() -> crate::config::FileStashPreferences {
    crate::config::FileStashPreferences {
        max_concurrent_downloads: 1,
        download_idle_seconds: 1,
        database_deadline_ms: 100,
        ..Default::default()
    }
}

#[cfg(target_os = "linux")]
fn open_blob_files(root: &std::path::Path) -> usize {
    let blobs = std::fs::canonicalize(root).unwrap().join("stash/blobs");
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .filter(|target| target.parent() == Some(blobs.as_path()))
        .count()
}

/// Serve `router` over TCP the way the product does and request a download.
#[cfg(target_os = "linux")]
async fn request_download(
    router: Router,
    file_id: &str,
) -> (tokio::net::TcpStream, tokio::task::JoinHandle<()>) {
    use tokio::io::AsyncWriteExt as _;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    // Keep the receive window small enough for the slow reader to send
    // window updates within one idle period, independent of TCP autotuning.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(64 * 1024).unwrap();
    let mut client = socket.connect(address).await.unwrap();
    client
            .write_all(
                format!(
                    "GET /v1/stash/files/{file_id}/content HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    (client, server)
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn http_download_whose_client_stops_reading_is_released_at_the_idle_deadline() {
    use tokio::io::AsyncReadExt as _;

    const SIZE: usize = 48 * 1024 * 1024;
    let _lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (router, service, principal, runtime, temp) =
        ready_router_fixture_with(one_slot_with_short_idle()).await;
    let file_id = store_file(&service, &principal, SIZE).await;
    let (logs, _guard) = capture_events();
    let started = std::time::Instant::now();
    let (mut client, server) = request_download(router, &file_id).await;
    client.read_exact(&mut [0_u8; 1024]).await.unwrap();
    assert!(
        service
            .open_download(&principal, &file_id, false)
            .await
            .is_err(),
        "the download holds the only slot"
    );
    assert_eq!(open_blob_files(temp.path()), 1);

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while service
            .open_download(&principal, &file_id, false)
            .await
            .is_err()
        {}
    })
    .await
    .expect("the slot is free again while the client is still connected");
    assert!(started.elapsed() >= std::time::Duration::from_secs(1));
    assert_eq!(open_blob_files(temp.path()), 0);
    let events = wait_for_download_events(&logs, 1).await;
    assert_eq!(events[0].1, "error");
    assert_eq!(events[0].2.as_deref(), Some("timeout"));
    assert!(events[0].3 < SIZE as u64);

    // A client that resumes gets what was buffered, then a closed
    // connection short of the declared length.
    let mut rest = Vec::new();
    let resumed = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client.read_to_end(&mut rest),
    )
    .await
    .expect("the connection closes once the client resumes");
    assert!(resumed.is_err() || !rest.is_empty());
    assert!(rest.len() < SIZE);
    assert_eq!(download_events(&logs).len(), 1);
    server.abort();
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn http_download_read_slowly_outlives_the_idle_deadline() {
    use tokio::io::AsyncReadExt as _;

    const SIZE: usize = 48 * 1024 * 1024;
    let _lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (router, service, principal, runtime, _temp) =
        ready_router_fixture_with(one_slot_with_short_idle()).await;
    let file_id = store_file(&service, &principal, SIZE).await;
    let (logs, _guard) = capture_events();
    let (mut client, server) = request_download(router, &file_id).await;

    // Slow enough that the kernel's send buffer, not the body, feeds the
    // client for several idle periods in a row.
    let mut received = 0;
    let mut chunk = vec![0_u8; 32 * 1024];
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(5) {
        received += client.read(&mut chunk).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(download_events(&logs), []);
    let mut rest = Vec::new();
    client.read_to_end(&mut rest).await.unwrap();
    assert!(received + rest.len() > SIZE);
    assert_eq!(
        wait_for_download_events(&logs, 1).await,
        [(file_id, "success".to_owned(), None, SIZE as u64)]
    );
    server.abort();
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn download_gives_back_its_slot_file_and_tasks_with_the_last_byte() {
    use http_body_util::BodyExt as _;

    let (_router, service, principal, runtime, temp) =
        ready_router_fixture_with(one_slot_with_short_idle()).await;
    let file_id = store_file(&service, &principal, 4097).await;
    let metrics = tokio::runtime::Handle::current().metrics();
    let tasks = metrics.num_alive_tasks();
    let (_, opened) = service
        .open_download(&principal, &file_id, false)
        .await
        .unwrap();
    let mut body = blob_body(opened, file_id.clone(), std::time::Instant::now(), None);
    for length in [4096, 1] {
        let frame = body.frame().await.unwrap().unwrap();
        assert_eq!(frame.into_data().unwrap().len(), length);
    }

    // The HTTP layer may keep a finished body while it flushes.
    assert_eq!(open_blob_files(temp.path()), 0);
    service
        .open_download(&principal, &file_id, false)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while metrics.num_alive_tasks() > tasks {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("no deadline task outlives the download");
    assert!(body.frame().await.is_none());
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn download_body_dropped_before_the_last_byte_records_cancelled() {
    use http_body_util::BodyExt as _;

    let _lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_router, service, principal, runtime, _temp) = ready_router_fixture().await;
    let file_id = store_file(&service, &principal, 4097).await;
    let (logs, _guard) = capture_events();
    let (_, opened) = service
        .open_download(&principal, &file_id, false)
        .await
        .unwrap();
    let mut body = blob_body(opened, file_id.clone(), std::time::Instant::now(), None);
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(first.len(), 4096);
    drop(body);
    assert_eq!(
        download_events(&logs),
        [(
            file_id,
            "error".to_owned(),
            Some("cancelled".to_owned()),
            4096
        )]
    );
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn download_whose_blob_length_changes_after_open_fails_with_integrity_error() {
    use http_body_util::BodyExt as _;

    let _lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for changed in [0_u64, 5, 20] {
        let (_router, service, principal, runtime, temp) = ready_router_fixture().await;
        let file_id = store_file(&service, &principal, 14).await;
        let (logs, _guard) = capture_events();
        let (_, opened) = service
            .open_download(&principal, &file_id, false)
            .await
            .unwrap();
        let blob = std::fs::read_dir(temp.path().join("stash/blobs"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| std::fs::metadata(path).unwrap().len() == 14)
            .unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(blob)
            .unwrap()
            .set_len(changed)
            .unwrap();
        let body = blob_body(opened, file_id, std::time::Instant::now(), None);
        assert!(body.collect().await.is_err(), "length {changed}");
        let events = download_events(&logs);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].1, "error");
        assert_eq!(events[0].2.as_deref(), Some("integrity_error"));
        runtime.shutdown().await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn download_past_its_deadline_records_timeout_only_while_bytes_are_owed() {
    use http_body_util::BodyExt as _;

    let _lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_router, service, principal, runtime, _temp) = ready_router_fixture().await;
    for (size, kind) in [(4096, None), (4097, Some("timeout".to_owned()))] {
        let file_id = store_file(&service, &principal, size).await;
        let (logs, _guard) = capture_events();
        let (_, opened) = service
            .open_download(&principal, &file_id, false)
            .await
            .unwrap();
        let deadline = opened.release_handle();
        let mut body = blob_body(opened, file_id.clone(), std::time::Instant::now(), None);
        let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(first.len(), 4096);
        deadline.release();
        let next = body.frame().await;
        assert_eq!(next.is_none(), kind.is_none(), "{size}");
        assert!(next.is_none_or(|frame| frame.is_err()), "{size}");
        drop(body);
        tokio::task::yield_now().await;
        let result = if kind.is_none() { "success" } else { "error" };
        assert_eq!(
            download_events(&logs),
            [(file_id, result.to_owned(), kind, 4096)]
        );
    }
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn download_never_hands_over_more_than_the_declared_bytes() {
    use http_body_util::BodyExt as _;

    let _lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_router, service, principal, runtime, temp) = ready_router_fixture().await;
    // One full read: growth after it is not seen, and must not be sent.
    let file_id = store_file(&service, &principal, 4096).await;
    let (logs, _guard) = capture_events();
    let (_, opened) = service
        .open_download(&principal, &file_id, false)
        .await
        .unwrap();
    let blob = std::fs::read_dir(temp.path().join("stash/blobs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| std::fs::metadata(path).unwrap().len() == 4096)
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(blob)
        .unwrap()
        .set_len(5000)
        .unwrap();
    let body = blob_body(opened, file_id.clone(), std::time::Instant::now(), None);
    assert_eq!(body.collect().await.unwrap().to_bytes(), vec![7_u8; 4096]);
    assert_eq!(
        download_events(&logs),
        [(file_id, "success".to_owned(), None, 4096)]
    );
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn compressed_download_records_success_with_the_uncompressed_size() {
    use http_body_util::BodyExt as _;

    let _lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
    let router = router.layer(tower_http::compression::CompressionLayer::new());
    let file_id = store_file(&service, &principal, 300_001).await;
    let (logs, _guard) = capture_events();
    let request = Request::get(format!("/v1/stash/files/{file_id}/content"))
        .header(header::ACCEPT_ENCODING, "gzip")
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
    assert!(!response.headers().contains_key(header::CONTENT_LENGTH));
    let sent = response.into_body().collect().await.unwrap().to_bytes();
    assert!(sent.len() < 300_001);
    assert_eq!(
        download_events(&logs),
        [(file_id, "success".to_owned(), None, 300_001)]
    );
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stash_action_params_must_be_an_object_or_absent() {
    use http_body_util::BodyExt as _;
    let (router, _service, _principal, runtime, _temp) = ready_router_fixture().await;
    for (body, status) in [
        (r#"{"action":"stash.list"}"#, StatusCode::OK),
        (r#"{"action":"stash.list","params":null}"#, StatusCode::OK),
        (
            r#"{"action":"stash.list","params":"{\"limit\":1}"}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            r#"{"action":"stash.list","params":[]}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/stash")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let actual = response.status();
        let answer = response.into_body().collect().await.unwrap().to_bytes();
        let answer = String::from_utf8_lossy(&answer);
        assert_eq!(actual, status, "{body}: {answer}");
        if status != StatusCode::OK {
            assert!(answer.contains("params must be an object"), "{answer}");
        }
    }
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn people_are_found_by_an_administrator_only() {
    use http_body_util::BodyExt as _;
    let (router, _service, _principal, runtime, _temp) = ready_router_fixture().await;
    for (scope, query, status) in [
        (None, "nobody", StatusCode::NOT_FOUND),
        (Some("lab"), "nobody", StatusCode::NOT_FOUND),
        (Some("lab:admin"), "nobody", StatusCode::OK),
        (Some("lab:admin"), "no", StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let body = format!(r#"{{"action":"stash.recipients","params":{{"query":"{query}"}}}}"#);
        let mut request = Request::builder()
            .method("POST")
            .uri("/v1/stash")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();
        if let Some(scope) = scope {
            request.extensions_mut().insert(AuthContext {
                sub: "owner".into(),
                actor_key: None,
                scopes: vec![scope.into()],
                issuer: "https://accounts.google.com".into(),
                via_session: false,
                csrf_token: None,
                email: None,
            });
        }
        let response = router.clone().oneshot(request).await.unwrap();
        let actual = response.status();
        let answer = response.into_body().collect().await.unwrap().to_bytes();
        let answer = String::from_utf8_lossy(&answer);
        assert_eq!(actual, status, "{scope:?} {query}: {answer}");
    }
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn listed_and_opened_files_carry_the_address_that_opens_them() {
    use http_body_util::BodyExt as _;
    let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
    let saved = service
        .save_text(&principal, "plan.md", "context", None, None)
        .await
        .unwrap();
    let address = format!("https://labby.example/stash/?file={}", saved.file_id);
    for (path, pointer) in [
        ("/v1/stash".to_owned(), "/files/0/open_url"),
        ("/v1/stash?query=plan".to_owned(), "/files/0/open_url"),
        (format!("/v1/stash/files/{}", saved.file_id), "/open_url"),
    ] {
        let request = Request::builder().uri(&path).body(Body::empty()).unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let answer = response.into_body().collect().await.unwrap().to_bytes();
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(
            answer.pointer(pointer).and_then(|url| url.as_str()),
            Some(address.as_str()),
            "{path}: {answer}"
        );
    }
    runtime.shutdown().await;
}
