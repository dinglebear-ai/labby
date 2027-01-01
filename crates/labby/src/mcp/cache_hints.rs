//! Cache times of connected servers, passed on to the app.
//!
//! Every answer stays `private`: what a caller may see depends on Labby's own
//! access rules, whatever the server said about sharing. A merged list says it
//! is fresh only while every server behind it does, and never for longer than
//! `MAX_LIST_TTL_MS`.

use rmcp::RoleServer;
use rmcp::model::{CacheScope, ReadResourceRequestParams, ReadResourceResult};
use rmcp::service::RequestContext;

use crate::mcp::server::LabMcpServer;

#[cfg(feature = "gateway")]
pub(crate) use labby_gateway::upstream::pool::catalog_freshness::UpstreamListing;

/// The lists, for a build without connected servers.
#[cfg(not(feature = "gateway"))]
#[derive(Clone, Copy)]
pub(crate) enum UpstreamListing {
    Tools,
    Prompts,
    Resources,
    ResourceTemplates,
}

/// Longest time passed on for a read: a day.
const MAX_READ_TTL_MS: u64 = 86_400_000;

/// Cache hints for a read. A connected server's `ttlMs` is kept; Labby's own
/// resources set none and get OWN_TTL_MS. The answer to a question is not part
/// of a client's cache key, so a read that carried one is never fresh.
pub(crate) fn with_read_hints(
    result: ReadResourceResult,
    request: &ReadResourceRequestParams,
    own_ttl_ms: u64,
) -> ReadResourceResult {
    let answered = request.input_responses.is_some() || request.request_state.is_some();
    let ttl_ms = if answered {
        0
    } else {
        result
            .ttl_ms
            .map_or(own_ttl_ms, |ttl| ttl.min(MAX_READ_TTL_MS))
    };
    result
        .with_ttl_ms(ttl_ms)
        .with_cache_scope(CacheScope::Private)
}

impl LabMcpServer {
    /// `ttlMs` for the list that LISTING names, as this caller gets it.
    #[cfg(feature = "gateway")]
    pub(crate) async fn merged_list_ttl_ms(
        &self,
        listing: UpstreamListing,
        context: &RequestContext<RoleServer>,
    ) -> u64 {
        use crate::mcp::context::{
            auth_context_from_extensions, oauth_upstream_subject_for_request,
        };
        let Some(manager) = &self.gateway_manager else {
            return 0;
        };
        // Connected tools are not in the list then, and Labby's own can change
        // with any setting.
        if listing == UpstreamListing::Tools && self.code_mode_visibility().await.hides_raw_tools()
        {
            return 0;
        }
        // An agent that saves a file expects it in its next list.
        if listing == UpstreamListing::Resources && self.file_stash_resources_visible(context) {
            return 0;
        }
        let Some(pool) = manager.current_pool().await else {
            return 0;
        };
        let subject = self
            .route_oauth_subject(oauth_upstream_subject_for_request(
                auth_context_from_extensions(&context.extensions),
                self.request_subject(context),
            ))
            .map(std::borrow::Cow::into_owned);
        let sources = manager
            .current_config()
            .await
            .upstream
            .iter()
            .filter(|config| {
                config.enabled
                    && self.route_scope.allows_upstream(&config.name)
                    && match listing {
                        UpstreamListing::Tools => true,
                        UpstreamListing::Prompts => config.proxy_prompts,
                        UpstreamListing::Resources => config.proxy_resources,
                        // Labby lists no templates of servers that each
                        // person signs in to.
                        UpstreamListing::ResourceTemplates => {
                            config.proxy_resources && config.oauth.is_none()
                        }
                    }
            })
            .map(|config| {
                let subject = config.oauth.as_ref().and(subject.clone());
                (config.name.clone(), subject)
            })
            .collect::<Vec<_>>();
        pool.merged_list_ttl_ms(listing, &sources).await
    }

    #[cfg(not(feature = "gateway"))]
    #[allow(clippy::unused_async)]
    pub(crate) async fn merged_list_ttl_ms(
        &self,
        _listing: UpstreamListing,
        _context: &RequestContext<RoleServer>,
    ) -> u64 {
        0
    }
}

#[cfg(test)]
#[path = "cache_hints_tests.rs"]
mod tests;
