//! Saved artifacts on their way to the host's Stash.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{KeepWith, handle_artifact_write};
use crate::artifacts::CodeModeArtifactWrite;
use crate::error::ToolError;
use crate::file_handles::RunArtifacts;
use crate::host::{CodeModeHost, ExecCtx, NoopHost, ToolCallOutcome, ToolsRender};
use crate::protocol::CodeModeRunnerInput;
use crate::runner_io::RunnerReplies;
use crate::{
    ArtifactToKeep, CodeModeBroker, CodeModeCallError, CodeModeCaller, CodeModeSurface,
    StashChoice, ToolScope,
};

/// Keeps nothing but what it was asked, and answers as it is told.
struct KeepingHost {
    inner: NoopHost,
    asked: Mutex<Vec<ArtifactToKeep>>,
    /// The name and size of what it could open.
    opened: Mutex<Vec<String>>,
    answer: Result<Option<Value>, &'static str>,
}

impl CodeModeHost for KeepingHost {
    async fn keep_artifact(
        &self,
        keep: ArtifactToKeep,
        _: CodeModeSurface,
        _: &ToolScope,
        artifacts: RunArtifacts,
    ) -> Result<Option<Value>, ToolError> {
        if let Ok(file) = artifacts.open(&keep.artifact_id).await {
            let file = format!("{} {}", file.name, file.size);
            self.opened.lock().unwrap().push(file);
        }
        self.asked.lock().unwrap().push(keep);
        self.answer.clone().map_err(|kind| ToolError::Sdk {
            sdk_kind: kind.into(),
            message: "no room".into(),
        })
    }
    async fn list_tools(
        &self,
        _: &CodeModeCaller,
        _: CodeModeSurface,
        _: &ToolScope,
        _: bool,
        _: bool,
    ) -> Result<ToolsRender, ToolError> {
        Ok(ToolsRender::empty())
    }
    async fn call_tool(
        &self,
        id: &str,
        params: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: ExecCtx,
    ) -> Result<ToolCallOutcome, CodeModeCallError> {
        self.inner
            .call_tool(id, params, caller, surface, scope, ctx)
            .await
    }
    async fn resolve_snippet(
        &self,
        name: &str,
        input: Value,
    ) -> Result<crate::ResolvedSnippet, ToolError> {
        self.inner.resolve_snippet(name, input).await
    }
    async fn semantic_rank(
        &self,
        query: String,
        top_k: usize,
        kinds: &[crate::CodeModeCatalogKind],
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> Result<Vec<(String, f32)>, ToolError> {
        self.inner
            .semantic_rank(query, top_k, kinds, caller, surface, scope)
            .await
    }
    async fn config(&self) -> labby_runtime::CodeModeConfig {
        self.inner.config().await
    }
    fn runner_pool(&self) -> &crate::RunnerPool {
        self.inner.runner_pool()
    }
    fn openapi_registry(&self) -> labby_openapi::OpenApiRegistry {
        self.inner.openapi_registry()
    }
    fn openapi_http_client(&self) -> reqwest::Client {
        self.inner.openapi_http_client()
    }
}

fn host(answer: Result<Option<Value>, &'static str>) -> KeepingHost {
    KeepingHost {
        inner: NoopHost::default(),
        asked: Mutex::default(),
        opened: Mutex::default(),
        answer,
    }
}

async fn keep<H: CodeModeHost>(
    broker: &CodeModeBroker<'_, H>,
    id: Option<&str>,
    choice: StashChoice,
) -> Option<Value> {
    let scope = ToolScope::default();
    let artifacts = RunArtifacts::new("run".into(), CodeModeCaller::TrustedLocal, scope.clone());
    broker
        .keep_artifact(
            None,
            id,
            "a.html",
            "text/html",
            choice,
            CodeModeSurface::Mcp,
            &scope,
            artifacts,
        )
        .await
}

#[tokio::test]
async fn a_host_without_a_stash_is_only_mentioned_to_a_script_that_asked() {
    let asked = || StashChoice::parse(Some(&json!(true))).unwrap();
    let noop = NoopHost::default();
    for host in [None, Some(&noop)] {
        let broker = CodeModeBroker::new(host);
        for (id, choice, told) in [
            (Some("id"), StashChoice::Unsaid, false),
            (Some("id"), StashChoice::No, false),
            (Some("id"), asked(), true),
            (None, StashChoice::Unsaid, false),
            (None, asked(), true),
        ] {
            let kept = keep(&broker, id, choice.clone()).await;
            let kind = kept.as_ref().map(|kept| &kept["error"]["kind"]);
            assert_eq!(kind, told.then_some(&json!("not_found")), "{choice:?}");
        }
    }
}

#[tokio::test]
async fn a_copy_that_could_not_be_kept_says_why() {
    let full = host(Err("quota_exceeded"));
    let broker = CodeModeBroker::new(Some(&full));
    let told = keep(&broker, Some("id"), StashChoice::Unsaid).await;
    assert_eq!(
        told,
        Some(json!({"error": {"kind": "quota_exceeded", "message": "no room"}}))
    );

    let fine = host(Ok(Some(json!({"file_id": "f"}))));
    let broker = CodeModeBroker::new(Some(&fine));
    assert_eq!(keep(&broker, Some("id"), StashChoice::No).await, None);
    assert!(fine.asked.lock().unwrap().is_empty());
    let told = keep(&broker, Some("id"), StashChoice::Unsaid).await;
    assert_eq!(told, Some(json!({"file_id": "f"})));
    assert_eq!(fine.asked.lock().unwrap()[0].path, "a.html");
}

/// Save through the handler of the runner's event, and read its reply.
async fn write(
    broker: &CodeModeBroker<'_, KeepingHost>,
    path: &str,
    stash: Option<Value>,
) -> CodeModeRunnerInput {
    write_as(broker, path, stash, &CodeModeCaller::TrustedLocal).await
}

async fn write_as(
    broker: &CodeModeBroker<'_, KeepingHost>,
    path: &str,
    stash: Option<Value>,
    caller: &CodeModeCaller,
) -> CodeModeRunnerInput {
    use tokio::io::AsyncBufReadExt as _;
    let store = tempfile::tempdir().unwrap();
    let (near, far) = tokio::io::duplex(1 << 20);
    let (replies, _writer) = RunnerReplies::start(near);
    let request = CodeModeArtifactWrite {
        path: path.into(),
        content: "<p>".into(),
        content_type: None,
        encoding: None,
    };
    let keep = KeepWith {
        broker,
        stash,
        surface: CodeModeSurface::Mcp,
    };
    handle_artifact_write(
        &replies,
        &store.path().join(ulid::Ulid::new().to_string()),
        &mut Vec::new(),
        &mut Default::default(),
        0,
        request,
        keep,
        false,
        1024,
        true,
        caller,
        &ToolScope::default(),
    )
    .await
    .unwrap();
    let mut line = String::new();
    tokio::io::BufReader::new(far)
        .read_line(&mut line)
        .await
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn a_receipt_says_where_the_copy_is() {
    let fine = host(Ok(Some(json!({"file_id": "f"}))));
    let broker = CodeModeBroker::new(Some(&fine));
    let CodeModeRunnerInput::ToolResult { result, .. } =
        write(&broker, "reports/week.html", None).await
    else {
        unreachable!("a receipt")
    };
    assert_eq!(result["stash"], json!({"file_id": "f"}));
    assert_eq!(
        fine.asked.lock().unwrap()[0].artifact_id,
        result["artifact_id"].as_str().unwrap()
    );

    let CodeModeRunnerInput::ToolError { error, .. } =
        write(&broker, "b.html", Some(json!("reports"))).await
    else {
        unreachable!("a refused option")
    };
    assert_eq!(error.kind, "invalid_param");
    assert_eq!(fine.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_team_agent_can_keep_what_nobody_can_open_by_id() {
    let fine = host(Ok(Some(json!({"file_id": "f"}))));
    let broker = CodeModeBroker::new(Some(&fine));
    let team = CodeModeCaller::Scoped {
        host_context: crate::CodeModeHostContext {
            shared_subject: true,
            ..Default::default()
        },
        sub: Some("team:ops".into()),
        capabilities: crate::CodeModeCallerCapabilities {
            can_read: true,
            can_execute: true,
            can_use_snippets: false,
            is_admin: false,
        },
    };
    let CodeModeRunnerInput::ToolResult { result, .. } =
        write_as(&broker, "a.html", Some(json!(true)), &team).await
    else {
        unreachable!("a receipt")
    };
    assert!(result.get("artifact_id").is_none());
    assert_eq!(result["stash"], json!({"file_id": "f"}));
    assert_eq!(*fine.opened.lock().unwrap(), ["a.html 3"]);
    // Nobody asked, so it does not go to the whole Team.
    write_as(&broker, "b.html", None, &team).await;
    assert_eq!(fine.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn what_a_chat_keeps_is_not_copied_again() {
    let fine = host(Ok(Some(json!({"file_id": "f"}))));
    let broker = CodeModeBroker::new(Some(&fine)).with_artifact_saved(Arc::new(
        |_: &std::path::Path, path: &str, _: &str, may_keep: bool| {
            (may_keep && path.ends_with(".html")).then(|| "kept".to_owned())
        },
    ));
    let stash = async |path: &str, stash: Option<Value>| match write(&broker, path, stash).await {
        CodeModeRunnerInput::ToolResult { result, .. } => result["stash"].clone(),
        other => unreachable!("{other:?}"),
    };
    // The host only says where the chat's own copy is.
    assert_eq!(
        stash("a.html", None).await,
        json!({"artifact_id": "kept", "file_id": "f"})
    );
    let copy = json!({"file_id": "f"});
    assert_eq!(stash("a.csv", None).await, copy);
    // A script that says where it goes gets that one copy.
    assert_eq!(stash("b.html", Some(json!({"folder": "x"}))).await, copy);
    let asked = |keep: &ArtifactToKeep| keep.in_chat.clone();
    assert_eq!(
        fine.asked
            .lock()
            .unwrap()
            .iter()
            .map(asked)
            .collect::<Vec<_>>(),
        [Some("kept".to_owned()), None, None]
    );
    for answer in [Ok(None), Err("timeout")] {
        let late = host(answer);
        let broker = CodeModeBroker::new(Some(&late)).with_artifact_saved(Arc::new(
            |_: &std::path::Path, _: &str, _: &str, _: bool| Some("kept".to_owned()),
        ));
        let CodeModeRunnerInput::ToolResult { result, .. } = write(&broker, "a.html", None).await
        else {
            unreachable!("a receipt")
        };
        assert_eq!(result["stash"]["artifact_id"], "kept");
        assert!(result["stash"]["message"].is_string(), "{result}");
        assert!(result["stash"].get("error").is_none());
    }

    // The chat hears that it may not keep one either.
    let asked = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&asked);
    let broker = CodeModeBroker::new(Some(&fine)).with_artifact_saved(Arc::new(
        move |_: &std::path::Path, _: &str, _: &str, may_keep: bool| {
            heard.lock().unwrap().push(may_keep);
            None
        },
    ));
    let before = fine.asked.lock().unwrap().len();
    write(&broker, "c.html", Some(json!(false))).await;
    assert_eq!(*asked.lock().unwrap(), [false]);
    assert_eq!(fine.asked.lock().unwrap().len(), before);
}
