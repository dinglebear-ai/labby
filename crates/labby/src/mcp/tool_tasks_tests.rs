use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, GetTaskParams,
    TaskStatus,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::CODEMODE_TASK_AFTER;
use crate::mcp::native_tasks::tests::{context, server_fixture};

fn as_subject(mut context: RequestContext<RoleServer>, sub: &str) -> RequestContext<RoleServer> {
    let parts = context
        .extensions
        .get_mut::<axum::http::request::Parts>()
        .unwrap();
    parts
        .extensions
        .get_mut::<labby_auth::auth_context::AuthContext>()
        .unwrap()
        .sub = sub.into();
    context
}

fn ok(value: u64) -> CallToolResult {
    CallToolResult::structured(json!({"value": value}))
}

async fn slow(value: u64) -> Result<CallToolResult, rmcp::ErrorData> {
    tokio::time::sleep(CODEMODE_TASK_AFTER * 3).await;
    Ok(ok(value))
}

#[tokio::test(start_paused = true)]
async fn tool_task_fast_run_stays_complete() {
    let (_directory, server, _store, owner) = server_fixture().await;
    let (transport, _client) = tokio::io::duplex(4096);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let ctx = context(running.peer().clone(), &owner, true);
    let response = running
        .service()
        .complete_or_promote_to_task(&ctx, CancellationToken::new(), CODEMODE_TASK_AFTER, async {
            Ok(ok(1))
        })
        .await
        .unwrap();
    let CallToolResponse::Complete(result) = response else {
        panic!("fast run must complete inline")
    };
    assert_eq!(result, ok(1));
    running.cancel().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn tool_task_slow_run_becomes_task_and_completes_with_same_result() {
    let (_directory, server, _store, owner) = server_fixture().await;
    let (transport, _client) = tokio::io::duplex(4096);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let ctx = || context(running.peer().clone(), &owner, true);
    let response = running
        .service()
        .complete_or_promote_to_task(
            &ctx(),
            CancellationToken::new(),
            CODEMODE_TASK_AFTER,
            slow(7),
        )
        .await
        .unwrap();
    let CallToolResponse::Task(created) = response else {
        panic!("slow run must become a task")
    };
    let id = created.task.task_id.clone();
    assert!(id.starts_with(super::TOOL_TASK_PREFIX));
    let working = running
        .service()
        .get_task(GetTaskParams::new(&id), ctx())
        .await
        .unwrap();
    assert_eq!(working.task.status(), TaskStatus::Working);

    let stranger = || as_subject(ctx(), "stranger-subject");
    let denied = running
        .service()
        .get_task(GetTaskParams::new(&id), stranger())
        .await
        .unwrap_err();
    assert_eq!(denied.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    let denied = running
        .service()
        .cancel_task(CancelTaskParams::new(&id), stranger())
        .await
        .unwrap_err();
    assert_eq!(denied.code, rmcp::model::ErrorCode::INVALID_PARAMS);

    tokio::time::sleep(CODEMODE_TASK_AFTER * 3).await;
    let done = running
        .service()
        .get_task(GetTaskParams::new(&id), ctx())
        .await
        .unwrap();
    assert_eq!(done.task.status(), TaskStatus::Completed);
    let expected = serde_json::to_value(ok(7)).unwrap();
    assert_eq!(
        serde_json::to_value(&done).unwrap()["result"],
        expected,
        "{done:?}"
    );
    running.cancel().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn tool_task_owner_cancel_stops_the_run() {
    let (_directory, server, _store, owner) = server_fixture().await;
    let (transport, _client) = tokio::io::duplex(4096);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let ctx = || context(running.peer().clone(), &owner, true);
    let cancel = CancellationToken::new();
    let observed = Arc::new(AtomicBool::new(false));
    let run = {
        let cancel = cancel.clone();
        let observed = Arc::clone(&observed);
        async move {
            tokio::select! {
                () = cancel.cancelled() => observed.store(true, Ordering::SeqCst),
                () = tokio::time::sleep(Duration::from_secs(3600)) => {}
            }
            Ok(ok(0))
        }
    };
    let CallToolResponse::Task(created) = running
        .service()
        .complete_or_promote_to_task(&ctx(), cancel, CODEMODE_TASK_AFTER, run)
        .await
        .unwrap()
    else {
        panic!("slow run must become a task")
    };
    running
        .service()
        .cancel_task(CancelTaskParams::new(&created.task.task_id), ctx())
        .await
        .unwrap();
    tokio::task::yield_now().await;
    assert!(observed.load(Ordering::SeqCst));
    let cancelled = running
        .service()
        .get_task(GetTaskParams::new(&created.task.task_id), ctx())
        .await
        .unwrap();
    assert_eq!(cancelled.task.status(), TaskStatus::Cancelled);
    running.cancel().await.unwrap();
}

/// The real `codemode` entrypoint: opted-in and non-opted-in calls that end
/// quickly (no Code Mode host here) both stay ordinary complete results.
#[tokio::test]
async fn tool_task_codemode_entrypoint_completes_inline_when_fast_or_not_opted_in() {
    let (_directory, server, _store, owner) = server_fixture().await;
    let (transport, _client) = tokio::io::duplex(4096);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    for tasks in [true, false] {
        let response = running
            .service()
            .call_tool(
                CallToolRequestParams::new("codemode")
                    .with_arguments(json!({"code":"async () => 1"}).as_object().unwrap().clone()),
                context(running.peer().clone(), &owner, tasks),
            )
            .await
            .unwrap();
        assert!(
            matches!(response, CallToolResponse::Complete(_)),
            "{response:?}"
        );
    }
    running.cancel().await.unwrap();
}
