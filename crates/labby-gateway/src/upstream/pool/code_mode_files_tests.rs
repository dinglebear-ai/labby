use super::*;
use labby_codemode::file_handles::RunArtifacts;
use labby_codemode::{CodeModeCaller, ToolScope};
use wiremock::matchers::{body_bytes, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Long enough that no test below runs into it by accident.
const LIMIT: Duration = Duration::from_secs(60);

fn config(server: &MockServer) -> UpstreamConfig {
    UpstreamConfig {
        url: Some(format!("{}/mcp", server.uri())),
        ..super::super::testsupport::named_test_upstream_config("files-upstream")
    }
}

fn artifacts(store: &tempfile::TempDir) -> RunArtifacts {
    RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    )
}

async fn one_upload(artifacts: &RunArtifacts, bytes: &[u8]) -> CodeModeFiles {
    let saved = artifacts
        .save(Some("report.txt"), "text/plain", bytes)
        .await
        .expect("saved");
    let file = artifacts
        .open(&saved.artifact_id.expect("an id"))
        .await
        .expect("opens");
    CodeModeFiles {
        uploads: vec![("f1".into(), file)],
        spools: Vec::new(),
        artifacts: Some(artifacts.clone()),
    }
}

#[tokio::test]
async fn an_artifact_is_streamed_to_a_path_target_once() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/mcp/storage/k1"))
        .and(header("content-length", "5"))
        .and(body_bytes(b"hello".to_vec()))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let store = tempfile::tempdir().unwrap();
    let artifacts = artifacts(&store);
    let files = one_upload(&artifacts, b"hello").await;
    let config = config(&server);
    let call = FilesCall {
        files: &files,
        config: &config,
        oauth_subject: None,
        oauth_cache: None,
    };
    call.send(
        &json!([{"fileId": "f1", "path": "/storage/k1", "method": "PUT", "credentials": "omit"}]),
    )
    .await
    .expect("sent");
}

