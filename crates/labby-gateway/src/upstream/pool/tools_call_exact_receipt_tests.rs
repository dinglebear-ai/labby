use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, ErrorData};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};
use tokio::sync::Notify;

use super::*;
use crate::upstream::pool::testsupport::catalog_pool_with_server;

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

#[derive(Clone)]
struct LocalTool {
    started: Arc<Notify>,
    pending: bool,
}

impl ServerHandler for LocalTool {
    async fn call_tool(
        &self,
        _: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.started.notify_one();
        if self.pending {
            std::future::pending().await
        } else {
            Ok(CallToolResult::success(Vec::new()).into())
        }
    }
}

async fn fixture(pending: bool) -> (Arc<UpstreamPool>, Arc<Source>, Arc<Notify>) {
    let started = Arc::new(Notify::new());
    let pool = catalog_pool_with_server(
        "alpha",
        LocalTool {
            started: Arc::clone(&started),
            pending,
        },
    )
    .await;
    super::tests::set_tool(&pool, "fixture", false).await;
    let source = Arc::new(Source::default());
    let pool = Arc::new((*pool).clone().with_rolling_source(Some(source.clone())));
    (pool, source, started)
}

#[tokio::test]
async fn exact_published_tool_completed_wire_response_does_not_withdraw() {
    let (pool, source, _) = fixture(false).await;
    let generation = pool.published_tool_catalog().await.unwrap().generation();
    let response = pool
        .call_published_tool_exact(
            "alpha",
            "nested/tool",
            generation,
            CallToolRequestParams::new("nested/tool"),
        )
        .await
        .unwrap();
    assert!(matches!(response, CallToolResponse::Complete(_)));
    assert!(!source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn exact_published_tool_dropped_wire_call_withdraws_before_permit_release() {
    let (pool, source, started) = fixture(true).await;
    let generation = pool.published_tool_catalog().await.unwrap().generation();
    let mut call = Box::pin(pool.prepare_published_tool_exact(
        "alpha",
        "nested/tool",
        generation,
        CallToolRequestParams::new("nested/tool"),
    ));
    let in_flight = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::select! {
            () = started.notified() => true,
            _ = &mut call => false,
        }
    })
    .await
    .unwrap();
    assert!(in_flight, "fixture must keep the exact RPC pending");
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    drop(call);
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active_at_withdrawal.load(Ordering::SeqCst), 1);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}
