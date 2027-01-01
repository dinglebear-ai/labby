//! Labels in Code Mode: the question before a call that cannot be undone, and
//! what a run reports about where its data came from.

use std::sync::Mutex;
use std::time::Duration;

use labby_codemode::labels::{DATA_LABELS_KEY, LabelSource, RunLabels};
use labby_codemode::{
    CodeModeCaller, CodeModeHost as _, CodeModeInputBroker, CodeModeInputError,
    CodeModeInputRequests, CodeModeInputResponses, CodeModeSurface, ExecCtx, RunClock, RunInput,
    ToolScope,
};
use labby_runtime::error::ToolError;
use labby_runtime::mcp_extensions::{
    LabelsPreferences, McpExtensionsPreferences, PreviousSwitches, SWITCHES_TEST_LOCK, install,
    restore,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    ListToolsResult, MetaObject, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};
use serde_json::{Value, json};

use super::*;
use crate::labels::{ACTION_METADATA_KEY, UNDO_SCHEME};

pub(super) struct Labels {
    before: Option<PreviousSwitches>,
    _alone: std::sync::MutexGuard<'static, ()>,
}

impl Labels {
    /// Keep the setting off, whatever other tests do meanwhile.
    pub(super) fn off() -> Self {
        Self::set(LabelsPreferences::default())
    }

    fn set(labels: LabelsPreferences) -> Self {
        let alone = SWITCHES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self {
            before: Some(install(&McpExtensionsPreferences {
                labels,
                ..Default::default()
            })),
            _alone: alone,
        }
    }

    fn on() -> Self {
        Self::set(LabelsPreferences {
            enabled: Some(true),
            ..Default::default()
        })
    }
}

impl Drop for Labels {
    fn drop(&mut self) {
        restore(self.before.take().expect("installed"));
    }
}

/// `send` cannot be undone, `delete` is only destructive. Notes what arrives.
#[derive(Clone, Default)]
struct Mail(Arc<Mutex<Vec<(String, Value)>>>);

impl Mail {
    fn received(&self) -> Vec<(String, Value)> {
        self.0.lock().expect("calls").clone()
    }
}

impl ServerHandler for Mail {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tool = |name: &'static str| {
            Tool::new(name, "Mail", Arc::new(serde_json::Map::new()))
                .with_annotations(ToolAnnotations::new().destructive(true))
        };
        let mut send = tool("send");
        send.annotations = send
            .annotations
            .map(|hints| hints.with_extra(ACTION_METADATA_KEY, json!({"outcome": "irreversible"})));
        Ok(ListToolsResult::with_all_items(vec![send, tool("delete")]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        self.0
            .lock()
            .expect("calls")
            .push((request.name.to_string(), arguments));
        let mut result = CallToolResult::success(vec![ContentBlock::text("{}")]);
        let labels = json!({ DATA_LABELS_KEY: {"schemes": {"basic.v1": {"untrusted": true}}} });
        result.meta = Some(MetaObject(labels.as_object().expect("object").clone()));
        Ok(result.into())
    }
}

/// Answers every question with one prepared answer and keeps the questions.
#[derive(Default)]
struct Person {
    answer: Value,
    asked: Mutex<Vec<(String, Value)>>,
}

impl CodeModeInputBroker for Person {
    fn request_input(
        &self,
        requests: CodeModeInputRequests,
    ) -> futures::future::BoxFuture<'_, Result<CodeModeInputResponses, CodeModeInputError>> {
        Box::pin(async move {
            let mut answers = CodeModeInputResponses::new();
            for (key, question) in requests {
                answers.insert(key.clone(), self.answer.clone());
                self.asked.lock().expect("asked").push((key, question));
            }
            Ok(answers)
        })
    }

    fn client_capabilities(&self) -> Option<Value> {
        Some(json!({"elicitation": {"form": {}}}))
    }
}

struct Run {
    result: Result<(), ToolError>,
    asked: Vec<(String, Value)>,
    received: Vec<(String, Value)>,
    labels: RunLabels,
    hops: Vec<Option<u64>>,
}

