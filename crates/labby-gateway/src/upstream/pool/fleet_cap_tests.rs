//! One server with a long catalog must not push others out of the lists.

use std::sync::Arc;

use rmcp::model::{
    ErrorData, ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult,
    PaginatedRequestParams, Prompt, Resource, ResourceTemplate, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};

use super::UpstreamPool;
use super::entries::healthy_in_process_entry;
use super::testsupport::{catalog_pool_with_server, test_upstream_tools};
use super::tools::{MAX_UPSTREAM_PROMPTS, MAX_UPSTREAM_RESOURCES, MAX_UPSTREAM_TOOLS};

/// Lists this many resources, templates and prompts.
#[derive(Clone, Copy)]
struct CatalogOf(usize);

impl ServerHandler for CatalogOf {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let items = (0..self.0).map(|index| Resource::new(format!("test://{index}"), "r"));
        Ok(ListResourcesResult::with_all_items(items.collect()))
    }

    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        let items =
            (0..self.0).map(|index| ResourceTemplate::new(format!("test://{index}/{{id}}"), "t"));
        Ok(ListResourceTemplatesResult::with_all_items(items.collect()))
    }

    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let items = (0..self.0).map(|index| Prompt::new(format!("p{index}"), None::<String>, None));
        Ok(ListPromptsResult::with_all_items(items.collect()))
    }
}

/// `big` has as many items as one server may list; `small` sorts after it.
async fn big_and_small(limit: usize) -> Arc<UpstreamPool> {
    let pool = catalog_pool_with_server("big", CatalogOf(limit)).await;
    let other = catalog_pool_with_server("small", CatalogOf(2)).await;
    let (connection, entry) = other.remove_connection_catalog_entry("small").await;
    pool.install_connection_catalog_entry(
        "small".to_string(),
        connection.expect("fixture connection"),
        entry.expect("fixture entry"),
    )
    .await
    .expect("connection identity");
    pool.resource_upstreams
        .write()
        .await
        .push("small".to_string());
    pool
}

fn count_of(upstreams: impl Iterator<Item = String>, name: &str) -> usize {
    upstreams.filter(|upstream| upstream == name).count()
}

#[tokio::test]
async fn a_full_server_leaves_the_tools_of_others_listed() {
    let pool = UpstreamPool::new();
    for (name, count) in [("big", MAX_UPSTREAM_TOOLS), ("small", 2)] {
        let names = (0..count)
            .map(|index| format!("{name}_{index:04}"))
            .collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let upstream: Arc<str> = Arc::from(name);
        let tools = test_upstream_tools(&upstream, &names);
        pool.catalog_write()
            .await
            .insert(name.to_string(), healthy_in_process_entry(upstream, tools));
    }

    let tools = pool.healthy_tools().await;
    let owners = || tools.iter().map(|tool| tool.upstream_name.to_string());
    assert_eq!(count_of(owners(), "big"), MAX_UPSTREAM_TOOLS);
    assert_eq!(count_of(owners(), "small"), 2);
    let published = pool.published_tool_catalog().await.unwrap();
    assert_eq!(
        published.routes().len(),
        MAX_UPSTREAM_TOOLS + 2,
        "fleet-wide publication must not reuse the one-upstream limit"
    );
}

#[tokio::test]
async fn configured_tool_limit_applies_to_each_upstream_independently() {
    if crate::upstream::test_isolation::run(
        "upstream::pool::fleet_cap_tests::configured_tool_limit_applies_to_each_upstream_independently",
        &[],
    ).await {
        return;
    }
    super::helpers::install_upstream_tool_limit_default(Some(3));
    let pool = UpstreamPool::new();
    for (name, count) in [("big", 5), ("small", 2)] {
        let names = (0..count)
            .map(|index| format!("{name}_{index:04}"))
            .collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let upstream: Arc<str> = Arc::from(name);
        let tools = test_upstream_tools(&upstream, &names);
        pool.catalog_write()
            .await
            .insert(name.to_string(), healthy_in_process_entry(upstream, tools));
    }
    let tools = pool.healthy_tools().await;
    let owners = || tools.iter().map(|tool| tool.upstream_name.to_string());
    assert_eq!(count_of(owners(), "big"), 3);
    assert_eq!(count_of(owners(), "small"), 2);
    assert_eq!(
        pool.healthy_tool_names_for_upstream("big").await,
        vec!["big_0000", "big_0001", "big_0002"]
    );
    super::helpers::install_upstream_tool_limit_default(None);
}

