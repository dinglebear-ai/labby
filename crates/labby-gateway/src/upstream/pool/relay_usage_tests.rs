//! Usage rows of relayed calls: every answer counts, under its real outcome.

use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    GetPromptRequestParams, GetPromptResponse, GetPromptResult, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, RequestId, ResourceContents,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};
use tokio_util::sync::CancellationToken;

use labby_runtime::gateway_config::UpstreamConfig;

use super::super::UpstreamPool;
use super::tests::{cached_relay_pool, relay_test_capabilities};
use crate::usage::UsageStore;

/// Answers items named `good` and refuses the others.
struct GoodOrBadServer;

fn is_good(name: &str) -> Result<(), ErrorData> {
    if name.ends_with("good") {
        Ok(())
    } else {
        Err(ErrorData::invalid_params("no such item", None))
    }
}

impl ServerHandler for GoodOrBadServer {
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let text = vec![ContentBlock::text("answer")];
        Ok(match is_good(&request.name) {
            Ok(()) => CallToolResult::success(text),
            Err(_) => CallToolResult::error(text),
        }
        .into())
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        is_good(&request.name)?;
        Ok(GetPromptResult::new(Vec::new()).into())
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        is_good(&request.uri)?;
        Ok(ReadResourceResult::new(vec![ResourceContents::text("answer", request.uri)]).into())
    }
}

/// Make `config` the current settings of its server.
fn set_config(pool: &UpstreamPool, config: &UpstreamConfig) {
    pool.upstream_config_fingerprints.insert(
        config.name.clone(),
        crate::gateway::code_mode::catalog_cache::fingerprint(config),
    );
}

async fn usage_store(dir: &tempfile::TempDir) -> Arc<UsageStore> {
    Arc::new(
        UsageStore::open(dir.path().join("usage.db"))
            .await
            .expect("usage store opens"),
    )
}

/// `item outcome` of every recorded call, sorted.
async fn recorded(store: &UsageStore) -> Vec<String> {
    store.drain_pending_writes().await;
    store
        .with_conn(|conn| {
            let mut rows = conn
                .prepare("SELECT tool_name || ' ' || outcome FROM upstream_calls ORDER BY 1")
                .map_err(crate::usage::store::sqlite_error)?;
            rows.query_map([], |row| row.get(0))
                .map_err(crate::usage::store::sqlite_error)?
                .collect::<Result<Vec<String>, _>>()
                .map_err(crate::usage::store::sqlite_error)
        })
        .await
        .expect("usage query succeeds")
}

#[tokio::test]
async fn relayed_prompts_and_reads_are_recorded_with_their_outcome() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = usage_store(&dir).await;
    let (pool, mut config, downstream) =
        cached_relay_pool(GoodOrBadServer, (), relay_test_capabilities()).await;
    config.proxy_prompts = true;
    set_config(&pool, &config);
    let pool = pool.with_usage_store(Some(Arc::clone(&store)));

    for (id, name) in [(1, "good"), (2, "bad")] {
        let prompt = pool
            .get_prompt_relayed_typed(
                &config,
                None,
                GetPromptRequestParams::new(format!("prompt-{name}")),
                downstream.peer().clone(),
                RequestId::Number(id),
                CancellationToken::new(),
                1,
                relay_test_capabilities(),
                None,
            )
            .await
            .expect("relay is connected");
        let uri = format!("lab://upstream/{}/file:///{name}", config.name);
        let resource = pool
            .read_resource_relayed_typed(
                &config,
                None,
                ReadResourceRequestParams::new(uri),
                downstream.peer().clone(),
                RequestId::Number(id + 10),
                CancellationToken::new(),
                1,
                relay_test_capabilities(),
                None,
            )
            .await
            .expect("relay is connected");
        assert_eq!((prompt.is_ok(), resource.is_ok()), (id == 1, id == 1));
    }

    assert_eq!(
        recorded(&store).await,
        [
            "lab://upstream/test/file:///bad upstream_error",
            "lab://upstream/test/file:///good ok",
            "prompt-bad upstream_error",
            "prompt-good ok",
        ]
    );
}

/// A tool that answers `isError: true` ran and failed.
#[tokio::test]
async fn a_tool_that_reports_an_error_is_not_recorded_as_a_success() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = usage_store(&dir).await;
    let (pool, config, downstream) =
        cached_relay_pool(GoodOrBadServer, (), relay_test_capabilities()).await;
    let pool = pool.with_usage_store(Some(Arc::clone(&store)));
    for (id, name) in [(1, "relayed-good"), (2, "relayed-bad")] {
        pool.call_tool_relayed(
            &config,
            None,
            CallToolRequestParams::new(name),
            downstream.peer().clone(),
            RequestId::Number(id),
            CancellationToken::new(),
            1,
            relay_test_capabilities(),
            None,
            crate::upstream::pool::TaskRouteAuthorization::root(),
        )
        .await
        .expect("relay is connected")
        .expect("the tool answers");
    }

    let pooled = UpstreamPool::new().with_usage_store(Some(Arc::clone(&store)));
    pooled
        .insert_tool_error_server_for_tests("failing", "nothing found")
        .await;
    pooled
        .call_tool("failing", CallToolRequestParams::new("pooled-bad"))
        .await
        .expect("the server is connected")
        .expect("the tool answers");

    assert_eq!(
        recorded(&store).await,
        [
            "pooled-bad tool_error",
            "relayed-bad tool_error",
            "relayed-good ok",
        ]
    );
}

/// A client that can answer questions gets its prompts over the relay.
#[tokio::test]
async fn a_relayed_prompt_follows_the_prompts_switch() {
    let (pool, config, downstream) =
        cached_relay_pool(GoodOrBadServer, (), relay_test_capabilities()).await;
    for proxy_prompts in [true, false] {
        let config = UpstreamConfig {
            proxy_prompts,
            ..config.clone()
        };
        set_config(&pool, &config);
        let answer = pool
            .get_prompt_relayed_typed(
                &config,
                None,
                GetPromptRequestParams::new("good"),
                downstream.peer().clone(),
                RequestId::Number(1),
                CancellationToken::new(),
                1,
                relay_test_capabilities(),
                None,
            )
            .await
            .expect("an answer");
        assert_eq!(answer.is_ok(), proxy_prompts, "{answer:?}");
    }
}