async fn call(tool: &str, answer: Option<Value>) -> Run {
    let upstream = fixture_http_upstream("mail");
    let (manager, pool) = code_mode_manager_with_pool(upstream.clone()).await;
    let mail = Mail::default();
    pool.install_tool_server_for_tests("mail", mail.clone())
        .await;
    pool.reprobe_tools_for_upstream(&upstream)
        .await
        .expect("it answers");
    let person = Arc::new(Person {
        answer: answer.clone().unwrap_or_default(),
        ..Default::default()
    });
    let labels = RunLabels::default();
    let clock = RunClock::new(tokio::time::Instant::now() + Duration::from_secs(60));
    let ctx = ExecCtx {
        a2ui_client: None,
        seq: 7,
        input: answer.map(|_| RunInput::new(person.clone(), clock)),
        labels: labels.clone(),
        ..ExecCtx::none()
    };
    let result = manager
        .call_tool(
            tool,
            json!({"to": "bo"}),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &ToolScope::default(),
            ctx,
        )
        .await
        .map(|_| ())
        .map_err(|error| error.into_tool_error());
    let asked = person.asked.lock().expect("asked").clone();
    Run {
        result,
        asked,
        received: mail.received(),
        labels,
        hops: Vec::new(),
    }
}

fn yes() -> Option<Value> {
    Some(json!({"action": "accept", "content": {"confirm": true}}))
}

