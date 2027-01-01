#![allow(clippy::panic)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use labby_codemode::{CodeModeInputBroker, CodeModeInputError, CodeModeInputResponses, RunClock};
use rmcp::RoleServer;
use rmcp::ServiceExt as _;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ContentBlock, DetailedTask, GetTaskResult,
    ServerCapabilities, ServerConfig, Task, TaskStatus,
};
use rmcp::service::{ClientServiceExt as _, RequestContext};
use serde_json::json;

use super::super::checked_call_input::call_tool_with_input;
use super::super::logging::UpstreamRequestLog;
use super::super::resource_links::ResourceLinks;
use super::*;

/// Answers every call with a task that goes through `script`.
#[derive(Clone)]
struct Server {
    seen: Arc<Mutex<Vec<String>>>,
    script: Arc<Mutex<VecDeque<Result<TaskPayload, ErrorData>>>>,
    capabilities: ServerCapabilities,
}

impl Server {
    fn note(&self, text: impl Into<String>) {
        self.seen.lock().unwrap().push(text.into());
    }
}

impl rmcp::ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(self.capabilities.clone())
    }

    async fn call_tool(
        &self,
        _params: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let declared = context
            .meta
            .client_capabilities()
            .is_some_and(|capabilities| capabilities.supports_tasks());
        self.note(format!("call tasks={declared}"));
        if !declared {
            return Ok(CallToolResult::success(vec![ContentBlock::text("plain")]).into());
        }
        let task = Task::new(
            "t1",
            TaskStatus::Working,
            "2027-01-01T00:00:00Z",
            "2027-01-01T00:00:00Z",
        )
        .with_poll_interval_ms(1);
        Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        assert_eq!(request.task_id, "t1");
        let mut script = self.script.lock().unwrap();
        // The last step repeats.
        let step = if script.len() > 1 {
            script.pop_front().unwrap()
        } else {
            script.front().cloned().unwrap()
        };
        let task = Task::new(
            "t1",
            TaskStatus::Working,
            "2027-01-01T00:00:00Z",
            "2027-01-01T00:00:00Z",
        )
        .with_poll_interval_ms(1);
        step.map(|payload| GetTaskResult::new(DetailedTask::new(task, payload)))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.note(format!("update {}", json!(request.input_responses)));
        Ok(())
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.note(format!("cancel {}", request.task_id));
        Ok(())
    }
}

struct Person(Arc<Mutex<Vec<String>>>);

impl CodeModeInputBroker for Person {
    fn request_input(
        &self,
        requests: CodeModeInputRequests,
    ) -> BoxFuture<'_, Result<CodeModeInputResponses, CodeModeInputError>> {
        self.0.lock().unwrap().extend(requests.keys().cloned());
        Box::pin(async move {
            Ok(requests
                .into_iter()
                .map(|(key, _)| (key, json!({"action": "accept"})))
                .collect())
        })
    }

    fn client_capabilities(&self) -> Option<Value> {
        Some(json!({"elicitation": {"form": {}}}))
    }
}

struct Ran {
    result: Result<CallToolResult, InputCallError>,
    seen: Vec<String>,
    asked: Vec<String>,
}

fn with_tasks() -> ServerCapabilities {
    ServerCapabilities::builder()
        .enable_tools()
        .enable_tasks()
        .build()
}

