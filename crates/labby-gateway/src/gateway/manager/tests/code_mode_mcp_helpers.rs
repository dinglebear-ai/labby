//! Resource templates, suggested values and events: what a run's scope, its
//! caller's sign-in and a prompt's exposure let through.
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;

use labby_codemode::file_handles::RunArtifacts;
use labby_codemode::{
    CodeModeCaller, CodeModeCallerCapabilities, CodeModeHost, CodeModeSurface, CompletionQuery,
    EventPoll, ToolScope,
};
use labby_runtime::error::ToolError;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CompleteRequestParams, CompleteResult, CompletionInfo,
    ListResourceTemplatesResult, PaginatedRequestParams, ResourceTemplate, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde_json::{Value, json};

use super::*;
use crate::gateway::code_mode::native::CodeModeNativeProvider;

#[derive(Clone)]
struct Templates(&'static str);

impl rmcp::ServerHandler for Templates {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_resources()
                .enable_prompts()
                .enable_completions()
                .build(),
        )
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult::with_all_items(vec![
            ResourceTemplate::new(format!("fixture://{}/{{id}}", self.0), "item"),
        ]))
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, ErrorData> {
        let reference = request
            .r#ref
            .as_prompt_name()
            .or(request.r#ref.as_resource_uri())
            .unwrap();
        Ok(CompleteResult::new(
            CompletionInfo::with_all_values(vec![format!("{} {reference}", self.0)]).unwrap(),
        ))
    }
}

fn reader(subject: &str) -> CodeModeCaller {
    CodeModeCaller::Scoped {
        host_context: Default::default(),
        capabilities: CodeModeCallerCapabilities {
            can_read: true,
            can_execute: false,
            can_use_snippets: false,
            is_admin: false,
        },
        sub: Some(subject.to_owned()),
    }
}

fn query(target: &str) -> CompletionQuery {
    CompletionQuery {
        target: target.to_owned(),
        argument: "id".to_owned(),
        value: String::new(),
        arguments: Default::default(),
    }
}

async fn complete(
    manager: &GatewayManager,
    target: &str,
    caller: &CodeModeCaller,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    CodeModeHost::complete(manager, query(target), caller, CodeModeSurface::Mcp, scope).await
}

async fn templates(
    manager: &GatewayManager,
    upstream: &str,
    caller: &CodeModeCaller,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    CodeModeHost::list_resource_templates(
        manager,
        upstream.to_owned(),
        caller,
        CodeModeSurface::Mcp,
        scope,
    )
    .await
}

/// A server that wants a sign-in is asked as the caller, never with the
/// connection of another.
#[tokio::test]
async fn templates_and_values_use_the_callers_own_connection() {
    let mut config = fixture_oauth_upstream("alpha", "http://unused.invalid/mcp");
    config.proxy_resources = true;
    config.proxy_prompts = true;
    config.expose_prompts = Some(vec!["shown".to_owned()]);
    let (manager, pool) = code_mode_manager_with_pool(config.clone()).await;
    for subject in ["alice", "bob"] {
        pool.install_test_subject_server_for_upstream(&config, subject, Templates(subject))
            .await;
    }
    let scope = ToolScope::default();
    for subject in ["alice", "bob"] {
        let caller = reader(subject);
        let listed = templates(&manager, "alpha", &caller, &scope).await.unwrap();
        let template = format!("lab://upstream/alpha/fixture://{subject}/{{id}}");
        assert_eq!(listed["resourceTemplates"][0]["uriTemplate"], template);
        let values = complete(&manager, &template, &caller, &scope)
            .await
            .unwrap();
        assert_eq!(
            values["values"],
            json!([format!("{subject} fixture://{subject}/{{id}}")])
        );
        for prompt in ["prompt::alpha::shown", "alpha/shown"] {
            let values = complete(&manager, prompt, &caller, &scope).await.unwrap();
            assert_eq!(values["values"], json!([format!("{subject} shown")]));
        }
        let hidden = complete(&manager, "alpha/hidden", &caller, &scope).await;
        assert_eq!(hidden.unwrap_err().kind(), "not_found");
    }
    for target in ["lab://upstream/alpha/fixture://x/{id}", "alpha/shown"] {
        let error = complete(&manager, target, &reader(""), &scope).await;
        assert_eq!(error.unwrap_err().kind(), "forbidden", "{target}");
    }
    assert_eq!(pool.connection_count_for_tests().await, 0);
}

