use serde_json::{Value, json};
use wiremock::matchers::{body_bytes, header, header_exists, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;

fn mcp_url(server: &MockServer) -> url::Url {
    url::Url::parse(&format!("{}/mcp", server.uri())).unwrap()
}

fn public_mcp() -> url::Url {
    url::Url::parse("https://upstream.example.com/mcp/abc?x=1").unwrap()
}

fn body(bytes: &'static [u8]) -> ByteStream {
    Box::pin(futures::stream::once(async move {
        Ok(Bytes::from_static(bytes))
    }))
}

fn file(size: u64) -> FileMeta {
    FileMeta {
        id: "f".into(),
        name: Some("dir/re\"port.txt".into()),
        mime_type: "text/plain".into(),
        size,
    }
}

fn resolve(target: Value, direction: Direction) -> Result<ResolvedTarget, TransferError> {
    resolve_target(
        &target,
        direction,
        &public_mcp(),
        &UpstreamCredential::bearer("labby-secret"),
        TargetPolicy::default(),
    )
}

#[test]
fn path_resolves_under_the_mcp_address_and_keeps_its_query() {
    let resolved = resolve_path(&public_mcp(), "/uploads/1");
    assert_eq!(
        resolved.as_str(),
        "https://upstream.example.com/mcp/abc/uploads/1?x=1"
    );
    let root = url::Url::parse("https://upstream.example.com/").unwrap();
    assert_eq!(
        resolve_path(&root, "/u").as_str(),
        "https://upstream.example.com/u"
    );
}

#[test]
fn path_grammar_matches_the_draft() {
    for good in ["/a", "/a/b", "/a-b_c~d.e", "/labby-files/AbC123"] {
        assert!(is_valid_target_path(good), "{good}");
    }
    for bad in [
        "", "a", "/", "//a", "/a/", "/./a", "/../a", "/a?b", "/a b", "/a%2f",
    ] {
        assert!(!is_valid_target_path(bad), "{bad}");
    }
}

#[test]
fn refuses_targets_that_break_the_client_rules() {
    let cases = [
        json!({"url": "http://upstream.example.com/u", "credentials": "omit"}),
        json!({"url": "https://user:pw@upstream.example.com/u", "credentials": "omit"}),
        json!({"url": "https://other.example.com/u", "credentials": "include"}),
        json!({"url": "https://127.0.0.1/u", "credentials": "omit"}),
        json!({"url": "https://10.0.0.5/u", "credentials": "omit"}),
        json!({"url": "https://localhost/u", "credentials": "omit"}),
        json!({"url": "https://upstream.example.com/u", "path": "/u", "credentials": "omit"}),
        json!({"path": "/../u", "credentials": "omit"}),
        json!({"path": "/u", "credentials": "maybe"}),
        json!({"path": "/u", "credentials": "include", "headers": {"X-Forwarded-Host": "evil"}}),
        json!({"path": "/u", "credentials": "omit", "headers": {"Authorization": "x"}}),
        json!({"path": "/u", "credentials": "omit", "method": "DELETE"}),
        json!({"path": "/u", "credentials": "omit", "form": {"fields": [], "fileField": "f"}}),
        json!({"path": "/u", "credentials": "omit", "method": "POST",
               "form": {"fields": [], "fileField": "f"}, "headers": {"Content-Type": "x/y"}}),
        json!({"path": "/u", "credentials": "omit", "expiresAt": "2000-01-01T00:00:00Z"}),
        json!({"path": "/u", "credentials": "omit", "surprise": true}),
    ];
    for case in cases {
        assert!(
            matches!(
                resolve(case.clone(), Direction::Upload),
                Err(TransferError::Refused(_))
            ),
            "{case}"
        );
    }
    assert!(matches!(
        resolve(
            json!({"path": "/d", "credentials": "omit", "method": "GET"}),
            Direction::Download
        ),
        Err(TransferError::Refused(_))
    ));
}

#[test]
fn path_over_http_needs_a_loopback_mcp_address() {
    let http_public = url::Url::parse("http://upstream.example.com/mcp").unwrap();
    let http_loopback = url::Url::parse("http://127.0.0.1:9/mcp").unwrap();
    let target = json!({"path": "/u", "credentials": "omit"});
    let check = |mcp: &url::Url| {
        resolve_target(
            &target,
            Direction::Upload,
            mcp,
            &UpstreamCredential::default(),
            TargetPolicy::default(),
        )
    };
    assert!(check(&http_public).is_err());
    assert!(check(&http_loopback).is_ok());
}

#[test]
fn allowlist_permits_private_and_http_url_targets() {
    let target = json!({"url": "http://127.0.0.1:9/u", "credentials": "omit"});
    assert!(resolve(target.clone(), Direction::Upload).is_err());
    assert!(
        resolve_target(
            &target,
            Direction::Upload,
            &public_mcp(),
            &UpstreamCredential::default(),
            TargetPolicy {
                allow_private_url_targets: true
            },
        )
        .is_ok()
    );
}

#[test]
fn debug_output_hides_the_target() {
    let resolved = resolve(
        json!({"url": "https://upstream.example.com/u?sig=topsecret", "credentials": "include",
               "headers": {"X-Sig": "topsecret"}}),
        Direction::Upload,
    )
    .unwrap();
    let printed = format!("{resolved:?} {:?}", UpstreamCredential::bearer("topsecret"));
    assert!(!printed.contains("topsecret"), "{printed}");
}

#[test]
fn media_type_check() {
    assert!(is_valid_media_type("text/plain"));
    assert!(is_valid_media_type(
        "application/vnd.api+json; charset=utf-8"
    ));
    for bad in [
        "",
        "text",
        "*/*",
        "text/*",
        "te xt/plain",
        "text/plain\r\nX: y",
    ] {
        assert!(!is_valid_media_type(bad), "{bad}");
    }
}

fn local(server: &MockServer, target: Value, credential: UpstreamCredential) -> ResolvedTarget {
    resolve_target(
        &target,
        Direction::Upload,
        &mcp_url(server),
        &credential,
        TargetPolicy::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn raw_put_sends_length_type_and_no_credential_for_omit() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/mcp/storage/1"))
        .and(header("content-type", "text/plain"))
        .and(header("content-length", "3"))
        .and(body_bytes(b"abc".to_vec()))
        .respond_with(|request: &Request| {
            if request.headers.contains_key("authorization") {
                ResponseTemplate::new(400)
            } else {
                ResponseTemplate::new(204)
            }
        })
        .expect(1)
        .mount(&server)
        .await;
    let target = local(
        &server,
        json!({"path": "/storage/1", "credentials": "omit",
               "headers": {"Content-Type": "text/plain"}}),
        UpstreamCredential::bearer("labby-secret"),
    );
    upload(&target, &file(3), body(b"abc"), 3, TargetPolicy::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn include_attaches_labbys_credential() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp/u"))
        .and(header("authorization", "Bearer labby-secret"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    let target = local(
        &server,
        json!({"path": "/u", "method": "POST", "credentials": "include"}),
        UpstreamCredential::bearer("labby-secret"),
    );
    upload(&target, &file(3), body(b"abc"), 3, TargetPolicy::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn form_upload_frames_fields_then_the_file() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp/form"))
        .and(header_exists("content-length"))
        .respond_with(|request: &Request| {
            let content_type = request.headers["content-type"].to_str().unwrap().to_owned();
            let boundary = content_type
                .strip_prefix("multipart/form-data; boundary=")
                .unwrap()
                .to_owned();
            let expected = format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"key\"\r\n\r\nk1\r\n\
                 --{boundary}\r\nContent-Disposition: form-data; name=\"doc\"; filename=\"re%22port.txt\"\r\n\
                 Content-Type: text/plain\r\n\r\nabc\r\n--{boundary}--\r\n"
            );
            let length: usize = request.headers["content-length"].to_str().unwrap().parse().unwrap();
            if boundary.len() >= 32 && request.body == expected.as_bytes() && length == request.body.len() {
                ResponseTemplate::new(204)
            } else {
                ResponseTemplate::new(400)
            }
        })
        .expect(1)
        .mount(&server)
        .await;
    let target = local(
        &server,
        json!({"path": "/form", "method": "POST", "credentials": "omit",
               "form": {"fields": [{"name": "key", "value": "k1"}], "fileField": "doc"}}),
        UpstreamCredential::default(),
    );
    upload(&target, &file(3), body(b"abc"), 3, TargetPolicy::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn redirects_and_auth_failures_fail_the_transfer() {
    let server = MockServer::start().await;
    Mock::given(path("/mcp/redirect"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", "/mcp/ok"))
        .mount(&server)
        .await;
    Mock::given(path("/mcp/denied"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    Mock::given(path("/mcp/ok"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&server)
        .await;
    for (route, status) in [("/redirect", 307), ("/denied", 403)] {
        let target = local(
            &server,
            json!({"path": route, "credentials": "omit"}),
            UpstreamCredential::default(),
        );
        assert_eq!(
            upload(&target, &file(3), body(b"abc"), 3, TargetPolicy::default()).await,
            Err(TransferError::Status(status))
        );
    }
}

#[tokio::test]
async fn an_upload_body_longer_than_its_length_never_completes() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let target = local(
        &server,
        json!({"path": "/u", "credentials": "omit"}),
        UpstreamCredential::default(),
    );
    assert!(
        upload(&target, &file(2), body(b"abc"), 2, TargetPolicy::default())
            .await
            .is_err()
    );
}

async fn download_body(
    server: &MockServer,
    size: u64,
    digest: Option<String>,
    range: Option<&'static str>,
) -> Result<Vec<u8>, String> {
    let target = resolve_target(
        &json!({"path": "/d", "credentials": "omit"}),
        Direction::Download,
        &mcp_url(server),
        &UpstreamCredential::default(),
        TargetPolicy::default(),
    )
    .unwrap();
    let range = range.map(HeaderValue::from_static);
    let open = open_download(&target, range.as_ref(), TargetPolicy::default())
        .await
        .map_err(|error| error.to_string())?;
    let mut stream = open.into_checked_stream(size, digest, u64::MAX);
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.map_err(|error| error.to_string())?);
    }
    Ok(out)
}

#[tokio::test]
async fn downloads_check_size_and_digest_on_whole_files() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/mcp/d"))
        .and(header("accept-encoding", "identity"))
        .respond_with(|request: &Request| {
            if request.headers.contains_key("range") {
                ResponseTemplate::new(206)
                    .insert_header("content-range", "bytes 0-1/3")
                    .set_body_bytes(b"ab".to_vec())
            } else {
                ResponseTemplate::new(200).set_body_bytes(b"abc".to_vec())
            }
        })
        .mount(&server)
        .await;
    assert_eq!(
        download_body(&server, 3, Some(sha256_b64(b"abc")), None)
            .await
            .unwrap(),
        b"abc"
    );
    assert!(
        download_body(&server, 3, Some(sha256_b64(b"abd")), None)
            .await
            .is_err()
    );
    assert!(download_body(&server, 4, None, None).await.is_err());
    assert!(download_body(&server, 2, None, None).await.is_err());
    assert_eq!(
        download_body(&server, 3, Some(sha256_b64(b"abc")), Some("bytes=0-1"))
            .await
            .unwrap(),
        b"ab"
    );
}

#[tokio::test]
async fn a_download_status_other_than_200_or_ranged_206_fails() {
    let server = MockServer::start().await;
    Mock::given(path("/mcp/d"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(b"ab".to_vec()))
        .mount(&server)
        .await;
    let error = download_body(&server, 3, None, None).await.unwrap_err();
    assert!(error.contains("206"), "{error}");
}

#[tokio::test]
async fn a_whole_file_never_yields_all_its_bytes_before_its_checks_pass() {
    use futures::StreamExt as _;
    let checked = |digest: String| CheckedBody {
        inner: Box::pin(futures::stream::iter([
            Ok(Bytes::from_static(b"ab")),
            Ok(Bytes::from_static(b"c")),
        ])),
        whole: true,
        expected_size: 3,
        expected_sha256: Some(digest),
        limit: 3,
        seen: 0,
        hasher: Some(Sha256::new()),
        held: None,
    };
    let items: Vec<_> = checked(sha256_b64(b"abd")).collect().await;
    let delivered: usize = items
        .iter()
        .filter_map(|item| item.as_ref().ok())
        .map(Bytes::len)
        .sum();
    assert!(delivered < 3, "a failed file must end before its last byte");
    assert!(items.last().is_some_and(Result::is_err));

    let items: Vec<_> = checked(sha256_b64(b"abc")).collect().await;
    let body: Vec<u8> = items
        .into_iter()
        .flat_map(|item| item.unwrap().to_vec())
        .collect();
    assert_eq!(body, b"abc");
}

#[tokio::test]
async fn include_targets_carry_the_upstreams_configured_headers_and_omit_targets_do_not() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/mcp/inc"))
        .and(header("cf-access-client-id", "svc"))
        .and(header("content-type", "text/plain"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/mcp/omit"))
        .respond_with(|request: &Request| {
            if request.headers.contains_key("cf-access-client-id") {
                ResponseTemplate::new(500)
            } else {
                ResponseTemplate::new(204)
            }
        })
        .mount(&server)
        .await;
    let config: labby_runtime::gateway_config::UpstreamConfig = serde_json::from_value(json!({
        "name": "files",
        "url": mcp_url(&server).to_string(),
        "headers": {"CF-Access-Client-Id": "svc", "Content-Type": "application/json"},
    }))
    .expect("config");
    let credential = upstream_credential(&config, None, None)
        .await
        .expect("credential");
    assert!(!credential.is_empty());
    for (target_path, credentials) in [("/inc", "include"), ("/omit", "omit")] {
        let target = resolve_target(
            &json!({"fileId": "f", "path": target_path, "credentials": credentials,
                "headers": {"Content-Type": "text/plain"}}),
            Direction::Upload,
            &mcp_url(&server),
            &credential,
            TargetPolicy::default(),
        )
        .expect("resolved");
        upload(&target, &file(3), body(b"abc"), 3, TargetPolicy::default())
            .await
            .expect("uploaded");
    }
}

#[test]
fn a_unix_socket_upstream_has_no_transfer_address() {
    let config: labby_runtime::gateway_config::UpstreamConfig = serde_json::from_value(json!({
        "name": "sock",
        "url": "http://localhost/mcp",
        "transport": "unix_socket",
        "socket_path": "/run/x.sock",
    }))
    .expect("config");
    assert!(upstream_mcp_url(&config).is_none());
    let http: labby_runtime::gateway_config::UpstreamConfig =
        serde_json::from_value(json!({"name": "h", "url": "https://u.example/mcp"})).unwrap();
    assert!(upstream_mcp_url(&http).is_some());
}

/// Send three bytes whose last one follows after `pause` of clock time.
async fn slow_upload(server: &MockServer, pause: Duration) -> Result<(), TransferError> {
    let target = local(
        server,
        json!({"path": "/slow", "credentials": "omit"}),
        UpstreamCredential::default(),
    );
    let first = futures::stream::once(async { Ok(Bytes::from_static(b"ab")) });
    let last = futures::stream::once(async move {
        // The connection is open by now, so only the transfer's own timers
        // see the clock move.
        tokio::time::pause();
        tokio::time::advance(pause).await;
        tokio::time::resume();
        Ok(Bytes::from_static(b"c"))
    });
    let body: ByteStream = Box::pin(first.chain(last));
    upload(&target, &file(3), body, 3, TargetPolicy::default()).await
}

#[tokio::test]
async fn an_upload_may_outlast_the_download_stall_limit_but_not_its_own_bound() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(body_bytes(b"abc".to_vec()))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    assert_eq!(
        slow_upload(&server, Duration::from_mins(10)).await,
        Ok(()),
        "a slow upload that keeps going succeeds"
    );
    assert_eq!(
        slow_upload(&server, Duration::from_mins(31)).await,
        Err(TransferError::Unreachable)
    );
}
