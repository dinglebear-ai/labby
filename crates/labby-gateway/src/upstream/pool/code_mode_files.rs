//! The transfers of a Code Mode files-extension call: Labby is the client.
//!
//! See `gateway::code_mode::files` for how a script names its files. Here the
//! host sends the artifacts to an upstream's upload targets, and fetches the
//! files a tool returns and saves them as artifacts. Every client rule of
//! SEP-3635 applies (see `crate::files_transfer`): one upload round per call,
//! a failed transfer means the tool did not run, and no target, header or
//! byte reaches the run, its trace or a log.

use std::collections::HashSet;

use labby_auth::upstream::cache::OauthClientCache;
use labby_runtime::gateway_config::UpstreamConfig;
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{Value, json};

use crate::files_transfer::{
    self, Direction, FileMeta, TargetPolicy, TransferError, UpstreamCredential,
};
use crate::gateway::code_mode::files::CodeModeFiles;

const FILES: &str = super::extensions::FILES_EXTENSION_ID;

/// Most files Code Mode saves from one result.
const MAX_DOWNLOADS: usize = 16;

/// One Code Mode call's files and the upstream they go to.
pub(crate) struct FilesCall<'a> {
    pub(crate) files: &'a CodeModeFiles,
    pub(crate) config: &'a UpstreamConfig,
    pub(crate) oauth_subject: Option<&'a str>,
    pub(crate) oauth_cache: Option<&'a OauthClientCache>,
}

