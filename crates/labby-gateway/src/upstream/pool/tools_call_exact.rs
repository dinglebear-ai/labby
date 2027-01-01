//! Exact publication-bound regular Tool calls.
//!
//! The protected Project tools/call handler uses this kernel for freshness checks:
//! it does not authorize AssetUse/admin/destructive execution or perform
//! elicitation. Usage telemetry is scheduled only after exact checked apply and
//! remains unattributed for this regular pool path. SEP-2243 recovery treats
//! rmcp's peer-object schema cache only as a non-authoritative transport hint.
#![allow(dead_code)]
#![allow(
    clippy::items_after_test_module,
    reason = "the focused exact-kernel fixtures stay adjacent to the public error contract"
)]

use tokio::time::Instant;

use rmcp::model::{CallToolRequestParams, CallToolResponse, ErrorData};

use super::capability_call::bound_upstream_service_error;
use super::helpers::{estimate_call_tool_response_size, max_response_bytes};
use super::logging::UpstreamRequestLog;
use super::usage_record::{answered_outcome, record_usage_call, record_usage_call_with_response};
use super::{ToolCatalogGeneration, UpstreamPool};
use crate::upstream::types::UpstreamCapability;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ExactToolCallError {
    #[error("published tool target is unavailable")]
    Unavailable,
    #[error("tool publication changed after dispatch")]
    AuthorityChanged,
    #[error("published tool call queue is unavailable")]
    QueueUnavailable,
    #[error("upstream tool returned an MCP error")]
    Mcp(ErrorData),
    #[error("upstream tool transport failed")]
    Transport,
    #[error("upstream tool protocol failed")]
    Protocol,
    #[error("upstream tool call timed out")]
    Timeout,
    #[error("upstream tool call was cancelled")]
    Cancelled,
    #[error("upstream tool input-required rounds were exceeded")]
    InputRequiredRoundsExceeded,
    #[error("upstream tool call failed")]
    Other,
    #[error("upstream tool response is too large")]
    TooLarge,
}