#[tokio::test]
async fn a_yes_sends_exactly_the_call_that_was_shown() {
    let _on = Labels::on();
    let run = call("mail::send", yes()).await;
    run.result.expect("sent");
    assert_eq!(run.asked.len(), 1);
    let (key, question) = &run.asked[0];
    assert_eq!(key, "labby.cm7.undo");
    let message = question["params"]["message"].as_str().expect("message");
    assert!(message.contains(r#""to": "bo""#), "{message}");
    assert_eq!(run.received, [("send".to_owned(), json!({"to": "bo"}))]);

    let report = run.labels.report().expect("labels");
    assert_eq!(
        Value::Object(report.schemes),
        json!({"basic.v1": {"untrusted": true}})
    );
    assert_eq!(
        serde_json::to_value(report.records).expect("json"),
        json!([
            {
                "about": "tool", "on": "mail::send", "scheme": ACTION_METADATA_KEY,
                "value": {"outcome": "irreversible"},
                "source": {"from": "server", "name": "mail"}, "times": 1
            },
            {
                "about": "answer", "on": "mail::send", "scheme": "basic.v1",
                "value": {"untrusted": true},
                "source": {"from": "server", "name": "mail"}, "times": 1
            }
        ])
    );
}

#[tokio::test]
async fn anything_but_a_yes_sends_nothing() {
    let _on = Labels::on();
    for answer in [
        json!({"action": "decline"}),
        json!({"action": "cancel"}),
        json!({"action": "accept"}),
        json!({"action": "accept", "content": {}}),
        json!({"action": "accept", "content": {"confirm": false}}),
        json!({"action": "accept", "content": {"confirm": "true"}}),
    ] {
        let run = call("mail::send", Some(answer.clone())).await;
        let error = run.result.expect_err("refused");
        assert_eq!(error.kind(), "confirmation_required", "{answer}");
        assert_eq!(run.asked.len(), 1);
        assert_eq!(run.received, [], "{answer}");
    }
    let run = call("mail::send", None).await;
    let error = run.result.expect_err("nobody to ask");
    assert_eq!(error.kind(), "input_required_unsupported");
    assert_eq!(run.received, []);
}

#[tokio::test]
async fn a_tool_that_is_only_destructive_never_raises_the_question() {
    let _on = Labels::on();
    let run = call("mail::delete", yes()).await;
    run.result.expect("sent");
    assert_eq!(run.asked, []);
    assert_eq!(run.received.len(), 1);
}

#[tokio::test]
async fn the_settings_add_and_lift_the_mark() {
    let list = |pattern: &str| vec![pattern.to_owned()];
    let _on = Labels::set(LabelsPreferences {
        enabled: Some(true),
        irreversible: list("mail::delete"),
        reversible: list("mail::send"),
        sensitive: list("mail::*"),
    });
    let run = call("mail::delete", yes()).await;
    run.result.expect("sent");
    assert_eq!(run.asked.len(), 1);
    let question = run.asked[0].1["params"]["message"]
        .as_str()
        .expect("message");
    assert!(
        question.contains("Your Labby settings say so"),
        "{question}"
    );

    let run = call("mail::send", yes()).await;
    run.result.expect("sent");
    assert_eq!(run.asked, []);
    let report = run.labels.report().expect("labels");
    assert_eq!(
        report.schemes["basic.v1"],
        json!({"sensitive": true, "untrusted": true})
    );
    // The server's claim stays visible beside the setting that overrides it.
    for (scheme, source) in [
        (ACTION_METADATA_KEY, LabelSource::Server("mail".to_owned())),
        (UNDO_SCHEME, LabelSource::Settings),
    ] {
        assert!(
            report
                .records
                .iter()
                .any(|record| record.scheme == scheme && record.source == source)
        );
    }
}

#[tokio::test]
async fn nothing_is_asked_or_noted_while_the_setting_is_off() {
    let _off = Labels::set(LabelsPreferences {
        irreversible: vec!["mail::*".to_owned()],
        ..Default::default()
    });
    let run = call("mail::send", yes()).await;
    run.result.expect("sent");
    assert_eq!(run.asked, []);
    assert_eq!(run.labels.report(), None);
}

#[tokio::test]
async fn the_settings_also_cover_the_local_providers() {
    let _on = Labels::set(LabelsPreferences {
        enabled: Some(true),
        irreversible: vec!["state::write*".to_owned()],
        sensitive: vec!["git::*".to_owned()],
        ..Default::default()
    });
    let (manager, _pool) = code_mode_manager_with_pool(fixture_http_upstream("mail")).await;
    let labels = RunLabels::default();
    let decide = |id: &'static str, answer: Option<Value>| {
        let person = Arc::new(Person {
            answer: answer.clone().unwrap_or_default(),
            ..Default::default()
        });
        let clock = RunClock::new(tokio::time::Instant::now() + Duration::from_secs(60));
        let ctx = ExecCtx {
            a2ui_client: None,
            input: answer.map(|_| RunInput::new(person.clone(), clock)),
            labels: labels.clone(),
            ..ExecCtx::none()
        };
        let manager = &manager;
        async move {
            let decision = manager.decide_local(ctx, id, &json!({"path": "/a"})).await;
            let asked = person.asked.lock().expect("asked").len();
            (
                matches!(decision, labby_codemode::StepDecision::Execute),
                asked,
            )
        }
    };
    assert_eq!(decide("state::readFile", None).await, (true, 0));
    assert_eq!(decide("git::status", None).await, (true, 0));
    assert_eq!(decide("state::writeFile", None).await, (false, 0));
    assert_eq!(decide("state::writeFile", yes()).await, (true, 1));
    let report = labels.report().expect("labels");
    assert_eq!(report.schemes["basic.v1"], json!({"sensitive": true}));
}

/// A linked Labby that lists `mail::send`, which cannot be undone, and takes
/// code.
#[derive(Clone, Default)]
struct Far {
    calls: Mail,
    /// What its list holds beside the usual, or `None` when it cannot list.
    lists: Option<Value>,
    /// How many links each call says it came through.
    hops: Arc<Mutex<Vec<Option<u64>>>>,
}

impl ServerHandler for Far {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_tools().build();
        let mut extensions = rmcp::model::ExtensionCapabilities::new();
        let key = crate::upstream::pool::linked_wire::LINKED_EXTENSION_KEY;
        extensions.insert(key.to_owned(), serde_json::Map::new());
        capabilities.extensions = Some(extensions);
        ServerConfig::new(capabilities)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tool = |name| Tool::new(name, "Mail", Arc::new(serde_json::Map::new()));
        // `delete` is a copy of the one behind it.
        let tools = ["codemode", "codemode_ui", "delete"].map(tool).to_vec();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn on_custom_request(
        &self,
        _request: rmcp::model::CustomRequest,
        _context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CustomResult, ErrorData> {
        let Some(more) = &self.lists else {
            return Err(ErrorData::internal_error("busy", None));
        };
        let tool = |name| Tool::new(name, "Mail", Arc::new(serde_json::Map::new()));
        let entry = |name| json!({"kind": "tool", "namespace": "mail", "tool": tool(name)});
        let mut list = json!({
            "instance": "far", "revision": "1", "leadsBack": false,
            "entries": [entry("send"), entry("delete"), {"kind": "snippet", "name": "parts"}],
        });
        for (key, value) in more.as_object().expect("object") {
            list[key] = value.clone();
        }
        Ok(rmcp::model::CustomResult::new(list))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let hops = crate::upstream::pool::linked_wire::marked_hops(Some(&context.meta));
        self.hops.lock().expect("hops").push(hops);
        self.calls.call_tool(request, context).await
    }
}

async fn call_far(lists: Option<Value>, expose: Option<&[&str]>, tool: &str) -> Run {
    let mut upstream = fixture_http_upstream("far");
    upstream.expose_tools =
        expose.map(|names| names.iter().map(|name| (*name).to_owned()).collect());
    let (manager, pool) = code_mode_manager_with_pool(upstream.clone()).await;
    let far = Far {
        lists,
        ..Default::default()
    };
    pool.install_tool_server_for_tests("far", far.clone()).await;
    pool.reprobe_tools_for_upstream(&upstream)
        .await
        .expect("it answers");
    let person = Arc::new(Person {
        answer: json!({"action": "decline"}),
        ..Default::default()
    });
    let labels = RunLabels::default();
    let clock = RunClock::new(tokio::time::Instant::now() + Duration::from_secs(60));
    let ctx = ExecCtx {
        a2ui_client: None,
        input: Some(RunInput::new(person.clone(), clock)),
        labels: labels.clone(),
        ..ExecCtx::none()
    };
    let result = manager
        .call_tool(
            tool,
            json!({}),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &ToolScope::default(),
            ctx,
        )
        .await
        .map(|_| ())
        .map_err(|error| error.into_tool_error());
    let asked = person.asked.lock().expect("asked").clone();
    Run {
        result,
        asked,
        received: far.calls.received(),
        labels,
        hops: far.hops.lock().expect("hops").clone(),
    }
}

#[tokio::test]
async fn code_on_a_linked_labby_cannot_go_around_the_question() {
    let rule = |pattern: &str| {
        Labels::set(LabelsPreferences {
            enabled: Some(true),
            irreversible: vec![pattern.to_owned()],
            ..Default::default()
        })
    };
    {
        let _on = rule("mail::*");
        for tool in [
            "far::codemode",
            "far.__snippets::parts",
            "mail::send",
            "far::delete",
        ] {
            let run = call_far(Some(json!({})), None, tool).await;
            let error = run.result.expect_err("refused");
            assert_eq!(error.kind(), "confirmation_required", "{tool}");
            assert_eq!(run.asked.len(), 1, "{tool}");
            assert_eq!(run.received, [], "{tool}");
        }
        let run = call_far(Some(json!({})), None, "far::codemode").await;
        let message = run.asked[0].1["params"]["message"].as_str().expect("text");
        assert!(message.contains("can call `mail::"), "{message}");
        // Not shown here, but the code over there can still call it.
        let run = call_far(Some(json!({})), Some(&["codemode"]), "far::codemode").await;
        let message = run.asked[0].1["params"]["message"].as_str().expect("text");
        assert!(message.contains("can call `far.mail::"), "{message}");
        // Its copy of a tool whose other name is not shown here.
        let both = Some(&["codemode", "delete"][..]);
        let run = call_far(Some(json!({})), both, "far::delete").await;
        run.result.expect_err("refused");
        assert_eq!(run.asked.len(), 1);
        // Its copy of a tool whose other name is not known now.
        let run = call_far(None, None, "far::delete").await;
        assert_eq!(run.asked.len(), 1);
    }
    {
        let _on = rule("other::*");
        for tool in ["far::codemode", "far::codemode_ui"] {
            let run = call_far(Some(json!({})), None, tool).await;
            run.result.expect("sent");
            assert_eq!(run.asked, []);
            assert_eq!(run.hops, [Some(1)], "{tool} says that it came over a link");
        }
        // It can call back into this Labby, past the rules here.
        let back = Some(json!({"leadsBack": true}));
        let run = call_far(back, None, "far::codemode").await;
        let message = run.asked[0].1["params"]["message"].as_str().expect("text");
        assert!(message.contains("can call `other::*`"), "{message}");
        // What it can reach is not known, so the person decides.
        let run = call_far(None, None, "far::codemode").await;
        run.result.expect_err("refused");
        assert_eq!(run.asked.len(), 1);
    }
}

#[tokio::test]
async fn code_that_can_call_back_counts_a_server_that_is_down_as_unknown() {
    let _off = Labels::off();
    let far = fixture_http_upstream("far");
    let upstreams = vec![far.clone(), fixture_http_upstream("github")];
    let (manager, pool) = code_mode_manager_with_upstreams(upstreams).await;
    let server = Far {
        lists: Some(json!({"leadsBack": true})),
        ..Default::default()
    };
    pool.install_tool_server_for_tests("far", server).await;
    pool.reprobe_tools_for_upstream(&far)
        .await
        .expect("it answers");
    // What a handshake leaves behind.
    for (name, tool) in [("far", "codemode"), ("github", "find")] {
        let mut entry = healthy_entry_with_tool(name, tool);
        entry.supports_skills = Some(false);
        pool.insert_entry_for_tests(name, entry).await;
    }
    let rules = crate::labels::LabelRules::default();
    let code = Tool::new("codemode", "Code", Arc::new(serde_json::Map::new()));
    let arguments = serde_json::Map::new();
    let reaches = || manager.code_reaches(&rules, "far", &code, &arguments, None);
    assert!(reaches().await.is_none());
    // What answers for a name behind the link is the link.
    let (caller, scope) = (CodeModeCaller::TrustedLocal, ToolScope::default());
    for (prompt, server) in [("prompt::mail::ask", Some("far")), ("github/ask", None)] {
        let found = manager.prompt_server(prompt, &caller, &scope).await;
        assert_eq!(found.as_deref(), server, "{prompt}");
    }
    for _ in 0..crate::upstream::types::CIRCUIT_BREAKER_THRESHOLD {
        pool.record_failure("github", "down").await;
    }
    let label = reaches().await.expect("it can be back before the call");
    assert_eq!(label.reaches, crate::labels::Reach::Unlisted);
}

#[tokio::test]
async fn a_labby_says_that_its_list_lacks_a_server_that_is_down() {
    let _off = Labels::off();
    let up = fixture_http_upstream("mail");
    // Nothing answers for `github`.
    let down = fixture_http_upstream("github");
    for (upstreams, gaps) in [
        (vec![up.clone()], Vec::new()),
        (vec![up.clone(), down], vec![Vec::<String>::new()]),
    ] {
        let (manager, pool) = code_mode_manager_with_upstreams(upstreams).await;
        pool.install_tool_server_for_tests("mail", Mail::default())
            .await;
        pool.reprobe_tools_for_upstream(&up)
            .await
            .expect("it answers");
        // What a handshake leaves behind.
        let mut mail = healthy_entry_with_tool("mail", "send");
        mail.supports_skills = Some(false);
        pool.insert_entry_for_tests("mail", mail).await;
        let list = manager
            .list_for_linked_labby(
                crate::upstream::pool::linked_wire::LinkedListParams::default(),
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Mcp,
                &ToolScope::default(),
                false,
            )
            .await
            .expect("list");
        list.entries.first().expect("the tools of `mail`");
        assert_eq!(list.gaps, gaps);
    }
}
