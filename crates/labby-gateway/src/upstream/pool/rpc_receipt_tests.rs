use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rmcp::model::{CallToolResponse, CallToolResult, CreateTaskResult, Task, TaskStatus};
use tokio_util::sync::CancellationToken;

use super::*;

#[derive(Default)]
struct Source {
    active: Arc<AtomicUsize>,
    unknown: AtomicBool,
    active_at_withdrawal: AtomicUsize,
}

struct Lease(Arc<AtomicUsize>);
impl labby_runtime::RuntimeDrainLease for Lease {}
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl labby_runtime::RuntimeDrainSource for Source {
    fn enter(&self) -> Option<Arc<dyn labby_runtime::RuntimeDrainLease>> {
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(Arc::clone(&self.active))))
    }

    fn mark_accounted(&self) -> bool {
        false
    }

    fn mark_unknown(&self) {
        self.active_at_withdrawal
            .store(self.active.load(Ordering::SeqCst), Ordering::SeqCst);
        self.unknown.store(true, Ordering::SeqCst);
    }
}

async fn invoke<R: 'static>(
    pool: &UpstreamPool,
    future: impl Future<Output = Result<R, rmcp::ServiceError>>,
    cancel: Option<&CancellationToken>,
) -> Result<RawCallOutcome<R>, CapabilityCallError> {
    let acquired = pool
        .acquire_upstream_call_permit_observed("fixture")
        .await
        .unwrap();
    poll_rpc_after_admission(
        pool,
        acquired,
        Duration::from_secs(10),
        "fixture",
        UpstreamRequestLog::tool("fixture", "tool", false),
        Instant::now(),
        future,
        None,
        cancel,
    )
    .await
}

#[tokio::test]
async fn complete_response_and_pre_poll_cancellation_leave_no_new_uncertainty() {
    let source = Arc::new(Source::default());
    let pool = UpstreamPool::new().with_rolling_source(Some(source.clone()));
    let result = invoke(
        &pool,
        async {
            Ok(CallToolResponse::Complete(CallToolResult::success(
                Vec::new(),
            )))
        },
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        result,
        RawCallOutcome::Ok(CallToolResponse::Complete(_))
    ));
    assert!(!source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = invoke(
        &pool,
        std::future::pending::<Result<CallToolResponse, rmcp::ServiceError>>(),
        Some(&cancel),
    )
    .await
    .unwrap();
    assert!(matches!(result, RawCallOutcome::Cancelled));
    assert!(!source.unknown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn task_promotion_and_transport_failure_withdraw_before_admission_releases() {
    for result in [
        Ok(CallToolResponse::Task(CreateTaskResult::new(Task::new(
            "fixture-task",
            TaskStatus::Working,
            "2026-07-31T00:00:00Z",
            "2026-07-31T00:00:00Z",
        )))),
        Err(rmcp::ServiceError::UnexpectedResponse),
    ] {
        let source = Arc::new(Source::default());
        let pool = UpstreamPool::new().with_rolling_source(Some(source.clone()));
        let _outcome = invoke(&pool, async { result }, None).await.unwrap();
        assert!(source.unknown.load(Ordering::SeqCst));
        assert_eq!(source.active_at_withdrawal.load(Ordering::SeqCst), 1);
        assert_eq!(source.active.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn dropping_a_polled_future_withdraws_before_permit_release() {
    let source = Arc::new(Source::default());
    let pool = UpstreamPool::new().with_rolling_source(Some(source.clone()));
    let mut call = Box::pin(invoke(
        &pool,
        std::future::pending::<Result<CallToolResponse, rmcp::ServiceError>>(),
        None,
    ));
    assert!(matches!(
        futures::poll!(call.as_mut()),
        std::task::Poll::Pending
    ));
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    drop(call);
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active_at_withdrawal.load(Ordering::SeqCst), 1);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn valid_mcp_error_is_an_answer_but_cancel_after_poll_is_unknown() {
    let source = Arc::new(Source::default());
    let pool = UpstreamPool::new().with_rolling_source(Some(source.clone()));
    let answered = invoke(
        &pool,
        async {
            Err::<CallToolResponse, _>(rmcp::ServiceError::McpError(rmcp::model::ErrorData::new(
                rmcp::model::ErrorCode::INTERNAL_ERROR,
                "fixture",
                None,
            )))
        },
        None,
    )
    .await
    .unwrap();
    assert!(matches!(answered, RawCallOutcome::UpstreamError(_)));
    assert!(!source.unknown.load(Ordering::SeqCst));

    let cancel = CancellationToken::new();
    let mut call = Box::pin(invoke(
        &pool,
        std::future::pending::<Result<CallToolResponse, rmcp::ServiceError>>(),
        Some(&cancel),
    ));
    assert!(matches!(
        futures::poll!(call.as_mut()),
        std::task::Poll::Pending
    ));
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    cancel.cancel();
    assert!(matches!(call.await.unwrap(), RawCallOutcome::Cancelled));
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active_at_withdrawal.load(Ordering::SeqCst), 1);
}