#[tokio::test]
async fn a_small_external_limit_preserves_built_in_peers_and_fleet_routes() {
    if crate::upstream::test_isolation::run(
        "upstream::pool::fleet_cap_tests::a_small_external_limit_preserves_built_in_peers_and_fleet_routes",
        &[],
    ).await {
        return;
    }
    super::helpers::install_upstream_tool_limit_default(Some(1));
    let pool = UpstreamPool::new();
    let builtin = super::helpers::in_process_upstream_name("fixture");
    for (name, names) in [
        (builtin.as_str(), vec!["router", "atomic_a", "atomic_b"]),
        ("external", vec!["read"]),
    ] {
        let upstream: Arc<str> = Arc::from(name);
        let tools = test_upstream_tools(&upstream, &names);
        pool.catalog_write()
            .await
            .insert(name.to_string(), healthy_in_process_entry(upstream, tools));
    }
    let tools = pool.healthy_tools().await;
    assert_eq!(
        count_of(
            tools.iter().map(|tool| tool.upstream_name.to_string()),
            &builtin
        ),
        3
    );
    assert_eq!(
        pool.healthy_tool_names_for_upstream(&builtin).await.len(),
        3
    );
    assert_eq!(
        pool.published_tool_catalog().await.unwrap().routes().len(),
        4
    );
}

#[tokio::test]
async fn a_full_server_leaves_the_resources_of_others_listed() {
    let pool = big_and_small(MAX_UPSTREAM_RESOURCES).await;

    let live = pool
        .list_upstream_resources_with_provenance_allowed(None)
        .await;
    let cached = pool.cached_upstream_resources_allowed(None).await;
    let live = || live.iter().map(|listed| listed.upstream_name.clone());
    let cached = || cached.iter().map(|(upstream, _)| upstream.clone());
    assert_eq!(count_of(live(), "big"), MAX_UPSTREAM_RESOURCES);
    assert_eq!(count_of(live(), "small"), 2, "live listing");
    assert_eq!(count_of(cached(), "big"), MAX_UPSTREAM_RESOURCES);
    assert_eq!(count_of(cached(), "small"), 2, "cached listing");
}

#[tokio::test]
async fn a_full_server_leaves_the_templates_of_others_listed() {
    let pool = big_and_small(MAX_UPSTREAM_RESOURCES).await;

    let listed = pool
        .list_upstream_resource_templates_with_provenance_allowed(None, &[])
        .await;
    let owners = || listed.iter().map(|listed| listed.upstream_name.clone());
    assert_eq!(count_of(owners(), "big"), MAX_UPSTREAM_RESOURCES);
    assert_eq!(count_of(owners(), "small"), 2);
}

#[tokio::test]
async fn a_full_server_leaves_the_prompts_of_others_listed() {
    let pool = big_and_small(MAX_UPSTREAM_PROMPTS).await;

    let live = pool.list_upstream_prompts(&[]).await;
    let cached = pool.cached_prompt_routes_allowed(None).await;
    let small = live
        .iter()
        .filter(|prompt| prompt.name.starts_with("small/"))
        .count();
    let cached = || cached.iter().map(|route| route.upstream_name.to_string());
    assert_eq!(live.len(), MAX_UPSTREAM_PROMPTS + 2);
    assert_eq!(small, 2, "live listing");
    assert_eq!(count_of(cached(), "small"), 2, "cached listing");
}

#[tokio::test]
async fn healthy_tools_are_sorted_before_the_global_cap_is_applied() {
    let pool = UpstreamPool::new();
    let upstream_name: Arc<str> = Arc::from("large");
    let names = (0..(MAX_UPSTREAM_TOOLS + 50))
        .rev()
        .map(|index| format!("tool_{index:04}"))
        .collect::<Vec<_>>();
    let name_refs = names.iter().map(String::as_str).collect::<Vec<_>>();
    let tools = test_upstream_tools(&upstream_name, &name_refs);
    let entry = healthy_in_process_entry(Arc::clone(&upstream_name), tools);
    pool.catalog
        .write()
        .await
        .insert("large".to_string(), entry);

    let listed = pool.healthy_tools().await;
    let listed_names = listed
        .iter()
        .map(|tool| tool.tool.name.as_ref())
        .collect::<Vec<_>>();

    assert_eq!(listed_names.len(), MAX_UPSTREAM_TOOLS);
    assert_eq!(listed_names.first().copied(), Some("tool_0000"));
    let last = format!("tool_{:04}", MAX_UPSTREAM_TOOLS - 1);
    assert_eq!(listed_names.last().copied(), Some(last.as_str()));
    assert!(listed_names.is_sorted());
}