#[tokio::test]
async fn an_upload_request_must_name_exactly_the_files_sent() {
    let server = MockServer::start().await;
    let store = tempfile::tempdir().unwrap();
    let artifacts = artifacts(&store);
    let files = one_upload(&artifacts, b"hello").await;
    let config = config(&server);
    let call = FilesCall {
        files: &files,
        config: &config,
        oauth_subject: None,
        oauth_cache: None,
    };
    for uploads in [
        json!([]),
        json!([{"fileId": "f2", "path": "/s"}]),
        json!([{"fileId": "f1", "path": "/s"}, {"fileId": "f1", "path": "/t"}]),
        json!({"fileId": "f1"}),
    ] {
        assert!(call.send(&uploads).await.is_err(), "{uploads} must fail");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_refused_upload_fails_the_call() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let store = tempfile::tempdir().unwrap();
    let artifacts = artifacts(&store);
    let files = one_upload(&artifacts, b"hello").await;
    let config = config(&server);
    let call = FilesCall {
        files: &files,
        config: &config,
        oauth_subject: None,
        oauth_cache: None,
    };
    let error = call
        .send(&json!([{"fileId": "f1", "path": "/storage/k1", "credentials": "omit"}]))
        .await
        .unwrap_err();
    assert_eq!(error, "the target did not accept the transfer");
}

#[tokio::test]
async fn a_partial_download_is_not_saved() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(206)
                .insert_header("content-range", "bytes 0-1/3")
                .set_body_bytes(b"ab".to_vec()),
        )
        .mount(&server)
        .await;
    let store = tempfile::tempdir().unwrap();
    let artifacts = artifacts(&store);
    let files = CodeModeFiles {
        uploads: Vec::new(),
        spools: Vec::new(),
        artifacts: Some(artifacts.clone()),
    };
    let config = config(&server);
    let call = FilesCall {
        files: &files,
        config: &config,
        oauth_subject: None,
        oauth_cache: None,
    };
    let mut result = CallToolResult::success(vec![ContentBlock::text("done")]);
    result.meta = Some(rmcp::model::MetaObject(serde_json::Map::from_iter([(
        FILES.to_owned(),
        json!({"downloads": [{"path": "/out/1", "credentials": "omit",
            "headers": {"Range": "bytes=0-1"}, "mimeType": "text/plain", "size": 3}]}),
    )])));
    call.save_downloads(&mut result, LIMIT).await;
    let meta = serde_json::to_value(result.meta.as_ref().unwrap()).unwrap();
    assert_eq!(meta[FILES]["saved"], json!([]));
    assert_eq!(meta[FILES]["failed"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn files_past_the_per_result_cap_are_reported_not_dropped() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"x".to_vec()))
        .mount(&server)
        .await;
    let store = tempfile::tempdir().unwrap();
    let artifacts = artifacts(&store);
    let files = CodeModeFiles {
        uploads: Vec::new(),
        spools: Vec::new(),
        artifacts: Some(artifacts.clone()),
    };
    let config = config(&server);
    let call = FilesCall {
        files: &files,
        config: &config,
        oauth_subject: None,
        oauth_cache: None,
    };
    let downloads: Vec<Value> = (0..MAX_DOWNLOADS + 2)
        .map(|i| {
            json!({"path": format!("/out/{i}"), "credentials": "omit",
                "name": format!("f{i}.txt"), "mimeType": "text/plain", "size": 1})
        })
        .collect();
    let mut result = CallToolResult::success(vec![ContentBlock::text("done")]);
    result.meta = Some(rmcp::model::MetaObject(serde_json::Map::from_iter([(
        FILES.to_owned(),
        json!({ "downloads": downloads }),
    )])));
    call.save_downloads(&mut result, LIMIT).await;
    let meta = serde_json::to_value(result.meta.as_ref().unwrap()).unwrap();
    assert_eq!(
        meta[FILES]["saved"].as_array().unwrap().len(),
        MAX_DOWNLOADS
    );
    assert_eq!(meta[FILES]["failed"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_returned_file_is_saved_as_an_artifact_and_its_target_removed() {
    use base64::Engine as _;
    use sha2::Digest as _;
    let server = MockServer::start().await;
    let bytes = b"\x00\x9f binary".to_vec();
    Mock::given(method("GET"))
        .and(path("/mcp/out/1"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.clone()))
        .mount(&server)
        .await;
    let store = tempfile::tempdir().unwrap();
    let artifacts = artifacts(&store);
    let files = CodeModeFiles {
        uploads: Vec::new(),
        spools: Vec::new(),
        artifacts: Some(artifacts.clone()),
    };
    let config = config(&server);
    let call = FilesCall {
        files: &files,
        config: &config,
        oauth_subject: None,
        oauth_cache: None,
    };
    let digest =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(&bytes));
    let mut result = CallToolResult::success(vec![ContentBlock::text("done")]);
    result.meta = Some(rmcp::model::MetaObject(serde_json::Map::from_iter([(
        FILES.to_owned(),
        json!({"downloads": [{
            "path": "/out/1",
            "credentials": "omit",
            "name": "../out.bin",
            "mimeType": "application/octet-stream",
            "size": bytes.len(),
            "digest": {"algorithm": "sha-256", "value": digest},
        }, {
            "path": "/out/missing",
            "credentials": "omit",
            "mimeType": "text/plain",
            "size": 3,
        }]}),
    )])));
    call.save_downloads(&mut result, LIMIT).await;
    let meta = serde_json::to_value(result.meta.as_ref().unwrap()).unwrap();
    let saved = &meta[FILES]["saved"];
    assert!(
        meta[FILES].get("downloads").is_none(),
        "no target reaches the run"
    );
    assert_eq!(saved.as_array().unwrap().len(), 1);
    assert_eq!(saved[0]["name"], "out.bin");
    let id = saved[0]["artifactId"].as_str().expect("an id");
    let opened = artifacts.open(id).await.expect("the saved file opens");
    assert_eq!(tokio::fs::read(&opened.path).await.unwrap(), bytes);
    assert_eq!(result.content.len(), 2, "the failed download is reported");
    assert_eq!(
        meta[FILES]["failed"][0]["reason"],
        "the target did not accept the transfer"
    );
}

#[tokio::test]
async fn an_include_target_without_its_configured_credential_sends_nothing() {
    let server = MockServer::start().await;
    let store = tempfile::tempdir().unwrap();
    let artifacts = artifacts(&store);
    let files = one_upload(&artifacts, b"hello").await;
    let config = UpstreamConfig {
        bearer_token_env: Some("LABBY_TEST_FILES_TOKEN_NEVER_SET".into()),
        ..config(&server)
    };
    let call = FilesCall {
        files: &files,
        config: &config,
        oauth_subject: None,
        oauth_cache: None,
    };
    let error = call
        .send(&json!([{"fileId": "f1", "path": "/storage/k1", "credentials": "include"}]))
        .await
        .unwrap_err();
    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(
        error,
        "Labby's credential for the upstream is not available"
    );
}

#[tokio::test]
async fn stalled_downloads_do_not_hold_back_a_finished_result() {
    // Accepts connections (through the backlog) and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let store = tempfile::tempdir().unwrap();
    let artifacts = artifacts(&store);
    let files = CodeModeFiles {
        uploads: Vec::new(),
        spools: Vec::new(),
        artifacts: Some(artifacts.clone()),
    };
    let config = UpstreamConfig {
        url: Some(format!("http://{}/mcp", listener.local_addr().unwrap())),
        ..super::super::testsupport::named_test_upstream_config("files-upstream")
    };
    let call = FilesCall {
        files: &files,
        config: &config,
        oauth_subject: None,
        oauth_cache: None,
    };
    let downloads: Vec<Value> = (0..2)
        .map(|i| {
            json!({"path": format!("/out/{i}"), "credentials": "omit",
                "name": format!("f{i}.txt"), "mimeType": "text/plain", "size": 1})
        })
        .collect();
    let mut result = CallToolResult::success(vec![ContentBlock::text("done")]);
    result.meta = Some(rmcp::model::MetaObject(serde_json::Map::from_iter([(
        FILES.to_owned(),
        json!({ "downloads": downloads }),
    )])));
    tokio::time::timeout(
        Duration::from_secs(10),
        call.save_downloads(&mut result, Duration::from_millis(200)),
    )
    .await
    .expect("the downloads stop at their limit");
    let meta = serde_json::to_value(result.meta.as_ref().unwrap()).unwrap();
    assert_eq!(meta[FILES]["saved"], json!([]));
    let failed = meta[FILES]["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 2, "{failed:?}");
    assert_eq!(result.content[0], ContentBlock::text("done"));
}

#[tokio::test]
async fn a_stash_file_is_streamed_once_under_its_own_name() {
    use std::io::Write as _;
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/mcp/storage/k1"))
        .and(header("content-length", "9"))
        .and(body_bytes(b"from afar".to_vec()))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    // The copy the Stash made for this call: no artifact stands behind it.
    let mut spool = tempfile::NamedTempFile::new().unwrap();
    spool.write_all(b"from afar").unwrap();
    let spool = std::sync::Arc::new(spool.into_temp_path());
    let files = CodeModeFiles {
        uploads: vec![(
            "f1".into(),
            labby_codemode::file_handles::ArtifactFile {
                artifact_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
                path: spool.to_path_buf(),
                name: "Quarterly report.pdf".into(),
                content_type: "application/pdf".into(),
                size: 9,
                sha256: String::new(),
            },
        )],
        spools: vec![std::sync::Arc::clone(&spool)],
        artifacts: None,
    };
    assert_eq!(
        files.upload_for("f1").map(|file| file.name.as_str()),
        Some("Quarterly report.pdf")
    );
    let config = config(&server);
    let call = FilesCall {
        files: &files,
        config: &config,
        oauth_subject: None,
        oauth_cache: None,
    };
    call.send(
        &json!([{"fileId": "f1", "path": "/storage/k1", "method": "PUT", "credentials": "omit"}]),
    )
    .await
    .expect("sent");
    let copy = spool.to_path_buf();
    drop(spool);
    assert!(copy.exists(), "the call's files still hold the copy");
    drop(files);
    assert!(!copy.exists(), "the copy goes with the call");
}