#[tokio::test]
async fn scope_and_malformed_targets_are_refused_before_connecting() {
    let mut config = fixture_http_upstream("alpha");
    config.proxy_resources = true;
    config.proxy_prompts = true;
    let (manager, pool) = code_mode_manager_with_pool(config).await;
    let caller = CodeModeCaller::TrustedLocal;
    let elsewhere = ToolScope::scoped_namespaces(vec!["beta".to_owned()], Vec::new());
    let without_resources = ToolScope::default().with_resources_visible(false);
    for scope in [&elsewhere, &without_resources] {
        let error = templates(&manager, "alpha", &caller, scope).await;
        assert_eq!(error.unwrap_err().kind(), "forbidden");
        let error = complete(&manager, "lab://upstream/alpha/x://{id}", &caller, scope).await;
        assert_eq!(error.unwrap_err().kind(), "forbidden");
    }
    for target in [
        "alpha/greet",
        "lab://gateway/{name}/schema",
        "stash://me/files/{id}",
    ] {
        let error = complete(&manager, target, &caller, &elsewhere).await;
        assert_eq!(error.unwrap_err().kind(), "forbidden", "{target}");
    }
    for target in [
        "lab://upstream/alpha",
        "lab://upstream//x",
        "https://x/{id}",
        "nameless",
    ] {
        let error = complete(&manager, target, &caller, &ToolScope::default()).await;
        assert_eq!(error.unwrap_err().kind(), "invalid_param", "{target}");
    }
    assert_eq!(pool.connection_count_for_tests().await, 0);
}

#[derive(Default)]
struct Events(Mutex<Vec<EventPoll>>);

type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, ToolError>> + Send + 'a>>;

impl CodeModeNativeProvider for Events {
    fn tools<'a>(&'a self, _token: &'a str) -> Answer<'a, Vec<Tool>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn call<'a>(
        &'a self,
        _token: &'a str,
        _request: CallToolRequestParams,
        _scope_restricted: bool,
        _artifacts: Option<RunArtifacts>,
        _intercepted: Option<std::sync::Arc<crate::gateway::code_mode::native::NativeInterception>>,
    ) -> Answer<'a, CallToolResponse> {
        unreachable!("no tool is called")
    }

    fn list_events<'a>(
        &'a self,
        _token: &'a str,
        _upstream: Option<&'a str>,
    ) -> Answer<'a, Vec<Value>> {
        Box::pin(async {
            Ok(["labby.notification.created", "alpha/build", "beta/build"]
                .map(|name| json!({"name": name, "delivery": ["poll", "webhook"]}))
                .to_vec())
        })
    }

    fn poll_events<'a>(&'a self, _token: &'a str, poll: EventPoll) -> Answer<'a, Value> {
        self.0.lock().unwrap().push(poll);
        Box::pin(async { Ok(json!({"events": []})) })
    }
}

#[tokio::test]
async fn events_keep_to_the_scope_of_the_run() {
    let provider = Arc::new(Events::default());
    let dir = tempfile::tempdir().unwrap();
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    )
    .with_code_mode_native_provider(provider.clone());
    let bound = |scope: ToolScope| scope.with_request_native_context(Some("token"));
    let caller = CodeModeCaller::TrustedLocal;
    let names = |scope: ToolScope, surface| {
        let (manager, caller) = (&manager, &caller);
        async move {
            CodeModeHost::list_events(manager, None, caller, surface, &scope)
                .await
                .map(|listed| {
                    let listed = listed["events"].as_array().unwrap().clone();
                    assert!(
                        listed
                            .iter()
                            .all(|event| event["delivery"] == json!(["poll"]))
                    );
                    listed
                        .iter()
                        .map(|event| event["name"].as_str().unwrap().to_owned())
                        .collect::<Vec<_>>()
                })
        }
    };
    let all = names(bound(ToolScope::default()), CodeModeSurface::Mcp).await;
    assert_eq!(all.unwrap().len(), 3);
    let alpha = || ToolScope::scoped_namespaces(vec!["alpha".to_owned()], Vec::new());
    assert_eq!(
        names(bound(alpha()), CodeModeSurface::Mcp).await.unwrap(),
        ["alpha/build"]
    );
    for (scope, surface) in [
        (ToolScope::default(), CodeModeSurface::Mcp),
        (bound(ToolScope::default()), CodeModeSurface::Cli),
    ] {
        assert_eq!(names(scope, surface).await.unwrap_err().kind(), "forbidden");
    }

    let poll = |name: &str| EventPoll {
        name: name.to_owned(),
        params: Default::default(),
        wait_until: None,
    };
    let scope = bound(alpha());
    for name in ["beta/build", "labby.notification.created"] {
        let refused =
            CodeModeHost::poll_events(&manager, poll(name), &caller, CodeModeSurface::Mcp, &scope)
                .await;
        assert_eq!(refused.unwrap_err().kind(), "forbidden", "{name}");
    }
    assert!(provider.0.lock().unwrap().is_empty());
    CodeModeHost::poll_events(
        &manager,
        poll("labby.notification.created"),
        &caller,
        CodeModeSurface::Mcp,
        &bound(ToolScope::default()),
    )
    .await
    .unwrap();
    assert_eq!(provider.0.lock().unwrap().len(), 1);
}
