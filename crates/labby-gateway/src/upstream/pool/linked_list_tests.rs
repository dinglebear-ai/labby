//! Prompts and templates of a link, asked for by an agent or by a Labby.

use std::sync::Mutex as StdMutex;

use rmcp::model::{
    ListPromptsResult, ListResourceTemplatesResult, PaginatedRequestParams, Prompt,
    ResourceTemplate, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};

use super::*;
use crate::upstream::pool::linked_wire::{instance_id, marked_via, pass_on};
use crate::upstream::pool::testsupport::named_test_upstream_config;

/// A Labby `far` with a prompt and a template of its own and one from `third`.
#[derive(Clone, Default)]
struct FarLabby {
    asked: Arc<StdMutex<Vec<(&'static str, Vec<String>)>>>,
}

impl FarLabby {
    fn note(&self, list: &'static str, context: &RequestContext<RoleServer>) {
        let via = marked_via(Some(&context.meta));
        self.asked.lock().expect("asked").push((list, via));
    }

    fn asked(&self) -> Vec<(&'static str, Vec<String>)> {
        std::mem::take(&mut self.asked.lock().expect("asked"))
    }
}

fn from_third() -> Option<rmcp::model::MetaObject> {
    serde_json::from_value(serde_json::json!({ LINKED_EXTENSION_KEY: { "path": ["third"] } })).ok()
}

impl ServerHandler for FarLabby {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder()
            .enable_prompts()
            .enable_resources()
            .build();
        capabilities.extensions = serde_json::from_value(
            serde_json::json!({ LINKED_EXTENSION_KEY: { "list": true, "instance": "far" } }),
        )
        .ok();
        ServerConfig::new(capabilities)
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        self.note("prompts", &context);
        let mut third = Prompt::new("third/plan", None::<String>, None);
        third.meta = from_third();
        Ok(ListPromptsResult::with_all_items(vec![
            Prompt::new("plan", None::<String>, None),
            third,
        ]))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        self.note("templates", &context);
        Ok(ListResourceTemplatesResult::with_all_items(vec![
            ResourceTemplate::new("far://{id}", "own"),
        ]))
    }
}

async fn linked_pool() -> (Arc<UpstreamPool>, FarLabby) {
    let pool = Arc::new(UpstreamPool::new());
    let far = FarLabby::default();
    pool.install_prompt_server_for_tests("far", far.clone())
        .await;
    *pool.resource_upstreams.write().await = vec!["far".into()];
    (pool, far)
}

async fn prompts(pool: &UpstreamPool, via: &[String]) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    pool.list_upstream_prompts_with_provenance_allowed_until(&[], None, deadline, via)
        .await
        .into_iter()
        .filter_map(|mut listed| {
            pass_on(&mut listed.prompt.meta, via).then_some(listed.native_name)
        })
        .collect()
}

fn via(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

/// What an answer for the Labbys IDS does first.
async fn warm(pool: &Arc<UpstreamPool>, ids: &[&str]) {
    let (here, links) = pool.split_links(None, &via(ids)).await;
    assert!(here.is_empty());
    pool.ensure_prompt_snapshots_allowed(Some(&links)).await;
}

#[tokio::test]
async fn an_answer_to_a_labby_takes_the_prompts_of_links_from_the_cache() {
    let (pool, far) = linked_pool().await;
    let me = vec![instance_id().to_owned()];
    // Never listed: asked once, in this Labby's own name, and then not again.
    warm(&pool, &["near"]).await;
    assert_eq!(far.asked(), [("prompts", me.clone())]);
    warm(&pool, &["near"]).await;
    assert_eq!(
        prompts(&pool, &via(&["near"])).await,
        ["plan", "third/plan"]
    );
    // What leads back to the Labby that asks is left out.
    assert_eq!(prompts(&pool, &via(&["third"])).await, ["plan"]);
    assert_eq!(prompts(&pool, &via(&["far"])).await, [""; 0]);
    assert_eq!(far.asked(), []);
    // An agent still gets the current list.
    assert_eq!(prompts(&pool, &[]).await, ["plan", "third/plan"]);
    assert_eq!(far.asked(), [("prompts", me)]);
}

#[tokio::test]
async fn a_labby_that_waits_for_the_answer_is_not_asked() {
    let (pool, far) = linked_pool().await;
    warm(&pool, &["far"]).await;
    let templates = async |via: &[String]| {
        pool.list_upstream_resource_templates_with_provenance_allowed(None, via)
            .await
            .len()
    };
    assert_eq!(templates(&via(&["near", "far"])).await, 0);
    assert_eq!(far.asked(), []);
    assert_eq!(templates(&via(&["near"])).await, 1);
    let asked = vec!["near".to_owned(), instance_id().to_owned()];
    assert_eq!(far.asked(), [("templates", asked)]);
}

#[tokio::test]
async fn an_upstream_with_prompts_off_is_not_asked_for_them() {
    let (pool, far) = linked_pool().await;
    let mut config = named_test_upstream_config("far");
    config.proxy_prompts = false;
    pool.configured_upstreams.insert("far".into(), config);
    pool.ensure_prompt_snapshots_allowed(None).await;
    assert_eq!(prompts(&pool, &[]).await, [""; 0]);
    assert_eq!(far.asked(), []);
}

#[tokio::test]
async fn a_link_named_by_a_script_is_told_not_to_ask_back() {
    let (pool, far) = linked_pool().await;
    let listed = pool
        .upstream_resource_templates(&named_test_upstream_config("far"), None)
        .await
        .expect("lists");
    assert_eq!(listed[0].uri_template, "lab://upstream/far/far://{id}");
    assert_eq!(far.asked(), [("templates", vec![instance_id().to_owned()])]);
}