#[cfg(test)]
#[allow(
    clippy::disallowed_methods,
    clippy::panic,
    reason = "exact-kernel tests construct upstream-owned Tool descriptors directly"
)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use rmcp::model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, CreateTaskResult,
        ElicitRequest, ElicitRequestParams, ElicitationSchema, ErrorData, InputRequest,
        InputRequests, InputRequiredResult, ListToolsResult, PaginatedRequestParams,
        PrimitiveSchemaDefinition, RequestMetaObject, Task, TaskStatus, Tool,
    };
    use rmcp::service::RequestContext;
    use rmcp::{RoleServer, ServerHandler};
    use tokio::sync::{Mutex, Notify};

    use super::{
        ExactToolCallError, HeaderRecoveryFacts, PreparedExactToolCall, PreparedOutcome,
        UpstreamPool,
    };
    use crate::upstream::pool::testsupport::catalog_pool_with_server;
    use crate::upstream::types::UpstreamTool;

    #[derive(Clone)]
    struct InspectingToolServer {
        calls: Arc<AtomicUsize>,
        received: Arc<Mutex<Vec<(CallToolRequestParams, RequestMetaObject)>>>,
        error: Option<ErrorData>,
    }

    impl ServerHandler for InspectingToolServer {
        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            context: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.received.lock().await.push((request, context.meta));
            if let Some(error) = &self.error {
                return Err(error.clone());
            }
            Ok(CallToolResult::success(vec![ContentBlock::text("exact")]).into())
        }
    }

    #[derive(Clone)]
    struct DelayedToolServer {
        started: Arc<Notify>,
        release: Arc<Notify>,
        fail: bool,
    }

    impl ServerHandler for DelayedToolServer {
        async fn call_tool(
            &self,
            _: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            self.started.notify_one();
            self.release.notified().await;
            if self.fail {
                Err(ErrorData::internal_error(
                    "private delayed tool failure",
                    None,
                ))
            } else {
                Ok(CallToolResult::success(vec![ContentBlock::text("delayed")]).into())
            }
        }
    }

    #[derive(Clone)]
    struct SlowToolServer {
        calls: Arc<AtomicUsize>,
        delay: Duration,
        started: Option<Arc<Notify>>,
    }

    impl ServerHandler for SlowToolServer {
        async fn call_tool(
            &self,
            _: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(started) = &self.started {
                started.notify_one();
            }
            tokio::time::sleep(self.delay).await;
            Ok(CallToolResult::success(vec![ContentBlock::text("slow")]).into())
        }
    }

    #[derive(Clone)]
    struct HeaderMismatchToolServer {
        calls: Arc<AtomicUsize>,
        lists: Arc<AtomicUsize>,
    }

    #[derive(Clone)]
    struct RecoveringHeaderToolServer {
        calls: Arc<AtomicUsize>,
        lists: Arc<AtomicUsize>,
        refreshed: Arc<AtomicBool>,
    }

    #[derive(Clone)]
    struct FailingRefreshToolServer {
        calls: Arc<AtomicUsize>,
        lists: Arc<AtomicUsize>,
    }

    #[derive(Clone)]
    struct DelayedRefreshToolServer {
        calls: Arc<AtomicUsize>,
        started: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[derive(Clone)]
    struct DelayedRetryToolServer {
        calls: Arc<AtomicUsize>,
        retry_started: Arc<Notify>,
        retry_release: Arc<Notify>,
    }

    impl ServerHandler for DelayedRetryToolServer {
        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            Ok(ListToolsResult::with_all_items(Vec::new()))
        }

        async fn call_tool(
            &self,
            _: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(ErrorData::new(
                    rmcp::model::ErrorCode::HEADER_MISMATCH,
                    "stale headers",
                    None,
                ))
            } else {
                self.retry_started.notify_one();
                self.retry_release.notified().await;
                Ok(CallToolResult::success(vec![ContentBlock::text("retry")]).into())
            }
        }
    }

    impl ServerHandler for DelayedRefreshToolServer {
        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            self.started.notify_one();
            self.release.notified().await;
            Ok(ListToolsResult::with_all_items(Vec::new()))
        }

        async fn call_tool(
            &self,
            _: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(ErrorData::new(
                rmcp::model::ErrorCode::HEADER_MISMATCH,
                "stale headers",
                None,
            ))
        }
    }

    impl ServerHandler for FailingRefreshToolServer {
        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            self.lists.fetch_add(1, Ordering::SeqCst);
            Err(ErrorData::internal_error("private refresh failure", None))
        }

        async fn call_tool(
            &self,
            _: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(ErrorData::new(
                rmcp::model::ErrorCode::HEADER_MISMATCH,
                "stale headers",
                None,
            ))
        }
    }

    impl ServerHandler for RecoveringHeaderToolServer {
        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            self.lists.fetch_add(1, Ordering::SeqCst);
            self.refreshed.store(true, Ordering::SeqCst);
            Ok(ListToolsResult::with_all_items(Vec::new()))
        }

        async fn call_tool(
            &self,
            _: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0
                || !self.refreshed.load(Ordering::SeqCst)
            {
                Err(ErrorData::new(
                    rmcp::model::ErrorCode::HEADER_MISMATCH,
                    "stale headers",
                    None,
                ))
            } else {
                Ok(CallToolResult::success(vec![ContentBlock::text("recovered")]).into())
            }
        }
    }

    impl ServerHandler for HeaderMismatchToolServer {
        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            self.lists.fetch_add(1, Ordering::SeqCst);
            Ok(ListToolsResult::with_all_items(Vec::new()))
        }

        async fn call_tool(
            &self,
            _: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(ErrorData::new(
                rmcp::model::ErrorCode::HEADER_MISMATCH,
                "stale headers",
                None,
            ))
        }
    }

    #[derive(Clone)]
    struct SizedToolServer(usize);

    impl ServerHandler for SizedToolServer {
        async fn call_tool(
            &self,
            _: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            Ok(CallToolResult::success(vec![ContentBlock::text("x".repeat(self.0))]).into())
        }
    }

    async fn set_tool(pool: &UpstreamPool, description: &str, destructive: bool) {
        let tool = Tool::new(
            "nested/tool",
            description.to_string(),
            Arc::new(serde_json::Map::new()),
        );
        let upstream_name: Arc<str> = Arc::from("alpha");
        let upstream_tool = UpstreamTool {
            input_schema: Some(serde_json::Value::Object((*tool.input_schema).clone()).into()),
            output_schema: None,
            destructive,
            upstream_name,
            tool,
        };
        let mut catalog = pool.catalog_write().await;
        catalog
            .get_mut("alpha")
            .unwrap()
            .tools
            .insert("nested/tool".into(), upstream_tool);
    }

    async fn fixture(
        error: Option<ErrorData>,
        destructive: bool,
    ) -> (
        Arc<UpstreamPool>,
        Arc<AtomicUsize>,
        Arc<Mutex<Vec<(CallToolRequestParams, RequestMetaObject)>>>,
    ) {
        let calls = Arc::new(AtomicUsize::new(0));
        let received = Arc::new(Mutex::new(Vec::new()));
        let pool = catalog_pool_with_server(
            "alpha",
            InspectingToolServer {
                calls: Arc::clone(&calls),
                received: Arc::clone(&received),
                error,
            },
        )
        .await;
        set_tool(&pool, "exact", destructive).await;
        (pool, calls, received)
    }

    /// Cached tools outlive a connection that a 429 kept from being replaced:
    /// the call names the hold, and without one it is still not connected.
    #[tokio::test]
    async fn checked_call_without_a_connection_names_the_hold() {
        use super::super::checked_call::CheckedToolCallError;
        let (pool, calls, _) = fixture(None, false).await;
        let mut config = super::super::testsupport::test_upstream_config();
        config.name = "alpha".into();
        pool.connections.write().await.remove("alpha");
        let call = || {
            pool.checked_call_tool(
                &config,
                None,
                CallToolRequestParams::new("nested/tool"),
                |_| Ok(()),
            )
        };

        assert!(matches!(
            call().await,
            Err(CheckedToolCallError::Unavailable)
        ));
        pool.rate_limit_holds
            .record("alpha", "", "HTTP 429; retry after 40 s");
        assert!(matches!(
            call().await,
            Err(CheckedToolCallError::Capability(
                super::super::CapabilityCallError::RateLimited { .. }
            ))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn checked_call_uses_the_published_descriptor_without_listing_again() {
        let (pool, calls, _) = fixture(None, false).await;
        let mut config = super::super::testsupport::test_upstream_config();
        config.name = "alpha".into();
        // This server only implements call_tool. Re-listing it would yield no descriptor.
        pool.checked_call_tool(
            &config,
            None,
            CallToolRequestParams::new("nested/tool"),
            |tool| {
                assert_eq!(tool.tool.name.as_ref(), "nested/tool");
                Ok(())
            },
        )
        .await
        .expect("published descriptor must be sufficient");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            pool.checked_call_tool(
                &config,
                None,
                CallToolRequestParams::new("missing"),
                |_| Ok(())
            )
            .await,
            Err(super::super::checked_call::CheckedToolCallError::MissingTool)
        ));
        let denied = pool
            .checked_call_tool(
                &config,
                None,
                CallToolRequestParams::new("nested/tool"),
                |_| {
                    Err::<(), _>(
                        labby_codemode::CodeModeCallError::new("forbidden", "Read-only caller")
                            .into(),
                    )
                },
            )
            .await;
        assert!(
            matches!(denied, Err(super::super::checked_call::CheckedToolCallError::Check(error)) if error.kind() == "forbidden")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn checked_call_classifies_unpublished_catalog_failures_before_dispatch() {
        let calls = Arc::new(AtomicUsize::new(0));
        let lists = Arc::new(AtomicUsize::new(0));
        let mut pool = catalog_pool_with_server(
            "alpha",
            FailingRefreshToolServer {
                calls: calls.clone(),
                lists: lists.clone(),
            },
        )
        .await;
        let pool_mut = Arc::get_mut(&mut pool).unwrap();
        pool_mut.call_concurrency = 1;
        pool_mut.request_timeout = Duration::from_millis(100);
        pool.connections
            .write()
            .await
            .get_mut("alpha")
            .unwrap()
            .incarnation = None;
        let mut config = super::super::testsupport::test_upstream_config();
        config.name = "alpha".into();
        let call = || {
            pool.checked_call_tool(
                &config,
                None,
                CallToolRequestParams::new("nested/tool"),
                |_| Ok(()),
            )
        };
        assert!(matches!(
            call().await,
            Err(super::super::checked_call::CheckedToolCallError::Catalog {
                kind: "connection_error",
                ..
            })
        ));
        let _held = pool.acquire_upstream_call_permit("alpha").await.unwrap();
        assert!(matches!(
            call().await,
            Err(super::super::checked_call::CheckedToolCallError::Catalog {
                kind: "timeout",
                ..
            })
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(lists.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn checked_call_withholds_a_completed_result_after_oauth_invalidation() {
        let cache =
            labby_auth::upstream::cache::OauthClientCache::new(Arc::new(dashmap::DashMap::new()));
        let pool = UpstreamPool::new().with_oauth_client_cache(cache.clone());
        let config =
            super::super::tools_exposure_tests::oauth_upstream_config("alpha", &["visible"]);
        let started = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        pool.install_test_subject_server_for_upstream(
            &config,
            "alice",
            SlowToolServer {
                calls: calls.clone(),
                delay: Duration::from_secs(1),
                started: Some(started.clone()),
            },
        )
        .await;
        pool.register_upstream_config_for_tests(&config);
        pool.subject_connections
            .write()
            .await
            .get_mut(&("alpha".into(), "alice".into()))
            .unwrap()
            .tools = vec![Tool::new("visible", "fixture", Arc::default())].into();
        assert!(matches!(
            pool.checked_call_tool(
                &config,
                Some("alice"),
                CallToolRequestParams::new("hidden"),
                |_| Ok(())
            )
            .await,
            Err(super::super::checked_call::CheckedToolCallError::MissingTool)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let call = pool.checked_call_tool(
            &config,
            Some("alice"),
            CallToolRequestParams::new("visible"),
            |_| Ok(()),
        );
        tokio::pin!(call);
        tokio::select! {
            result = &mut call => panic!("call completed before upstream dispatch: {:?}", result.err()),
            () = started.notified() => {}
        }
        cache.advance_subject_epoch("alpha", "alice");
        let result = call.await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            result,
            Err(super::super::checked_call::CheckedToolCallError::AuthorityChangedAfterDispatch)
        ));
    }

    async fn wait_for_usage_count(store: &crate::usage::UsageStore, outcome: &str) -> i64 {
        store.drain_pending_writes().await;
        let expected = outcome.to_string();
        store
            .with_conn(move |connection| {
                connection
                    .query_row(
                        "SELECT COUNT(*) FROM upstream_calls WHERE upstream_name = 'alpha' AND tool_name = 'nested/tool' AND subject_scoped = 0 AND actor = 'unattributed' AND outcome = ?1",
                        [expected],
                        |row| row.get(0),
                    )
                    .map_err(crate::usage::store::sqlite_error)
            })
            .await
            .unwrap()
    }

    fn with_usage_store(
        pool: Arc<UpstreamPool>,
        store: &Arc<crate::usage::UsageStore>,
    ) -> Arc<UpstreamPool> {
        let Some(pool) = Arc::into_inner(pool) else {
            panic!("fixture pool has one owner")
        };
        Arc::new(pool.with_usage_store(Some(Arc::clone(store))))
    }

    async fn total_usage_count(store: &crate::usage::UsageStore) -> i64 {
        store.drain_pending_writes().await;
        store
            .with_conn(|connection| {
                connection
                    .query_row("SELECT COUNT(*) FROM upstream_calls", [], |row| row.get(0))
                    .map_err(crate::usage::store::sqlite_error)
            })
            .await
            .unwrap()
    }

    async fn reinstall_same_connection(
        pool: &UpstreamPool,
    ) -> Option<super::super::UpstreamConnection> {
        let replacement = catalog_pool_with_server(
            "alpha",
            InspectingToolServer {
                calls: Arc::new(AtomicUsize::new(0)),
                received: Arc::new(Mutex::new(Vec::new())),
                error: None,
            },
        )
        .await;
        let (connection_b, entry_b) = replacement.remove_connection_catalog_entry("alpha").await;
        let previous_a = pool
            .install_connection_catalog_entry(
                "alpha".into(),
                connection_b.unwrap(),
                entry_b.unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        let (removed_b, _) = pool.remove_connection_catalog_entry("alpha").await;
        let mut entry_a =
            super::super::entries::healthy_in_process_entry(Arc::from("alpha"), HashMap::new());
        entry_a.tool_last_error = Some("sentinel".into());
        pool.install_connection_catalog_entry("alpha".into(), previous_a, entry_a)
            .await
            .unwrap();
        set_tool(pool, "restored", false).await;
        removed_b
    }

    #[tokio::test]
    async fn exact_tool_kernel_records_usage_only_after_current_checked_apply() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(
            crate::usage::UsageStore::open(directory.path().join("usage.db"))
                .await
                .unwrap(),
        );
        for (error, outcome) in [
            (None, "ok"),
            (
                Some(ErrorData::internal_error("private", None)),
                "upstream_error",
            ),
        ] {
            let (pool, _, _) = fixture(error, false).await;
            let pool = with_usage_store(pool, &store);
            let generation = pool.published_tool_catalog().await.unwrap().generation();
            let _result = pool
                .call_published_tool_exact(
                    "alpha",
                    "nested/tool",
                    generation,
                    CallToolRequestParams::new("nested/tool"),
                )
                .await;
            assert_eq!(wait_for_usage_count(&store, outcome).await, 1);
            if outcome == "ok" {
                let row: (String, String, String, i64, i64) = store
                    .with_conn(|connection| {
                        connection
                            .query_row(
                                "SELECT capability, operation, actor, elapsed_ms, response_bytes FROM upstream_calls WHERE outcome = 'ok'",
                                [],
                                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                            )
                            .map_err(crate::usage::store::sqlite_error)
                    })
                    .await
                    .unwrap();
                assert_eq!(
                    (row.0.as_str(), row.1.as_str(), row.2.as_str()),
                    ("tools", "tool.call", "unattributed")
                );
                assert!(row.3 >= 0);
                assert!(row.4 > 0);
            }
        }
    }

    #[tokio::test]
    async fn stale_prepared_tool_outcome_records_no_usage() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(
            crate::usage::UsageStore::open(directory.path().join("usage.db"))
                .await
                .unwrap(),
        );
        let (pool, _, _) = fixture(None, false).await;
        let pool = with_usage_store(pool, &store);
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let prepared = pool
            .prepare_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool"),
            )
            .await
            .unwrap();
        set_tool(&pool, "replacement", false).await;
        assert!(matches!(
            pool.apply_prepared_tool_exact(prepared).await,
            Err(ExactToolCallError::AuthorityChanged)
        ));
        assert_eq!(total_usage_count(&store).await, 0);
    }

    #[tokio::test]
    async fn exact_tool_usage_records_too_large_and_timeout_but_not_queue_or_abort() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(
            crate::usage::UsageStore::open(directory.path().join("usage.db"))
                .await
                .unwrap(),
        );

        let pool = catalog_pool_with_server("alpha", SizedToolServer(12 * 1024 * 1024)).await;
        let pool = with_usage_store(pool, &store);
        set_tool(&pool, "large", false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        assert!(matches!(
            pool.call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool")
            )
            .await,
            Err(ExactToolCallError::TooLarge)
        ));
        assert_eq!(wait_for_usage_count(&store, "response_too_large").await, 1);
        let bytes: i64 = store
            .with_conn(|connection| {
                connection
                    .query_row(
                        "SELECT response_bytes FROM upstream_calls WHERE outcome = 'response_too_large'",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(crate::usage::store::sqlite_error)
            })
            .await
            .unwrap();
        assert!(bytes > 10 * 1024 * 1024);

        let timeout_store = Arc::new(
            crate::usage::UsageStore::open(directory.path().join("timeout.db"))
                .await
                .unwrap(),
        );
        let pool = catalog_pool_with_server(
            "alpha",
            SlowToolServer {
                calls: Arc::new(AtomicUsize::new(0)),
                delay: Duration::from_millis(80),
                started: None,
            },
        )
        .await;
        let Some(mut pool) = Arc::into_inner(pool) else {
            panic!("fixture pool has one owner")
        };
        pool.request_timeout = Duration::from_millis(25);
        let pool = Arc::new(pool.with_usage_store(Some(Arc::clone(&timeout_store))));
        set_tool(&pool, "slow", false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        assert!(matches!(
            pool.call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool")
            )
            .await,
            Err(ExactToolCallError::Timeout)
        ));
        assert_eq!(wait_for_usage_count(&timeout_store, "timeout").await, 1);

        let queue_store = Arc::new(
            crate::usage::UsageStore::open(directory.path().join("queue.db"))
                .await
                .unwrap(),
        );
        let pool = catalog_pool_with_server(
            "alpha",
            SlowToolServer {
                calls: Arc::new(AtomicUsize::new(0)),
                delay: Duration::from_millis(1),
                started: None,
            },
        )
        .await;
        let Some(mut pool) = Arc::into_inner(pool) else {
            panic!("fixture pool has one owner")
        };
        pool.request_timeout = Duration::from_millis(20);
        pool.call_concurrency = 1;
        pool.call_semaphores = Arc::new(tokio::sync::RwLock::new(HashMap::new()));
        let pool = Arc::new(pool.with_usage_store(Some(Arc::clone(&queue_store))));
        set_tool(&pool, "queue", false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let _held = pool.acquire_upstream_call_permit("alpha").await.unwrap();
        assert!(matches!(
            pool.call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool")
            )
            .await,
            Err(ExactToolCallError::QueueUnavailable)
        ));
        assert_eq!(total_usage_count(&queue_store).await, 0);

        let abort_store = Arc::new(
            crate::usage::UsageStore::open(directory.path().join("abort.db"))
                .await
                .unwrap(),
        );
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let pool = catalog_pool_with_server(
            "alpha",
            DelayedToolServer {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
                fail: false,
            },
        )
        .await;
        let pool = with_usage_store(pool, &abort_store);
        set_tool(&pool, "abort", false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let calling = Arc::clone(&pool);
        let task = tokio::spawn(async move {
            calling
                .call_published_tool_exact(
                    "alpha",
                    "nested/tool",
                    generation,
                    CallToolRequestParams::new("nested/tool"),
                )
                .await
        });
        started.notified().await;
        task.abort();
        release.notify_one();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(total_usage_count(&abort_store).await, 0);
    }

    #[tokio::test]
    async fn exact_tool_kernel_forwards_native_params_and_preserves_complete_response() {
        let (pool, calls, received) = fixture(None, true).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let mut meta = RequestMetaObject::new();
        meta.insert("trace".into(), serde_json::json!("opaque"));
        let mut params =
            CallToolRequestParams::new("nested/tool").with_arguments(serde_json::Map::from_iter([
                ("value".into(), serde_json::json!(7)),
            ]));
        params.meta = Some(meta.clone());
        let response = pool
            .call_published_tool_exact("alpha", "nested/tool", generation, params)
            .await
            .expect("fresh exact destructive Tool route is callable by freshness kernel");
        assert!(matches!(response, CallToolResponse::Complete(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let received = received.lock().await;
        assert_eq!(received[0].0.name, "nested/tool");
        assert_eq!(received[0].0.arguments.as_ref().unwrap()["value"], 7);
        assert_eq!(received[0].1.get("trace"), meta.get("trace"));
    }

    #[tokio::test]
    async fn exact_tool_kernel_rejects_wrong_name_and_stale_generation_without_rpc() {
        let (pool, calls, _) = fixture(None, false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        assert!(matches!(
            pool.call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("other")
            )
            .await,
            Err(ExactToolCallError::Unavailable)
        ));
        {
            let mut catalog = pool.catalog_write().await;
            catalog.get_mut("alpha").unwrap().tools.clear();
        }
        assert!(matches!(
            pool.call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool")
            )
            .await,
            Err(ExactToolCallError::Unavailable)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn exact_tool_kernel_preserves_bounded_mcp_error_and_records_success() {
        let private = "private".repeat(1000);
        let (pool, _, _) = fixture(
            Some(ErrorData::invalid_params(
                private,
                Some(serde_json::json!({"kind": "invalid_arguments"})),
            )),
            false,
        )
        .await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let error = pool
            .call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool"),
            )
            .await
            .expect_err("MCP error is preserved");
        let ExactToolCallError::Mcp(data) = error else {
            panic!("expected structured MCP error")
        };
        assert_eq!(data.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert!(data.message.len() < 7_000);
        assert!(data.message.contains("truncated"));
        assert_eq!(pool.upstream_tool_last_error("alpha").await, None);
    }

    #[tokio::test]
    async fn exact_tool_kernel_preserves_non_complete_responses_through_checked_apply() {
        let (pool, _, _) = fixture(None, false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let schema = ElicitationSchema::builder()
            .required_property(
                "confirm",
                PrimitiveSchemaDefinition::Boolean(rmcp::model::BooleanSchema::default()),
            )
            .build()
            .unwrap();
        let input_required = InputRequiredResult::from_input_requests(InputRequests::from([(
            "confirmation".into(),
            InputRequest::Elicitation(ElicitRequest::new(
                ElicitRequestParams::FormElicitationParams {
                    meta: None,
                    message: "confirm?".into(),
                    requested_schema: schema,
                },
            )),
        )]));
        let responses = [
            CallToolResponse::Task(CreateTaskResult::new(Task::new(
                "task-7",
                TaskStatus::Working,
                "2026-08-24T00:00:00Z",
                "2026-08-24T00:00:00Z",
            ))),
            CallToolResponse::InputRequired(input_required),
        ];

        // The generic pool stores a unit client handler, so rmcp capability
        // negotiation rejects these variants before this kernel. Once a future
        // capable mount accepts them, checked apply preserves the exact value.
        for expected in responses {
            {
                let mut catalog = pool.catalog_write().await;
                catalog.get_mut("alpha").unwrap().tool_last_error = Some("sentinel".into());
            }
            let observed = pool
                .observe_tool_call("alpha", "nested/tool", generation)
                .await
                .unwrap();
            let actual = pool
                .apply_prepared_tool_exact(PreparedExactToolCall {
                    observed,
                    generation,
                    native_name: "nested/tool".into(),
                    outcome: PreparedOutcome::Response(expected.clone()),
                    elapsed_ms: 1,
                    header_recovery: None,
                })
                .await
                .unwrap();
            match (actual, expected) {
                (CallToolResponse::Task(actual), CallToolResponse::Task(expected)) => {
                    assert_eq!(
                        serde_json::to_value(actual).unwrap(),
                        serde_json::to_value(expected).unwrap()
                    );
                }
                (
                    CallToolResponse::InputRequired(actual),
                    CallToolResponse::InputRequired(expected),
                ) => {
                    assert_eq!(
                        serde_json::to_value(actual).unwrap(),
                        serde_json::to_value(expected).unwrap()
                    );
                }
                _ => panic!("checked apply changed the CallToolResponse variant"),
            }
            assert_eq!(pool.upstream_tool_last_error("alpha").await, None);
        }
    }

    #[tokio::test]
    async fn exact_tool_kernel_discards_tool_publication_aba_without_health_mutation() {
        for error in [None, Some(ErrorData::internal_error("private", None))] {
            let (pool, _, _) = fixture(error, false).await;
            let generation = pool.published_tool_catalog().await.unwrap().generation();
            let prepared = pool
                .prepare_published_tool_exact(
                    "alpha",
                    "nested/tool",
                    generation,
                    CallToolRequestParams::new("nested/tool"),
                )
                .await
                .unwrap();
            {
                let mut catalog = pool.catalog_write().await;
                catalog.get_mut("alpha").unwrap().tool_last_error = Some("sentinel".into());
            }
            set_tool(&pool, "replacement", false).await;
            set_tool(&pool, "exact", false).await;
            assert_ne!(
                pool.published_tool_catalog().await.unwrap().generation(),
                generation
            );
            assert!(matches!(
                pool.apply_prepared_tool_exact(prepared).await,
                Err(ExactToolCallError::AuthorityChanged)
            ));
            assert_eq!(
                pool.upstream_tool_last_error("alpha").await.as_deref(),
                Some("sentinel")
            );
        }
    }

    #[tokio::test]
    async fn exact_tool_kernel_discards_connection_aba_success_and_error() {
        for fail in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let store = Arc::new(
                crate::usage::UsageStore::open(directory.path().join("usage.db"))
                    .await
                    .unwrap(),
            );
            let started = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let delayed = DelayedToolServer {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
                fail,
            };
            let pool = catalog_pool_with_server("alpha", delayed.clone()).await;
            let pool = with_usage_store(pool, &store);
            set_tool(&pool, "exact", false).await;
            let generation = pool.published_tool_catalog().await.unwrap().generation();
            let task_pool = Arc::clone(&pool);
            let task = tokio::spawn(async move {
                task_pool
                    .call_published_tool_exact(
                        "alpha",
                        "nested/tool",
                        generation,
                        CallToolRequestParams::new("nested/tool"),
                    )
                    .await
            });
            started.notified().await;
            let replacement = catalog_pool_with_server(
                "alpha",
                InspectingToolServer {
                    calls: Arc::new(AtomicUsize::new(0)),
                    received: Arc::new(Mutex::new(Vec::new())),
                    error: None,
                },
            )
            .await;
            let (connection_b, entry_b) =
                replacement.remove_connection_catalog_entry("alpha").await;
            let previous_a = pool
                .install_connection_catalog_entry(
                    "alpha".into(),
                    connection_b.unwrap(),
                    entry_b.unwrap(),
                )
                .await
                .unwrap()
                .unwrap();
            let (removed_b, _) = pool.remove_connection_catalog_entry("alpha").await;
            let mut entry_a =
                super::super::entries::healthy_in_process_entry(Arc::from("alpha"), HashMap::new());
            entry_a.tool_last_error = Some("sentinel".into());
            pool.install_connection_catalog_entry("alpha".into(), previous_a, entry_a)
                .await
                .unwrap();
            set_tool(&pool, "exact", false).await;
            release.notify_one();
            assert!(matches!(
                task.await.unwrap(),
                Err(ExactToolCallError::AuthorityChanged)
            ));
            assert_eq!(
                pool.upstream_tool_last_error("alpha").await.as_deref(),
                Some("sentinel")
            );
            assert_eq!(total_usage_count(&store).await, 0);
            if let Some(connection) = removed_b {
                connection.shutdown("alpha", "test.tool-call.aba").await;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn exact_tool_kernel_uses_one_queue_and_rpc_deadline() {
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());
        let mut pool = catalog_pool_with_server(
            "alpha",
            SlowToolServer {
                calls: Arc::clone(&calls),
                delay: Duration::from_millis(80),
                started: Some(Arc::clone(&started)),
            },
        )
        .await;
        let pool_mut = Arc::get_mut(&mut pool).unwrap();
        pool_mut.request_timeout = Duration::from_millis(100);
        pool_mut.call_concurrency = 1;
        pool_mut.call_semaphores = Arc::new(tokio::sync::RwLock::new(HashMap::new()));
        set_tool(&pool, "slow", false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let held = pool.acquire_upstream_call_permit("alpha").await.unwrap();
        let calling = Arc::clone(&pool);
        let task = tokio::spawn(async move {
            calling
                .call_published_tool_exact(
                    "alpha",
                    "nested/tool",
                    generation,
                    CallToolRequestParams::new("nested/tool"),
                )
                .await
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(70)).await;
        drop(held);
        started.notified().await;
        tokio::time::advance(Duration::from_millis(30)).await;
        assert!(matches!(
            task.await.unwrap(),
            Err(ExactToolCallError::Timeout)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn exact_tool_kernel_queue_saturation_does_not_call_or_mutate_health() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut pool = catalog_pool_with_server(
            "alpha",
            SlowToolServer {
                calls: Arc::clone(&calls),
                delay: Duration::from_millis(1),
                started: None,
            },
        )
        .await;
        let pool_mut = Arc::get_mut(&mut pool).unwrap();
        pool_mut.request_timeout = Duration::from_millis(25);
        pool_mut.call_concurrency = 1;
        pool_mut.call_semaphores = Arc::new(tokio::sync::RwLock::new(HashMap::new()));
        set_tool(&pool, "slow", false).await;
        {
            let mut catalog = pool.catalog_write().await;
            catalog.get_mut("alpha").unwrap().tool_last_error = Some("sentinel".into());
        }
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let _held = pool.acquire_upstream_call_permit("alpha").await.unwrap();
        assert!(matches!(
            pool.call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool"),
            )
            .await,
            Err(ExactToolCallError::QueueUnavailable)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            pool.upstream_tool_last_error("alpha").await.as_deref(),
            Some("sentinel")
        );
    }

    #[tokio::test]
    async fn exact_tool_kernel_refreshes_and_retries_header_mismatch_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let lists = Arc::new(AtomicUsize::new(0));
        let pool = catalog_pool_with_server(
            "alpha",
            HeaderMismatchToolServer {
                calls: Arc::clone(&calls),
                lists: Arc::clone(&lists),
            },
        )
        .await;
        set_tool(&pool, "header", false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let invoke = || {
            pool.call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool"),
            )
        };
        let results: [_; 2] = tokio::join!(invoke(), invoke()).into();
        for result in results {
            assert!(
                matches!(result, Err(ExactToolCallError::Mcp(data)) if data.code == rmcp::model::ErrorCode::HEADER_MISMATCH)
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        let refreshes = lists.load(Ordering::SeqCst);
        assert_eq!(refreshes, 1);
        let metrics = pool.header_recovery_metrics("alpha");
        assert_eq!(metrics.mismatch_detected, 2);
        assert_eq!(metrics.schema_refreshes, refreshes as u64);
        assert_eq!(metrics.retry_successes, 0);
        assert_eq!(metrics.retry_failures, 2);
    }

    #[tokio::test]
    async fn header_refresh_is_private_to_each_live_subject_transport() {
        let pool = UpstreamPool::new();
        let config =
            super::super::tools_exposure_tests::oauth_upstream_config("alpha", &["visible"]);
        let attempt = std::time::Instant::now();
        for owner in ["alice", "bob", "alice"] {
            let lists = Arc::new(AtomicUsize::new(0));
            pool.install_test_subject_server_for_upstream(
                &config,
                owner,
                HeaderMismatchToolServer {
                    calls: Arc::default(),
                    lists: lists.clone(),
                },
            )
            .await;
            let peer = pool.subject_connections.read().await[&("alpha".into(), owner.into())]
                .peer
                .clone();
            let refresh = || {
                super::super::tools_call::refresh_tool_header_cache_raw(
                    &pool,
                    &peer,
                    "alpha",
                    attempt,
                    Duration::from_secs(2),
                    || {},
                )
            };
            assert!(refresh().await.unwrap().is_some());
            assert_eq!(refresh().await.unwrap(), None);
            assert_eq!(lists.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn exact_tool_kernel_commits_successful_header_recovery() {
        let calls = Arc::new(AtomicUsize::new(0));
        let lists = Arc::new(AtomicUsize::new(0));
        let refreshed = Arc::new(AtomicBool::new(false));
        let pool = catalog_pool_with_server(
            "alpha",
            RecoveringHeaderToolServer {
                calls: Arc::clone(&calls),
                lists: Arc::clone(&lists),
                refreshed: Arc::clone(&refreshed),
            },
        )
        .await;
        set_tool(&pool, "header", false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        assert!(
            pool.call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool"),
            )
            .await
            .is_ok()
        );
        assert_eq!(
            (calls.load(Ordering::SeqCst), lists.load(Ordering::SeqCst)),
            (2, 1)
        );
        assert!(refreshed.load(Ordering::SeqCst));
        assert_eq!(
            pool.header_recovery_metrics("alpha"),
            super::super::HeaderRecoveryMetrics {
                mismatch_detected: 1,
                schema_refreshes: 1,
                retry_successes: 1,
                retry_failures: 0,
            }
        );
    }

    #[tokio::test]
    async fn exact_tool_kernel_commits_refresh_failure_without_retry() {
        let calls = Arc::new(AtomicUsize::new(0));
        let lists = Arc::new(AtomicUsize::new(0));
        let pool = catalog_pool_with_server(
            "alpha",
            FailingRefreshToolServer {
                calls: Arc::clone(&calls),
                lists: Arc::clone(&lists),
            },
        )
        .await;
        set_tool(&pool, "header", false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        assert!(
            pool.call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool"),
            )
            .await
            .is_err()
        );
        assert_eq!(
            (calls.load(Ordering::SeqCst), lists.load(Ordering::SeqCst)),
            (1, 1)
        );
        let metrics = pool.header_recovery_metrics("alpha");
        assert_eq!(
            (metrics.mismatch_detected, metrics.schema_refreshes),
            (1, 1)
        );
        assert_eq!((metrics.retry_successes, metrics.retry_failures), (0, 0));
    }

    #[tokio::test]
    async fn tool_publication_change_during_refresh_stops_retry_and_attribution() {
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let pool = catalog_pool_with_server(
            "alpha",
            DelayedRefreshToolServer {
                calls: Arc::clone(&calls),
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            },
        )
        .await;
        set_tool(&pool, "before", false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        {
            let mut catalog = pool.catalog_write().await;
            catalog.get_mut("alpha").unwrap().tool_last_error = Some("sentinel".into());
        }
        let calling = Arc::clone(&pool);
        let task = tokio::spawn(async move {
            calling
                .call_published_tool_exact(
                    "alpha",
                    "nested/tool",
                    generation,
                    CallToolRequestParams::new("nested/tool"),
                )
                .await
        });
        started.notified().await;
        set_tool(&pool, "after", false).await;
        release.notify_one();
        assert!(matches!(
            task.await.unwrap(),
            Err(ExactToolCallError::AuthorityChanged)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(pool.header_recovery_metrics("alpha"), Default::default());
        assert_eq!(
            pool.upstream_tool_last_error("alpha").await.as_deref(),
            Some("sentinel")
        );
    }

    #[tokio::test]
    async fn cancellation_during_header_refresh_releases_permit_without_attribution() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(
            crate::usage::UsageStore::open(directory.path().join("usage.db"))
                .await
                .unwrap(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let pool = catalog_pool_with_server(
            "alpha",
            DelayedRefreshToolServer {
                calls,
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            },
        )
        .await;
        let pool = with_usage_store(pool, &store);
        set_tool(&pool, "cancel-refresh", false).await;
        {
            let mut catalog = pool.catalog_write().await;
            catalog.get_mut("alpha").unwrap().tool_last_error = Some("sentinel".into());
        }
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let calling = Arc::clone(&pool);
        let task = tokio::spawn(async move {
            calling
                .call_published_tool_exact(
                    "alpha",
                    "nested/tool",
                    generation,
                    CallToolRequestParams::new("nested/tool"),
                )
                .await
        });
        started.notified().await;
        task.abort();
        release.notify_one();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(pool.header_recovery_metrics("alpha"), Default::default());
        assert_eq!(
            pool.upstream_tool_last_error("alpha").await.as_deref(),
            Some("sentinel")
        );
        assert_eq!(total_usage_count(&store).await, 0);
        let _permit = tokio::time::timeout(
            Duration::from_millis(50),
            pool.acquire_upstream_call_permit("alpha"),
        )
        .await
        .expect("cancelled refresh releases permit")
        .unwrap();
    }

    #[tokio::test]
    async fn cancellation_during_header_retry_releases_permit_without_attribution() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(
            crate::usage::UsageStore::open(directory.path().join("usage.db"))
                .await
                .unwrap(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let retry_started = Arc::new(Notify::new());
        let retry_release = Arc::new(Notify::new());
        let pool = catalog_pool_with_server(
            "alpha",
            DelayedRetryToolServer {
                calls,
                retry_started: Arc::clone(&retry_started),
                retry_release: Arc::clone(&retry_release),
            },
        )
        .await;
        let pool = with_usage_store(pool, &store);
        set_tool(&pool, "cancel-retry", false).await;
        {
            let mut catalog = pool.catalog_write().await;
            catalog.get_mut("alpha").unwrap().tool_last_error = Some("sentinel".into());
        }
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let calling = Arc::clone(&pool);
        let task = tokio::spawn(async move {
            calling
                .call_published_tool_exact(
                    "alpha",
                    "nested/tool",
                    generation,
                    CallToolRequestParams::new("nested/tool"),
                )
                .await
        });
        retry_started.notified().await;
        task.abort();
        retry_release.notify_one();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(pool.header_recovery_metrics("alpha"), Default::default());
        assert_eq!(
            pool.upstream_tool_last_error("alpha").await.as_deref(),
            Some("sentinel")
        );
        assert_eq!(total_usage_count(&store).await, 0);
        let _permit = tokio::time::timeout(
            Duration::from_millis(50),
            pool.acquire_upstream_call_permit("alpha"),
        )
        .await
        .expect("cancelled retry releases permit")
        .unwrap();
    }

    #[tokio::test]
    async fn same_connection_aba_during_refresh_or_retry_discards_all_attribution() {
        for retry_stage in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let store = Arc::new(
                crate::usage::UsageStore::open(directory.path().join("usage.db"))
                    .await
                    .unwrap(),
            );
            let started = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let calls = Arc::new(AtomicUsize::new(0));
            let pool = if retry_stage {
                catalog_pool_with_server(
                    "alpha",
                    DelayedRetryToolServer {
                        calls: Arc::clone(&calls),
                        retry_started: Arc::clone(&started),
                        retry_release: Arc::clone(&release),
                    },
                )
                .await
            } else {
                catalog_pool_with_server(
                    "alpha",
                    DelayedRefreshToolServer {
                        calls: Arc::clone(&calls),
                        started: Arc::clone(&started),
                        release: Arc::clone(&release),
                    },
                )
                .await
            };
            let pool = with_usage_store(pool, &store);
            set_tool(&pool, "aba", false).await;
            let generation = pool.published_tool_catalog().await.unwrap().generation();
            let calling = Arc::clone(&pool);
            let task = tokio::spawn(async move {
                calling
                    .call_published_tool_exact(
                        "alpha",
                        "nested/tool",
                        generation,
                        CallToolRequestParams::new("nested/tool"),
                    )
                    .await
            });
            started.notified().await;
            let removed_b = reinstall_same_connection(&pool).await;
            assert_ne!(
                pool.published_tool_catalog().await.unwrap().generation(),
                generation
            );
            release.notify_one();
            assert!(matches!(
                task.await.unwrap(),
                Err(ExactToolCallError::AuthorityChanged)
            ));
            assert_eq!(pool.header_recovery_metrics("alpha"), Default::default());
            assert_eq!(
                pool.upstream_tool_last_error("alpha").await.as_deref(),
                Some("sentinel")
            );
            assert_eq!(total_usage_count(&store).await, 0);
            if let Some(connection) = removed_b {
                connection.shutdown("alpha", "test.exact-header-aba").await;
            }
        }
    }

    #[tokio::test]
    async fn old_connection_incarnation_is_rejected_independently_of_current_tool_generation() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(
            crate::usage::UsageStore::open(directory.path().join("usage.db"))
                .await
                .unwrap(),
        );
        let (pool, _, _) = fixture(None, false).await;
        let pool = with_usage_store(pool, &store);
        let old_generation = pool.published_tool_catalog().await.unwrap().generation();
        let old_observed = pool
            .observe_tool_call("alpha", "nested/tool", old_generation)
            .await
            .unwrap();
        let removed_b = reinstall_same_connection(&pool).await;
        let current_generation = pool.published_tool_catalog().await.unwrap().generation();
        assert_ne!(old_generation, current_generation);
        assert!(matches!(
            pool.apply_prepared_tool_exact(PreparedExactToolCall {
                observed: old_observed,
                generation: current_generation,
                native_name: "nested/tool".into(),
                outcome: PreparedOutcome::Response(
                    CallToolResult::success(vec![ContentBlock::text("stale")]).into(),
                ),
                elapsed_ms: 1,
                header_recovery: Some(HeaderRecoveryFacts::RetrySucceeded),
            })
            .await,
            Err(ExactToolCallError::AuthorityChanged)
        ));
        assert_eq!(pool.header_recovery_metrics("alpha"), Default::default());
        assert_eq!(
            pool.upstream_tool_last_error("alpha").await.as_deref(),
            Some("sentinel")
        );
        assert_eq!(total_usage_count(&store).await, 0);
        if let Some(connection) = removed_b {
            connection
                .shutdown("alpha", "test.exact-header-incarnation")
                .await;
        }
    }

    #[tokio::test]
    async fn refreshed_without_retry_commits_only_completed_phases() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(
            crate::usage::UsageStore::open(directory.path().join("usage.db"))
                .await
                .unwrap(),
        );
        let (pool, _, _) = fixture(None, false).await;
        let pool = with_usage_store(pool, &store);
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let observed = pool
            .observe_tool_call("alpha", "nested/tool", generation)
            .await
            .unwrap();
        assert!(matches!(
            pool.apply_prepared_tool_exact(PreparedExactToolCall {
                observed,
                generation,
                native_name: "nested/tool".into(),
                outcome: PreparedOutcome::Timeout,
                elapsed_ms: 25,
                header_recovery: Some(HeaderRecoveryFacts::RefreshedOnly),
            })
            .await,
            Err(ExactToolCallError::Timeout)
        ));
        let metrics = pool.header_recovery_metrics("alpha");
        assert_eq!(
            (metrics.mismatch_detected, metrics.schema_refreshes),
            (1, 1)
        );
        assert_eq!((metrics.retry_successes, metrics.retry_failures), (0, 0));
        assert_eq!(wait_for_usage_count(&store, "timeout").await, 1);
        assert!(pool.upstream_tool_last_error("alpha").await.is_some());
    }

    #[tokio::test]
    async fn exact_tool_kernel_cancellation_releases_permit_without_health_mutation() {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let pool = catalog_pool_with_server(
            "alpha",
            DelayedToolServer {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
                fail: false,
            },
        )
        .await;
        set_tool(&pool, "cancel", false).await;
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        {
            let mut catalog = pool.catalog_write().await;
            catalog.get_mut("alpha").unwrap().tool_last_error = Some("sentinel".into());
        }
        let calling = Arc::clone(&pool);
        let task = tokio::spawn(async move {
            calling
                .call_published_tool_exact(
                    "alpha",
                    "nested/tool",
                    generation,
                    CallToolRequestParams::new("nested/tool"),
                )
                .await
        });
        started.notified().await;
        task.abort();
        release.notify_one();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(
            pool.upstream_tool_last_error("alpha").await.as_deref(),
            Some("sentinel")
        );
        let _permit = tokio::time::timeout(
            Duration::from_millis(50),
            pool.acquire_upstream_call_permit("alpha"),
        )
        .await
        .expect("aborting exact Tool call releases permit")
        .unwrap();
    }

    #[tokio::test]
    async fn exact_tool_kernel_enforces_serialized_response_byte_boundary_as_healthy() {
        let calibration = catalog_pool_with_server("alpha", SizedToolServer(0)).await;
        set_tool(&calibration, "calibration", false).await;
        let generation = calibration
            .published_tool_catalog()
            .await
            .unwrap()
            .generation();
        let empty = calibration
            .call_published_tool_exact(
                "alpha",
                "nested/tool",
                generation,
                CallToolRequestParams::new("nested/tool"),
            )
            .await
            .unwrap();
        let overhead = super::super::helpers::estimate_call_tool_response_size(&empty);
        let exact_payload = super::super::helpers::max_response_bytes()
            .checked_sub(overhead)
            .expect("configured cap exceeds empty Tool response");
        for (extra, too_large) in [(0, false), (1, true)] {
            let pool =
                catalog_pool_with_server("alpha", SizedToolServer(exact_payload + extra)).await;
            set_tool(&pool, "large", false).await;
            let generation = pool.published_tool_catalog().await.unwrap().generation();
            let result = pool
                .call_published_tool_exact(
                    "alpha",
                    "nested/tool",
                    generation,
                    CallToolRequestParams::new("nested/tool"),
                )
                .await;
            assert_eq!(
                matches!(result, Err(ExactToolCallError::TooLarge)),
                too_large
            );
            assert_eq!(pool.upstream_tool_last_error("alpha").await, None);
        }
    }
}

enum PreparedOutcome {
    Response(CallToolResponse),
    Mcp(ErrorData),
    /// An HTTP 429, with its bounded text.
    RateLimited(String),
    Transport,
    Protocol,
    Timeout,
    Cancelled,
    InputRequiredRoundsExceeded,
    Other,
}

#[derive(Clone, Copy)]
enum HeaderRecoveryFacts {
    MismatchOnly,
    RefreshFailed,
    RefreshedOnly,
    SharedRetrySucceeded,
    SharedRetryFailed,
    RetrySucceeded,
    RetryFailed,
}

fn classify_service_error(error: rmcp::ServiceError) -> PreparedOutcome {
    if super::capability_call::service_error_is_rate_limit(&error) {
        return PreparedOutcome::RateLimited(super::capability_call::bounded_service_error_text(
            &error,
        ));
    }
    match bound_upstream_service_error(error) {
        rmcp::ServiceError::McpError(data) => PreparedOutcome::Mcp(data),
        rmcp::ServiceError::Timeout { .. } => PreparedOutcome::Timeout,
        rmcp::ServiceError::TransportSend(_)
        | rmcp::ServiceError::TransportClosed
        | rmcp::ServiceError::SubscriptionLagged { .. } => PreparedOutcome::Transport,
        rmcp::ServiceError::UnexpectedResponse => PreparedOutcome::Protocol,
        rmcp::ServiceError::Cancelled { .. } => PreparedOutcome::Cancelled,
        rmcp::ServiceError::InputRequiredRoundsExceeded { .. } => {
            PreparedOutcome::InputRequiredRoundsExceeded
        }
        _ => PreparedOutcome::Other,
    }
}

fn classify_refresh_error(
    error: super::catalog_pagination::CatalogPaginationError,
) -> PreparedOutcome {
    match error {
        super::catalog_pagination::CatalogPaginationError::Service(error) => {
            classify_service_error(error)
        }
        super::catalog_pagination::CatalogPaginationError::Deadline { .. } => {
            PreparedOutcome::Timeout
        }
        _ => PreparedOutcome::Protocol,
    }
}

fn commit_header_recovery(
    pool: &UpstreamPool,
    upstream: &str,
    recovery: Option<HeaderRecoveryFacts>,
) {
    let Some(recovery) = recovery else { return };
    let mismatch_count = pool.record_header_mismatch_detected(upstream);
    tracing::warn!(
        upstream,
        mismatch_count,
        "exact Tool call detected SEP-2243 header mismatch"
    );
    if !matches!(
        recovery,
        HeaderRecoveryFacts::MismatchOnly
            | HeaderRecoveryFacts::SharedRetrySucceeded
            | HeaderRecoveryFacts::SharedRetryFailed
    ) {
        let refresh_count = pool.record_header_schema_refresh(upstream);
        if matches!(recovery, HeaderRecoveryFacts::RefreshFailed) {
            tracing::warn!(
                upstream,
                refresh_count,
                "exact Tool SEP-2243 schema refresh failed"
            );
        } else {
            tracing::info!(
                upstream,
                refresh_count,
                "exact Tool call refreshed SEP-2243 schema hint"
            );
        }
    }
    match recovery {
        HeaderRecoveryFacts::RetrySucceeded | HeaderRecoveryFacts::SharedRetrySucceeded => {
            pool.record_header_schema_retry_success(upstream);
            tracing::info!(upstream, "exact Tool SEP-2243 retry succeeded");
        }
        HeaderRecoveryFacts::RetryFailed | HeaderRecoveryFacts::SharedRetryFailed => {
            pool.record_header_schema_retry_failure(upstream);
            tracing::warn!(upstream, "exact Tool SEP-2243 retry failed");
        }
        HeaderRecoveryFacts::MismatchOnly
        | HeaderRecoveryFacts::RefreshFailed
        | HeaderRecoveryFacts::RefreshedOnly => {}
    }
}

pub(crate) struct PreparedExactToolCall {
    observed: super::incarnation::ObservedConnectionCatalogEntry,
    generation: ToolCatalogGeneration,
    native_name: String,
    outcome: PreparedOutcome,
    elapsed_ms: u128,
    header_recovery: Option<HeaderRecoveryFacts>,
}

impl UpstreamPool {
    pub(crate) async fn call_published_tool_exact(
        &self,
        upstream_name: &str,
        native_name: &str,
        generation: ToolCatalogGeneration,
        params: CallToolRequestParams,
    ) -> Result<CallToolResponse, ExactToolCallError> {
        let prepared = self
            .prepare_published_tool_exact(upstream_name, native_name, generation, params)
            .await?;
        self.apply_prepared_tool_exact(prepared).await
    }

    pub(crate) async fn prepare_published_tool_exact(
        &self,
        upstream_name: &str,
        native_name: &str,
        generation: ToolCatalogGeneration,
        mut params: CallToolRequestParams,
    ) -> Result<PreparedExactToolCall, ExactToolCallError> {
        if params.name != native_name {
            return Err(ExactToolCallError::Unavailable);
        }
        let start = Instant::now();
        let permit = tokio::time::timeout(
            self.request_timeout,
            self.acquire_upstream_call_permit(upstream_name),
        )
        .await;
        let _permit = match permit {
            Ok(Ok(permit)) => permit,
            _ => return Err(ExactToolCallError::QueueUnavailable),
        };
        let Some(observed) = self
            .observe_tool_call(upstream_name, native_name, generation)
            .await
        else {
            return Err(ExactToolCallError::Unavailable);
        };
        let remaining = self.request_timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Err(ExactToolCallError::QueueUnavailable);
        }
        let links = self.resource_links(upstream_name, &observed.peer).await;
        params.arguments = links.arguments(params.arguments);
        let attempt = std::time::Instant::now();
        let mut shared_refresh = false;
        let first = tokio::time::timeout(
            remaining,
            super::tool_call_cancel::call_tool_once_cancel_aware(
                &observed.peer,
                upstream_name,
                params.clone(),
            ),
        )
        .await;
        let (outcome, header_recovery) = match first {
            Err(_) => (PreparedOutcome::Timeout, None),
            Ok(Ok(response)) => (PreparedOutcome::Response(response), None),
            Ok(Err(error)) if super::tools_call::is_tool_header_mismatch(&error) => {
                if !self
                    .observed_tool_call_is_current(&observed, generation, native_name)
                    .await
                {
                    return Err(ExactToolCallError::AuthorityChanged);
                }
                let remaining = self.request_timeout.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    (
                        PreparedOutcome::Timeout,
                        Some(HeaderRecoveryFacts::MismatchOnly),
                    )
                } else if let Err(error) = tokio::time::timeout(
                    remaining,
                    super::tools_call::refresh_tool_header_cache_raw(
                        self,
                        &observed.peer,
                        upstream_name,
                        attempt,
                        remaining,
                        || {},
                    ),
                )
                .await
                .unwrap_or_else(|_| {
                    Err(
                        super::catalog_pagination::CatalogPaginationError::Deadline {
                            deadline_ms: remaining.as_millis(),
                        },
                    )
                })
                .map(|count| shared_refresh = count.is_none())
                {
                    (
                        classify_refresh_error(error),
                        Some(HeaderRecoveryFacts::RefreshFailed),
                    )
                } else {
                    if !self
                        .observed_tool_call_is_current(&observed, generation, native_name)
                        .await
                    {
                        return Err(ExactToolCallError::AuthorityChanged);
                    }
                    let remaining = self.request_timeout.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        return Ok(PreparedExactToolCall {
                            observed,
                            generation,
                            native_name: native_name.to_string(),
                            outcome: PreparedOutcome::Timeout,
                            elapsed_ms: start.elapsed().as_millis(),
                            header_recovery: Some(if shared_refresh {
                                HeaderRecoveryFacts::MismatchOnly
                            } else {
                                HeaderRecoveryFacts::RefreshedOnly
                            }),
                        });
                    }
                    let retry = {
                        match tokio::time::timeout(
                            remaining,
                            super::tool_call_cancel::call_tool_once_cancel_aware(
                                &observed.peer,
                                upstream_name,
                                params,
                            ),
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(_) => Err(rmcp::ServiceError::Timeout {
                                timeout: self.request_timeout,
                            }),
                        }
                    };
                    let succeeded = retry.is_ok();
                    let outcome =
                        retry.map_or_else(classify_service_error, PreparedOutcome::Response);
                    (
                        outcome,
                        Some(match (shared_refresh, succeeded) {
                            (true, true) => HeaderRecoveryFacts::SharedRetrySucceeded,
                            (true, false) => HeaderRecoveryFacts::SharedRetryFailed,
                            (false, true) => HeaderRecoveryFacts::RetrySucceeded,
                            (false, false) => HeaderRecoveryFacts::RetryFailed,
                        }),
                    )
                }
            }
            Ok(Err(error)) => (classify_service_error(error), None),
        };
        Ok(PreparedExactToolCall {
            observed,
            generation,
            native_name: native_name.to_string(),
            outcome,
            elapsed_ms: start.elapsed().as_millis(),
            header_recovery,
        })
    }

    pub(crate) async fn apply_prepared_tool_exact(
        &self,
        prepared: PreparedExactToolCall,
    ) -> Result<CallToolResponse, ExactToolCallError> {
        let upstream = prepared.observed.upstream().to_string();
        let header_recovery = prepared.header_recovery;
        match prepared.outcome {
            PreparedOutcome::Response(response) => {
                let response = self
                    .resource_links(&upstream, &prepared.observed.peer)
                    .await
                    .tool_response(response);
                let response_bytes = estimate_call_tool_response_size(&response);
                let too_large = response_bytes > max_response_bytes();
                let elapsed_ms = prepared.elapsed_ms;
                let applied = self
                    .apply_to_observed_tool_call(
                        &prepared.observed,
                        prepared.generation,
                        &prepared.native_name,
                        |entry| {
                            commit_header_recovery(self, &upstream, header_recovery);
                            super::health::record_success_on_entry(
                                &upstream,
                                entry,
                                UpstreamCapability::Tools,
                            );
                            record_usage_call_with_response(
                                self,
                                UpstreamRequestLog::tool(&upstream, &prepared.native_name, false),
                                None,
                                if too_large {
                                    "response_too_large"
                                } else {
                                    answered_outcome(&response)
                                },
                                elapsed_ms,
                                Some(response_bytes),
                            );
                        },
                    )
                    .await;
                if applied.is_none() {
                    Err(ExactToolCallError::AuthorityChanged)
                } else if too_large {
                    Err(ExactToolCallError::TooLarge)
                } else {
                    Ok(response)
                }
            }
            // Both are answers, so the connection works.
            outcome @ (PreparedOutcome::Mcp(_) | PreparedOutcome::RateLimited(_)) => {
                let (error, limited) = match outcome {
                    PreparedOutcome::Mcp(data) => (ExactToolCallError::Mcp(data), None),
                    PreparedOutcome::RateLimited(text) => {
                        (ExactToolCallError::Transport, Some(text))
                    }
                    _ => (ExactToolCallError::Other, None),
                };
                let elapsed_ms = prepared.elapsed_ms;
                let applied = self
                    .apply_to_observed_tool_call(
                        &prepared.observed,
                        prepared.generation,
                        &prepared.native_name,
                        |entry| {
                            commit_header_recovery(self, &upstream, header_recovery);
                            super::health::record_success_on_entry(
                                &upstream,
                                entry,
                                UpstreamCapability::Tools,
                            );
                            if let Some(text) = &limited {
                                // Read here, where the connection is still the live one.
                                let epoch = self.rate_limit_holds.epoch(&upstream);
                                self.hold_after_call_rate_limit(&upstream, "", text, epoch);
                            }
                            record_usage_call(
                                self,
                                UpstreamRequestLog::tool(&upstream, &prepared.native_name, false),
                                None,
                                "upstream_error",
                                elapsed_ms,
                            );
                        },
                    )
                    .await;
                applied
                    .map(|()| error)
                    .map_or(Err(ExactToolCallError::AuthorityChanged), Err)
            }
            outcome @ (PreparedOutcome::Cancelled
            | PreparedOutcome::InputRequiredRoundsExceeded) => {
                let error = if matches!(outcome, PreparedOutcome::Cancelled) {
                    ExactToolCallError::Cancelled
                } else {
                    ExactToolCallError::InputRequiredRoundsExceeded
                };
                let elapsed_ms = prepared.elapsed_ms;
                self.apply_to_observed_tool_call(
                    &prepared.observed,
                    prepared.generation,
                    &prepared.native_name,
                    |_| {
                        commit_header_recovery(self, &upstream, header_recovery);
                        record_usage_call(
                            self,
                            UpstreamRequestLog::tool(&upstream, &prepared.native_name, false),
                            None,
                            "upstream_error",
                            elapsed_ms,
                        );
                    },
                )
                .await
                .map(|()| error)
                .map_or(Err(ExactToolCallError::AuthorityChanged), Err)
            }
            outcome @ (PreparedOutcome::Transport
            | PreparedOutcome::Protocol
            | PreparedOutcome::Timeout
            | PreparedOutcome::Other) => {
                let (error, reason) = match outcome {
                    PreparedOutcome::Transport => (
                        ExactToolCallError::Transport,
                        "upstream tool transport failed",
                    ),
                    PreparedOutcome::Protocol => (
                        ExactToolCallError::Protocol,
                        "upstream tool protocol failed",
                    ),
                    PreparedOutcome::Timeout => {
                        (ExactToolCallError::Timeout, "upstream tool call timed out")
                    }
                    PreparedOutcome::Other => {
                        (ExactToolCallError::Other, "upstream tool call failed")
                    }
                    _ => (ExactToolCallError::Other, "upstream tool call failed"),
                };
                let usage_outcome = if matches!(outcome, PreparedOutcome::Timeout) {
                    "timeout"
                } else {
                    "upstream_error"
                };
                let elapsed_ms = prepared.elapsed_ms;
                let applied = self
                    .apply_to_observed_tool_call(
                        &prepared.observed,
                        prepared.generation,
                        &prepared.native_name,
                        |entry| {
                            commit_header_recovery(self, &upstream, header_recovery);
                            super::health::record_failure_on_entry(
                                &upstream,
                                entry,
                                UpstreamCapability::Tools,
                                reason.to_string(),
                            );
                            record_usage_call(
                                self,
                                UpstreamRequestLog::tool(&upstream, &prepared.native_name, false),
                                None,
                                usage_outcome,
                                elapsed_ms,
                            );
                        },
                    )
                    .await;
                if applied.is_none() {
                    Err(ExactToolCallError::AuthorityChanged)
                } else {
                    Err(error)
                }
            }
        }
    }
}