async fn run(
    capabilities: ServerCapabilities,
    script: Vec<Result<TaskPayload, ErrorData>>,
    stop_after: Option<Duration>,
) -> Ran {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = Server {
        seen: Arc::clone(&seen),
        script: Arc::new(Mutex::new(script.into())),
        capabilities,
    };
    let (server_transport, client_transport) =
        tokio::io::duplex(super::super::helpers::IN_PROCESS_PEER_BUFFER_BYTES);
    let serving = tokio::spawn(async move {
        let running = server.serve(server_transport).await.unwrap();
        running.waiting().await.ok();
    });
    let client: rmcp::service::RunningService<RoleClient, ()> = ()
        .serve_with_lifecycle(
            client_transport,
            rmcp::service::ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap();
    let pool = UpstreamPool::new();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let input = RunInput::new(
        Arc::new(Person(Arc::clone(&asked))),
        RunClock::new(tokio::time::Instant::now() + Duration::from_secs(60)),
    );
    let call = call_tool_with_input(
        &pool,
        "up",
        client.peer(),
        &ResourceLinks::UNCHANGED,
        CallToolRequestParams::new("slow"),
        None,
        UpstreamRequestLog::tool("up", "slow", false),
        Some((&input, "cm1")),
        None,
        None,
    );
    let result = tokio::time::timeout(stop_after.unwrap_or(Duration::from_secs(20)), call)
        .await
        .unwrap_or(Err(InputCallError::InputUnsupported));
    // An abandoned task is cancelled in the background.
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(client);
    serving.abort();
    Ran {
        result,
        seen: std::mem::take(&mut seen.lock().unwrap()),
        asked: std::mem::take(&mut asked.lock().unwrap()),
    }
}

fn done(is_error: bool) -> TaskPayload {
    let Value::Object(result) =
        json!({"content": [{"type": "text", "text": "done"}], "isError": is_error})
    else {
        unreachable!()
    };
    TaskPayload::Completed { result }
}

fn asks(key: &str) -> TaskPayload {
    let requests = json!({ (key): {
        "method": "elicitation/create",
        "params": {"mode": "form", "message": "Go on?",
            "requestedSchema": {"type": "object", "properties": {}}}
    }});
    TaskPayload::InputRequired {
        input_requests: serde_json::from_value(requests).unwrap(),
    }
}

#[tokio::test]
async fn a_task_is_waited_for_and_gives_an_ordinary_result() {
    let ran = run(
        with_tasks(),
        vec![Ok(TaskPayload::Working), Ok(done(false))],
        None,
    )
    .await;
    assert_eq!(ran.result.unwrap().content.len(), 1);
    assert_eq!(ran.seen, ["call tasks=true"]);
}

#[tokio::test]
async fn a_server_without_the_extension_is_called_as_before() {
    let plain = ServerCapabilities::builder().enable_tools().build();
    let ran = run(plain, vec![Ok(done(false))], None).await;
    assert!(ran.result.is_ok());
    assert_eq!(ran.seen, ["call tasks=false"]);
}

#[tokio::test]
async fn a_question_of_the_task_is_asked_once_and_answered() {
    let script = vec![Ok(asks("q")), Ok(asks("q")), Ok(asks("r")), Ok(done(false))];
    let ran = run(with_tasks(), script, None).await;
    assert!(ran.result.is_ok());
    assert_eq!(ran.asked, ["cm1.t.q", "cm1.t.r"]);
    let answer = |key: &str| format!("update {}", json!({ (key): {"action": "accept"} }));
    assert_eq!(
        ran.seen,
        [
            "call tasks=true".to_owned(),
            answer("q"),
            answer("q"),
            answer("r")
        ]
    );
}

#[tokio::test]
async fn an_abandoned_task_is_cancelled() {
    let stop = Some(Duration::from_millis(400));
    let ran = run(with_tasks(), vec![Ok(TaskPayload::Working)], stop).await;
    assert!(ran.result.is_err());
    assert_eq!(ran.seen, ["call tasks=true", "cancel t1"]);
}

#[tokio::test]
async fn failures_keep_their_meaning_and_never_repeat_the_call() {
    let ran = run(with_tasks(), vec![Ok(done(true))], None).await;
    assert_eq!(ran.result.unwrap().is_error, Some(true));

    let Value::Object(error) = json!({"code": -32603, "message": "broke"}) else {
        unreachable!()
    };
    let ran = run(with_tasks(), vec![Ok(TaskPayload::Failed { error })], None).await;
    let CapabilityCallError::Mcp { data, .. } = after_task(ran.result) else {
        panic!("not the error of the task")
    };
    assert_eq!(data.message, "broke");

    let gone = Err(ErrorData::invalid_params("task not found", None));
    let ran = run(with_tasks(), vec![gone], None).await;
    let CapabilityCallError::Protocol { message } = after_task(ran.result) else {
        panic!("not a lost task")
    };
    assert!(message.contains("may have run"), "{message}");
    assert_eq!(ran.seen[0], "call tasks=true");
    assert!(!ran.seen[1..].iter().any(|seen| seen.starts_with("call")));
}

/// The failure of a call that the server had taken as a task.
fn after_task(result: Result<CallToolResult, InputCallError>) -> CapabilityCallError {
    match result {
        Err(InputCallError::AfterTask(error)) => match *error {
            InputCallError::Capability(error) => error,
            error => panic!("{error:?}"),
        },
        result => panic!("{result:?}"),
    }
}

#[tokio::test]
async fn an_error_that_says_nothing_about_the_task_is_no_end() {
    let busy = Err(ErrorData::internal_error("slow down", None));
    let ran = run(with_tasks(), vec![busy, Ok(done(false))], None).await;
    assert!(ran.result.is_ok());
    assert_eq!(ran.seen, ["call tasks=true"]);
}

#[test]
fn polls_follow_the_server_within_bounds() {
    assert_eq!(poll_interval(None), DEFAULT_POLL);
    assert_eq!(poll_interval(Some(0)), MIN_POLL);
    assert_eq!(poll_interval(Some(3_000)), Duration::from_secs(3));
    assert_eq!(poll_interval(Some(3_600_000)), MAX_POLL);
}
