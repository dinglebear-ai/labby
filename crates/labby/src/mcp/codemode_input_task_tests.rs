//! Task-path tests: a Code Mode run that asks for input is promoted at once
//! and its prompt is answered through `tasks/update`.

use std::time::Duration;

use rmcp::model::{CallToolResponse, CallToolResult, GetTaskParams, TaskStatus, UpdateTaskParams};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::InputAsk;
use crate::mcp::codemode_input_inline::InlineInput;
use crate::mcp::server::LabMcpServer;
use crate::mcp::tasks_test_support::{context, server_fixture};
use labby_codemode::CodeModeInputRequests;

type Running = rmcp::service::RunningService<RoleServer, LabMcpServer>;

async fn status(running: &Running, ctx: RequestContext<RoleServer>, id: &str) -> TaskStatus {
    running
        .service()
        .get_task(GetTaskParams::new(id), ctx)
        .await
        .unwrap()
        .task
        .status()
}

#[tokio::test(start_paused = true)]
async fn asking_run_is_promoted_and_answered_through_tasks_update() {
    let (_directory, server, _store, owner) = server_fixture().await;
    let (transport, client) = tokio::io::duplex(4096);
    std::mem::forget(client);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let looks = || context(running.peer().clone(), &owner, true);
    let ctx = || {
        let mut context = looks();
        let mut capabilities = context.meta.client_capabilities().unwrap_or_default();
        capabilities.elicitation = Some(Default::default());
        context.meta.set_client_capabilities(capabilities);
        context
    };

    let (asks_tx, asks) = mpsc::channel(4);
    let run = async move {
        let (reply, answer) = oneshot::channel();
        let mut requests = CodeModeInputRequests::new();
        requests.insert(
            "cm1.r1.confirm".into(),
            json!({"method": "elicitation/create", "params": {"mode": "form",
                "message": "Proceed?", "requestedSchema": {"type": "object",
                "properties": {"ok": {"type": "boolean"}}}}}),
        );
        asks_tx.send(InputAsk { requests, reply }).await.unwrap();
        let answers = answer.await.unwrap().unwrap();
        Ok(CallToolResult::structured(
            json!({"answer": answers["cm1.r1.confirm"]}),
        ))
    };
    let input = InlineInput {
        asks,
        first: None,
        owner: String::new(),
        binding: String::new(),
        wait: Duration::from_secs(60),
        progress: Default::default(),
        outside: std::sync::Arc::default(),
        record: None,
    };
    // The promotion window is long: the ask alone must promote the run.
    let response = running
        .service()
        .complete_or_promote_to_task(
            &ctx(),
            CancellationToken::new(),
            Duration::from_secs(600),
            run,
            Some(input),
            None,
        )
        .await
        .unwrap();
    let CallToolResponse::Task(created) = response else {
        panic!("an asking run must become a task, got {response:?}");
    };
    let id = created.task.task_id;

    let mut seen = status(&running, ctx(), &id).await;
    for _ in 0..50 {
        if seen == TaskStatus::InputRequired {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        seen = status(&running, ctx(), &id).await;
    }
    assert_eq!(seen, TaskStatus::InputRequired);
    // An app that did not say it can answer is not shown the question, and the
    // run goes on waiting for one that can.
    let refused = running
        .service()
        .get_task(GetTaskParams::new(&id), looks())
        .await
        .unwrap_err();
    assert_eq!(
        refused.code,
        rmcp::model::ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY
    );
    assert_eq!(
        status(&running, ctx(), &id).await,
        TaskStatus::InputRequired
    );

    let mut answers = rmcp::model::InputResponses::new();
    answers.insert(
        "cm1.r1.confirm".into(),
        json!({"action": "accept", "content": {"ok": true}}),
    );
    running
        .service()
        .update_task(UpdateTaskParams::new(&id, answers), ctx())
        .await
        .unwrap();
    for _ in 0..50 {
        seen = status(&running, ctx(), &id).await;
        if seen == TaskStatus::Completed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(seen, TaskStatus::Completed);
    running.cancel().await.unwrap();
}
