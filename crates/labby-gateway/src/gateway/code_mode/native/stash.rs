use super::*;

/// Serves one Stash file and nothing else.
struct StashFile;

impl CodeModeNativeProvider for StashFile {
    fn tools<'a>(
        &'a self,
        _token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Tool>, ToolError>> + Send + 'a>> {
        Box::pin(async { Ok(vec![router("stash", false)]) })
    }

    fn call<'a>(
        &'a self,
        _token: &'a str,
        _request: CallToolRequestParams,
        _scope_restricted: bool,
        _artifacts: Option<RunArtifacts>,
        _intercepted: Option<Arc<NativeInterception>>,
    ) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ToolError>> + Send + 'a>> {
        unreachable!("a resource read calls no tool")
    }

    fn read_resource<'a>(
        &'a self,
        token: &'a str,
        uri: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<ReadResourceResult, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            assert_eq!(token, TOKEN);
            Ok(ReadResourceResult::new(vec![
                rmcp::model::ResourceContents::text("hello", uri),
            ]))
        })
    }

    fn open_stash_file<'a>(
        &'a self,
        token: &'a str,
        file_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<StashHandover, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            use std::io::Write as _;
            assert_eq!(token, TOKEN);
            assert_eq!(file_id, FILE_ID);
            let mut spool = tempfile::NamedTempFile::new().unwrap();
            spool.write_all(b"hello").unwrap();
            Ok(StashHandover {
                name: "notes.txt".into(),
                content_type: "text/plain".into(),
                size: 5,
                sha256: "digest".into(),
                spool: spool.into_temp_path(),
            })
        })
    }
}

const FILE_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

#[tokio::test]
async fn a_run_reads_stash_files_only_where_it_could_call_stash() {
    let dir = tempfile::tempdir().unwrap();
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    )
    .with_code_mode_native_provider(Arc::new(StashFile));
    let read = async |uri: &str, scope: ToolScope| {
        CodeModeHost::read_resource(
            &manager,
            uri.to_owned(),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &scope,
            &|_| {},
        )
        .await
    };
    let uri = "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let file = read(uri, bound_scope()).await.unwrap();
    assert_eq!(file["contents"][0]["text"], "hello");
    let narrowed = |tool: &str| {
        ToolScope::new(vec!["labby".into()], vec![tool.into()])
            .with_request_native_context(Some(TOKEN))
    };
    read(uri, narrowed("stash")).await.unwrap();
    for scope in [bound_scope().read_only(), narrowed("gateway")] {
        assert_eq!(read(uri, scope).await.unwrap_err().kind(), "forbidden");
    }
    let unbound = read(uri, ToolScope::default()).await.unwrap_err();
    assert_eq!(unbound.kind(), "not_found");
    let elsewhere = read("stash://someone/files/x", bound_scope()).await;
    assert_eq!(elsewhere.unwrap_err().kind(), "invalid_param");
}

#[tokio::test]
async fn a_run_hands_over_stash_files_only_where_it_could_call_stash() {
    use crate::gateway::code_mode::files::{FileSources, RunStash, prepare_file_arguments};
    let dir = tempfile::tempdir().unwrap();
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    )
    .with_code_mode_native_provider(Arc::new(StashFile));
    let schema = json!({"properties": {
        "file": {"type": "object", "x-mcp-file": {}},
        "body": {"type": "string"}
    }});
    let hand_over = async |params: Value, scope: ToolScope| {
        let stash = RunStash {
            manager: &manager,
            surface: CodeModeSurface::Mcp,
            scope: &scope,
        };
        prepare_file_arguments(
            params,
            schema.as_object().unwrap(),
            FileSources {
                artifacts: None,
                stash: Some(&stash),
            },
        )
        .await
    };
    let as_file = || json!({"file": {"stash": FILE_ID}});
    let as_text = || json!({"body": {"stash": FILE_ID, "as": "text"}});
    let narrowed = |tool: &str| {
        ToolScope::new(vec!["labby".into()], vec![tool.into()])
            .with_request_native_context(Some(TOKEN))
    };
    for scope in [bound_scope(), narrowed("stash")] {
        let (params, files) = hand_over(as_file(), scope.clone()).await.unwrap();
        assert_eq!(params["file"]["name"], "notes.txt");
        assert_eq!(files.unwrap().uploads.len(), 1);
        let (params, _) = hand_over(as_text(), scope).await.unwrap();
        assert_eq!(params["body"], "hello");
    }
    for params in [as_file(), as_text()] {
        for scope in [bound_scope().read_only(), narrowed("gateway")] {
            let error = hand_over(params.clone(), scope).await.unwrap_err();
            assert_eq!(error.kind(), "forbidden");
        }
        let unbound = hand_over(params, ToolScope::default()).await.unwrap_err();
        assert_eq!(unbound.kind(), "not_found");
    }
}
