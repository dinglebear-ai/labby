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
}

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