impl FilesCall<'_> {
    async fn credential_for(
        &self,
        targets: &[&serde_json::Map<String, Value>],
    ) -> UpstreamCredential {
        let includes = targets
            .iter()
            .any(|target| target.get("credentials").and_then(Value::as_str) == Some("include"));
        if includes {
            files_transfer::upstream_credential(self.config, self.oauth_subject, self.oauth_cache)
                .await
        } else {
            UpstreamCredential::default()
        }
    }

    /// The upstream's MCP address, or a placeholder that no `path` target
    /// can use: a stdio upstream may only issue presigned `url` targets.
    fn mcp_url(&self) -> (url::Url, bool) {
        files_transfer::upstream_mcp_url(self.config).map_or_else(
            || {
                (
                    url::Url::parse("https://stdio.invalid/").expect("static URL"),
                    false,
                )
            },
            |url| (url, true),
        )
    }

    /// Send every requested file to its target. The request must name each
    /// file this call sends exactly once, and no other.
    pub(crate) async fn send(&self, uploads: &Value) -> Result<(), &'static str> {
        let targets: Vec<&serde_json::Map<String, Value>> = uploads
            .as_array()
            .ok_or("the upload request has no target list")?
            .iter()
            .map(|target| {
                target
                    .as_object()
                    .ok_or("an upload target is not an object")
            })
            .collect::<Result<_, _>>()?;
        let mut named = HashSet::new();
        for target in &targets {
            let file_id = target
                .get("fileId")
                .and_then(Value::as_str)
                .ok_or("an upload target has no fileId")?;
            if !named.insert(file_id) {
                return Err("two upload targets name the same file");
            }
            if self.files.upload_for(file_id).is_none() {
                return Err("an upload target names a file this call did not send");
            }
        }
        if named.len() != self.files.uploads.len() {
            return Err("the upload request leaves out a file this call sends");
        }
        let (mcp_url, has_address) = self.mcp_url();
        let credential = self.credential_for(&targets).await;
        for target in targets {
            if !has_address
                && (target.get("path").is_some_and(|path| !path.is_null())
                    || target.get("credentials").and_then(Value::as_str) == Some("include"))
            {
                return Err("a stdio upstream may only issue presigned url targets");
            }
            let file_id = target
                .get("fileId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let file = self
                .files
                .upload_for(file_id)
                .ok_or("an upload target names a file this call did not send")?;
            let resolved = files_transfer::resolve_target(
                &Value::Object(target.clone()),
                Direction::Upload,
                &mcp_url,
                &credential,
                TargetPolicy::default(),
            )
            .map_err(describe)?;
            let opened = tokio::fs::File::open(&file.path)
                .await
                .map_err(|_| "the artifact could not be read")?;
            let body: files_transfer::ByteStream =
                Box::pin(tokio_util::io::ReaderStream::new(opened));
            let meta = FileMeta {
                id: file_id.to_owned(),
                name: Some(file.name.clone()),
                mime_type: file.content_type.clone(),
                size: file.size,
            };
            files_transfer::upload(&resolved, &meta, body, file.size, TargetPolicy::default())
                .await
                .map_err(describe)?;
        }
        Ok(())
    }

    /// Fetch the files a result offers, save each as an artifact, and put
    /// their handles in place of the targets: `_meta[files].saved`.
    pub(crate) async fn save_downloads(&self, result: &mut CallToolResult) {
        let Some(downloads) = take_downloads(result) else {
            return;
        };
        let Some(artifacts) = self
            .files
            .artifacts
            .as_ref()
            .filter(|artifacts| artifacts.can_save())
        else {
            result.content.push(ContentBlock::text(
                "The tool returned a file, but this run cannot save files, so Labby left it out.",
            ));
            return;
        };
        let mut targets: Vec<serde_json::Map<String, Value>> = downloads
            .as_array()
            .map(|targets| {
                targets
                    .iter()
                    .filter_map(Value::as_object)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        // Past the per-result cap, files are reported as not saved, never
        // dropped silently.
        let omitted = targets.split_off(targets.len().min(MAX_DOWNLOADS));
        let (mcp_url, has_address) = self.mcp_url();
        let target_refs: Vec<&serde_json::Map<String, Value>> = targets.iter().collect();
        let credential = self.credential_for(&target_refs).await;
        let mut saved = Vec::new();
        let mut failed = Vec::new();
        for target in &targets {
            match self
                .save_one(target, artifacts, &mcp_url, has_address, &credential)
                .await
            {
                Ok(file) => saved.push(file),
                Err(reason) => {
                    let name = target.get("name").and_then(Value::as_str);
                    failed.push(json!({ "name": name, "reason": reason }));
                    result.content.push(ContentBlock::text(format!(
                        "The tool returned a file, but Labby could not save it: {reason}."
                    )));
                }
            }
        }
        for target in &omitted {
            let name = target.get("name").and_then(Value::as_str);
            failed.push(json!({
                "name": name,
                "reason": "the tool returned more files than Labby saves from one result",
            }));
        }
        // Both lists reach the run beside the unwrapped value, so a failed
        // download is never lost when the tool also returned structured
        // content.
        let meta = result.meta.get_or_insert_with(Default::default);
        let mut files = serde_json::Map::new();
        files.insert("saved".into(), json!(saved));
        if !failed.is_empty() {
            files.insert("failed".into(), Value::Array(failed));
        }
        meta.0.insert(FILES.to_owned(), Value::Object(files));
    }

    async fn save_one(
        &self,
        target: &serde_json::Map<String, Value>,
        artifacts: &labby_codemode::file_handles::RunArtifacts,
        mcp_url: &url::Url,
        has_address: bool,
        credential: &UpstreamCredential,
    ) -> Result<labby_codemode::file_handles::SavedFile, &'static str> {
        if !has_address
            && (target.get("path").is_some_and(|path| !path.is_null())
                || target.get("credentials").and_then(Value::as_str) == Some("include"))
        {
            return Err("a stdio upstream may only issue presigned url targets");
        }
        let size = target
            .get("size")
            .and_then(Value::as_u64)
            .ok_or("its size is missing")?;
        if size > artifacts.max_bytes() {
            return Err("it is larger than an artifact may be");
        }
        let mime_type = target
            .get("mimeType")
            .and_then(Value::as_str)
            .ok_or("its mimeType is missing")?;
        let name = target.get("name").and_then(Value::as_str);
        let digest = target
            .get("digest")
            .filter(|digest| digest.get("algorithm").and_then(Value::as_str) == Some("sha-256"))
            .and_then(|digest| digest.get("value"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let resolved = files_transfer::resolve_target(
            &Value::Object(target.clone()),
            Direction::Download,
            mcp_url,
            credential,
            TargetPolicy::default(),
        )
        .map_err(describe)?;
        let open = files_transfer::open_download(&resolved, None, TargetPolicy::default())
            .await
            .map_err(describe)?;
        // A saved artifact is the whole file: a target that answers with a
        // range (say, one that sets its own `Range` header) is not saved,
        // because its bytes cannot be checked against `size` and `digest`.
        if open.status != reqwest::StatusCode::OK {
            return Err("the target returned only part of the file");
        }
        let mut stream = open.into_checked_stream(size, digest, artifacts.max_bytes());
        let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0).min(1 << 20));
        use futures::StreamExt as _;
        while let Some(chunk) = stream.next().await {
            bytes.extend_from_slice(
                &chunk.map_err(|_| "its bytes failed the size or digest check")?,
            );
        }
        artifacts
            .save(name, mime_type, &bytes)
            .await
            .map_err(|_| "the artifact store refused it")
    }
}

fn describe(error: TransferError) -> &'static str {
    match error {
        TransferError::Refused(reason) | TransferError::Mismatch(reason) => reason,
        TransferError::Unreachable => "the target could not be reached",
        TransferError::Status(_) => "the target did not accept the transfer",
        TransferError::TooLarge => "the file is larger than allowed",
    }
}

/// Remove the upstream's whole `_meta[files]` entry, so nothing it put there
/// (a target, or a `saved` list of its own) reaches the run, and return its
/// `downloads`.
fn take_downloads(result: &mut CallToolResult) -> Option<Value> {
    let mut files = result.meta.as_mut()?.0.remove(FILES)?;
    files
        .get_mut("downloads")
        .map(Value::take)
        .filter(|downloads| !downloads.is_null())
}

#[cfg(test)]
mod tests {
    use super::*;
    use labby_codemode::file_handles::RunArtifacts;
    use labby_codemode::{CodeModeCaller, ToolScope};
    use wiremock::matchers::{body_bytes, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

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
        call.send(&json!([{"fileId": "f1", "path": "/storage/k1", "method": "PUT", "credentials": "omit"}]))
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
        call.save_downloads(&mut result).await;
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
        call.save_downloads(&mut result).await;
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
        call.save_downloads(&mut result).await;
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
}
