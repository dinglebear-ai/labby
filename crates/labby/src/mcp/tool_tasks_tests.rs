use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
use crate::mcp::tasks_test_support::{context, server_fixture};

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

/// The same subject, issuer and actor, through another verified credential.
fn as_credential(
    mut context: RequestContext<RoleServer>,
    credential: &str,
) -> RequestContext<RoleServer> {
    let identity = labby_auth::VerifiedIdentity::local_credential(
        labby_auth::Authenticator::StaticBearer,
        credential,
    )
    .expect("static bearer identity");
    context
        .extensions
        .get_mut::<axum::http::request::Parts>()
        .unwrap()
        .extensions
        .insert(identity);
    context
}

fn ok(value: u64) -> CallToolResult {
    CallToolResult::structured(json!({"value": value}))
}

async fn slow(value: u64) -> Result<CallToolResult, rmcp::ErrorData> {
    tokio::time::sleep(CODEMODE_TASK_AFTER * 3).await;
    Ok(ok(value))
}

#[tokio::test]
async fn tasks_capability_is_available_without_an_upstream_pool() {
    let (_directory, server, _, _) = server_fixture().await;
    assert!(server.get_info().capabilities.supports_tasks());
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
        .complete_or_promote_to_task(
            &ctx,
            CancellationToken::new(),
            CODEMODE_TASK_AFTER,
            async { Ok(ok(1)) },
            None,
            None,
        )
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
            None,
            None,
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
    // Another credential of the same principal is another owner.
    let other_credential = || as_credential(ctx(), "static-bearer:secondary");
    let denied = running
        .service()
        .get_task(GetTaskParams::new(&id), other_credential())
        .await
        .unwrap_err();
    assert_eq!(denied.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    let denied = running
        .service()
        .cancel_task(CancelTaskParams::new(&id), other_credential())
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
        .complete_or_promote_to_task(&ctx(), cancel, CODEMODE_TASK_AFTER, run, None, None)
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
    tokio::time::sleep(Duration::from_millis(10)).await;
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
    // Real time on purpose: this fixture's run touches blocking I/O, which
    // paused time would skip past, promoting a run that is not slow.
    let mut results = Vec::new();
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
        let CallToolResponse::Complete(result) = response else {
            panic!("{response:?}")
        };
        results.push(result);
    }
    assert_eq!(
        results[0], results[1],
        "opt-in must not change a fast result"
    );
    let text = serde_json::to_string(&results[0]).unwrap();
    assert!(text.contains("codemode is not enabled"), "{text}");
    running.cancel().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn tool_task_runs_keep_inline_usage_attribution() {
    use labby_runtime::usage_actor::{UsageAttribution, attribution, scope_attributed};
    let (_directory, server, _store, owner) = server_fixture().await;
    let (transport, _client) = tokio::io::duplex(4096);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let ctx = context(running.peer().clone(), &owner, true);
    let expected = UsageAttribution::inbound(Some("sub:verified".into()), "mcp", None);
    for delay in [Duration::ZERO, CODEMODE_TASK_AFTER * 2] {
        let seen = Arc::new(Mutex::new(None));
        let run = {
            let seen = Arc::clone(&seen);
            async move {
                tokio::time::sleep(delay).await;
                *seen.lock().unwrap() = Some(attribution());
                Ok(ok(0))
            }
        };
        scope_attributed(
            expected.clone(),
            running.service().complete_or_promote_to_task(
                &ctx,
                CancellationToken::new(),
                CODEMODE_TASK_AFTER,
                run,
                None,
                None,
            ),
        )
        .await
        .unwrap();
        tokio::time::sleep(CODEMODE_TASK_AFTER * 2).await;
        assert_eq!(
            *seen.lock().unwrap(),
            Some(Some(expected.clone())),
            "{delay:?}"
        );
    }
    running.cancel().await.unwrap();
}

/// stateless HTTP tears the relay session down when the response is sent;
/// a promoted run must outlive that and stay readable.
#[cfg(feature = "gateway")]
#[tokio::test(start_paused = true)]
async fn tool_task_survives_stateless_relay_teardown() {
    let (_directory, server, _store, owner) = server_fixture().await;
    let (transport, _client) = tokio::io::duplex(4096);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let ctx = || context(running.peer().clone(), &owner, true);
    let CallToolResponse::Task(created) = running
        .service()
        .complete_or_promote_to_task(
            &ctx(),
            CancellationToken::new(),
            CODEMODE_TASK_AFTER,
            slow(9),
            None,
            None,
        )
        .await
        .unwrap()
    else {
        panic!("slow run must become a task")
    };
    running.service().finish_stateless_relay_session().await;
    tokio::time::sleep(CODEMODE_TASK_AFTER * 3).await;
    let done = running
        .service()
        .get_task(GetTaskParams::new(&created.task.task_id), ctx())
        .await
        .unwrap();
    assert_eq!(done.task.status(), TaskStatus::Completed);
    assert_eq!(
        serde_json::to_value(&done).unwrap()["result"],
        serde_json::to_value(ok(9)).unwrap()
    );
    running.cancel().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn tool_task_unauthenticated_stateless_http_run_stays_inline() {
    let (_directory, mut server, _store, owner) = server_fixture().await;
    server.transport_label = "http";
    let (transport, _client) = tokio::io::duplex(4096);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let mut ctx = context(running.peer().clone(), &owner, true);
    ctx.extensions
        .get_mut::<axum::http::request::Parts>()
        .unwrap()
        .extensions
        .remove::<labby_auth::auth_context::AuthContext>();
    // No caller binding a later tasks/get could prove: the slow run completes inline.
    let response = running
        .service()
        .complete_or_promote_to_task(
            &ctx,
            CancellationToken::new(),
            CODEMODE_TASK_AFTER,
            slow(9),
            None,
            None,
        )
        .await
        .unwrap();
    let CallToolResponse::Complete(result) = response else {
        panic!("an unauthenticated stateless HTTP run must not become an unreadable task")
    };
    assert_eq!(result, ok(9));
    running.cancel().await.unwrap();
}

type Running = rmcp::service::RunningService<RoleServer, crate::mcp::server::LabMcpServer>;

async fn serve() -> (tempfile::TempDir, Running, labby_auth::VerifiedIdentity) {
    let (directory, server, _store, owner) = server_fixture().await;
    let (transport, client) = tokio::io::duplex(4096);
    std::mem::forget(client);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    (directory, running, owner)
}

async fn promote(
    running: &Running,
    ctx: &RequestContext<RoleServer>,
    cancel: CancellationToken,
    run: impl Future<Output = Result<CallToolResult, rmcp::ErrorData>> + Send + 'static,
) -> CallToolResponse {
    running
        .service()
        .complete_or_promote_to_task(ctx, cancel, CODEMODE_TASK_AFTER, run, None, None)
        .await
        .unwrap()
}

fn task_id(response: CallToolResponse) -> String {
    let CallToolResponse::Task(created) = response else {
        panic!("slow run must become a task, got {response:?}")
    };
    created.task.task_id
}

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
async fn tool_task_failed_and_panicking_runs_report_failure() {
    let (_directory, running, owner) = serve().await;
    let ctx = || context(running.peer().clone(), &owner, true);
    // A fast failure is returned inline, exactly as without tasks.
    let fast = running
        .service()
        .complete_or_promote_to_task(
            &ctx(),
            CancellationToken::new(),
            CODEMODE_TASK_AFTER,
            async { Err(rmcp::ErrorData::internal_error("boom", None)) },
            None,
            None,
        )
        .await;
    assert!(fast.is_err());
    let slow_error = task_id(
        promote(&running, &ctx(), CancellationToken::new(), async {
            tokio::time::sleep(CODEMODE_TASK_AFTER * 2).await;
            Err(rmcp::ErrorData::internal_error("boom", None))
        })
        .await,
    );
    let slow_panic = task_id(
        promote(&running, &ctx(), CancellationToken::new(), async {
            tokio::time::sleep(CODEMODE_TASK_AFTER * 2).await;
            panic!("run panicked")
        })
        .await,
    );
    tokio::time::sleep(CODEMODE_TASK_AFTER * 3).await;
    for id in [slow_error, slow_panic] {
        assert_eq!(
            status(&running, ctx(), &id).await,
            TaskStatus::Failed,
            "{id}"
        );
    }
    running.cancel().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn tool_task_request_cancel_before_promotion_cancels_run() {
    let (_directory, running, owner) = serve().await;
    let ctx = context(running.peer().clone(), &owner, true);
    let cancel = CancellationToken::new();
    let observed = Arc::new(AtomicBool::new(false));
    let run = {
        let (cancel, observed) = (cancel.clone(), Arc::clone(&observed));
        async move {
            cancel.cancelled().await;
            observed.store(true, Ordering::SeqCst);
            Ok(ok(0))
        }
    };
    let request_ct = ctx.ct.clone();
    tokio::spawn(async move {
        tokio::time::sleep(CODEMODE_TASK_AFTER / 2).await;
        request_ct.cancel();
    });
    let response = promote(&running, &ctx, cancel, run).await;
    assert!(
        matches!(response, CallToolResponse::Complete(_)),
        "{response:?}"
    );
    assert!(observed.load(Ordering::SeqCst));
    assert_eq!(running.service().route_runtime.tool_tasks.owner_count(), 0);
    running.cancel().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn tool_task_cancel_after_completion_is_rejected_and_update_is_accepted() {
    let (_directory, running, owner) = serve().await;
    let ctx = || context(running.peer().clone(), &owner, true);
    let id = task_id(promote(&running, &ctx(), CancellationToken::new(), slow(1)).await);
    // Answers for keys the task never asked for are ignored, per the Tasks
    // extension; the owner check still applies.
    let mut stray = rmcp::model::InputResponses::new();
    stray.insert("unknown".into(), serde_json::json!({"action": "accept"}));
    running
        .service()
        .update_task(rmcp::model::UpdateTaskParams::new(&id, stray), ctx())
        .await
        .expect("owner may update its task");
    tokio::time::sleep(CODEMODE_TASK_AFTER * 3).await;
    assert_eq!(status(&running, ctx(), &id).await, TaskStatus::Completed);
    let cancel = running
        .service()
        .cancel_task(CancelTaskParams::new(&id), ctx())
        .await
        .unwrap_err();
    assert!(cancel.message.contains("already terminal"), "{cancel:?}");
    running.cancel().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn tool_task_advertises_ttl_and_cancels_the_run_when_rmcp_drops_it() {
    let (_directory, running, owner) = serve().await;
    let ctx = || context(running.peer().clone(), &owner, true);
    let cancel = CancellationToken::new();
    let response = promote(&running, &ctx(), cancel.clone(), async {
        std::future::pending::<()>().await;
        Ok(ok(0))
    })
    .await;
    let CallToolResponse::Task(created) = response else {
        panic!("slow run must become a task")
    };
    assert_eq!(created.task.ttl_ms, Some(super::TOOL_TASK_TTL_MS));
    assert!(!cancel.is_cancelled());
    // TTL expiry and shutdown both abort rmcp's task; the run must not leak.
    running
        .service()
        .route_runtime
        .tool_tasks
        .manager
        .shutdown();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(cancel.is_cancelled());
    running.cancel().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn tool_task_per_owner_cap_keeps_extra_runs_inline() {
    let (_directory, running, owner) = serve().await;
    let ctx = || context(running.peer().clone(), &owner, true);
    let pending = || async {
        std::future::pending::<()>().await;
        Ok(ok(0))
    };
    for _ in 0..super::MAX_TOOL_TASKS_PER_OWNER {
        task_id(promote(&running, &ctx(), CancellationToken::new(), pending()).await);
    }
    let inline = promote(&running, &ctx(), CancellationToken::new(), slow(5)).await;
    let CallToolResponse::Complete(result) = inline else {
        panic!("over the cap the run stays inline, got {inline:?}")
    };
    assert_eq!(result, ok(5));
    let other = as_subject(ctx(), "other-subject");
    task_id(promote(&running, &other, CancellationToken::new(), pending()).await);
    running.cancel().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn tool_task_over_cap_inline_run_still_follows_request_cancellation() {
    let (_directory, running, owner) = serve().await;
    let ctx = || context(running.peer().clone(), &owner, true);
    let pending = || async {
        std::future::pending::<()>().await;
        Ok(ok(0))
    };
    for _ in 0..super::MAX_TOOL_TASKS_PER_OWNER {
        task_id(promote(&running, &ctx(), CancellationToken::new(), pending()).await);
    }
    // Over the cap the run stays inline; cancelling the request must still reach it.
    let over = ctx();
    let request = over.ct.clone();
    let cancel = CancellationToken::new();
    let seen = cancel.clone();
    let run = async move {
        seen.cancelled().await;
        Ok(ok(9))
    };
    let stop = tokio::spawn(async move {
        tokio::time::sleep(CODEMODE_TASK_AFTER * 3).await;
        request.cancel();
    });
    let response = promote(&running, &over, cancel.clone(), run).await;
    stop.await.unwrap();
    assert!(
        cancel.is_cancelled(),
        "the request's cancellation reached the run"
    );
    let CallToolResponse::Complete(result) = response else {
        panic!("over the cap the run stays inline, got {response:?}")
    };
    assert_eq!(result, ok(9));
    running.cancel().await.unwrap();
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn tool_task_run_context_detaches_upstream_cancellation_from_the_request() {
    let (_directory, running, owner) = serve().await;
    let mut ctx = context(running.peer().clone(), &owner, true);
    ctx.extensions
        .insert(crate::mcp::server::LabRequestCancellation::detached(
            ctx.ct.child_token(),
        ));
    let cancel = CancellationToken::new();
    let run_ctx = super::run_context(&ctx, &cancel);
    ctx.ct.cancel();
    let upstream = crate::mcp::call_tool_upstream::request_cancellation_token(&run_ctx);
    assert!(!upstream.is_cancelled() && !run_ctx.ct.is_cancelled());
    cancel.cancel();
    assert!(upstream.is_cancelled() && run_ctx.ct.is_cancelled());
    running.cancel().await.unwrap();
}

#[cfg(feature = "gateway")]
#[tokio::test(start_paused = true)]
async fn tool_task_promotion_rechecks_caller_authority() {
    let (_directory, running, owner) = serve().await;
    let mut ctx = context(running.peer().clone(), &owner, true);
    // The project transport binding is no longer usable when promotion is due.
    ctx.extensions
        .get_mut::<axum::http::request::Parts>()
        .unwrap()
        .extensions
        .insert(crate::mcp::bound_access::ProjectAccessObservation::Unavailable);
    let cancel = CancellationToken::new();
    let observed = Arc::new(AtomicBool::new(false));
    let run = {
        let (cancel, observed) = (cancel.clone(), Arc::clone(&observed));
        async move {
            cancel.cancelled().await;
            observed.store(true, Ordering::SeqCst);
            Ok(ok(0))
        }
    };
    let CallToolResponse::Complete(result) = promote(&running, &ctx, cancel, run).await else {
        panic!("a caller whose authority lapsed must not get a task handle")
    };
    assert_eq!(result.is_error, Some(true));
    assert!(
        serde_json::to_string(&result)
            .unwrap()
            .contains("forbidden")
    );
    assert!(observed.load(Ordering::SeqCst));
    assert_eq!(running.service().route_runtime.tool_tasks.owner_count(), 0);
    running.cancel().await.unwrap();
}
