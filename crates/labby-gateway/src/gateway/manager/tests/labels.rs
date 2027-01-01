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
    LabelsPreferences, McpExtensionsPreferences, PreviousSwitches, install, restore,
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

/// The switch is process-wide, and plain `cargo test` shares the process.
static SWITCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Labels {
    before: Option<PreviousSwitches>,
    _alone: tokio::sync::MutexGuard<'static, ()>,
}

impl Labels {
    async fn set(labels: LabelsPreferences) -> Self {
        let alone = SWITCH.lock().await;
        Self {
            before: Some(install(&McpExtensionsPreferences {
                labels,
                ..Default::default()
            })),
            _alone: alone,
        }
    }

    async fn on() -> Self {
        Self::set(LabelsPreferences {
            enabled: Some(true),
            ..Default::default()
        })
        .await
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
    }
}

fn yes() -> Option<Value> {
    Some(json!({"action": "accept", "content": {"confirm": true}}))
}

#[tokio::test]
async fn a_yes_sends_exactly_the_call_that_was_shown() {
    let _on = Labels::on().await;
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
    let _on = Labels::on().await;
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
    let _on = Labels::on().await;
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
    })
    .await;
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
    })
    .await;
    let run = call("mail::send", yes()).await;
    run.result.expect("sent");
    assert_eq!(run.asked, []);
    assert_eq!(run.labels.report(), None);
}
