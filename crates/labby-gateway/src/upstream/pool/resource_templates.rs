//! The resource templates of one named upstream.
//!
//! The native MCP listing fans out to every shared upstream and leaves out a
//! failed one. A Code Mode script names its upstream, so this listing asks only
//! that one, also over a caller's own OAuth connection, and reports a failure.

use std::time::Instant;

use labby_runtime::gateway_config::UpstreamConfig;
use rmcp::model::ResourceTemplate;

use super::super::types::UpstreamCapability;
use super::UpstreamPool;
use super::capability::peer_declares_resources;
use super::capability_call::{CapabilityCallError, timed_capability_call};
use super::catalog_pagination;
use super::helpers::upstream_transport;
use super::logging::{
    UpstreamRequestLog, is_capability_unsupported, log_upstream_request_error,
    log_upstream_request_start,
};
use super::resources_list::{catalog_listing_timeout, rewrite_resource_template};
use super::tools::MAX_UPSTREAM_RESOURCES;

impl UpstreamPool {
    /// The templates CONFIG lists, named and addressed as Labby serves them.
    /// An upstream that has no templates, or does not know the method, lists
    /// none. SUBJECT is the caller an OAuth upstream is asked as.
    pub(crate) async fn upstream_resource_templates(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
    ) -> Result<Vec<ResourceTemplate>, CapabilityCallError> {
        let start = Instant::now();
        let upstream = config.name.as_str();
        let event = UpstreamRequestLog::resource_templates_list(upstream, subject.is_some())
            .with_transport(upstream_transport(config));
        log_upstream_request_start(event);
        let peer = if let Some(subject) = subject {
            self.acquire_subject_peer(config, subject)
                .await
                .map_err(|error| {
                    log_upstream_request_error(
                        event,
                        start.elapsed().as_millis(),
                        "upstream_connect_error",
                        Some(&error),
                        None,
                        None,
                    );
                    let message = error.to_string();
                    self.rate_limited_connect_error(config, subject, &message)
                        .unwrap_or(CapabilityCallError::Transport { message })
                })?
        } else {
            self.acquire_request_peer(
                upstream,
                UpstreamCapability::Resources,
                "resources.templates.list",
            )
            .await
            .unwrap_or_else(|| {
                Err(CapabilityCallError::Transport {
                    message: format!("upstream `{upstream}` is not connected"),
                })
            })?
        };
        if !peer_declares_resources(&peer) {
            return Ok(Vec::new());
        }
        let deadline = catalog_listing_timeout(self.request_timeout);
        let listing = async {
            match catalog_pagination::list_resource_templates(
                &peer,
                deadline,
                MAX_UPSTREAM_RESOURCES,
            )
            .await
            {
                Err(catalog_pagination::CatalogPaginationError::Service(error))
                    if is_capability_unsupported(&error) =>
                {
                    Ok(Vec::new())
                }
                listed => listed.map_err(|error| error.into_service_error(upstream)),
            }
        };
        let mut templates = timed_capability_call(
            self,
            upstream,
            UpstreamCapability::Resources,
            event,
            start,
            listing,
            |templates: &Vec<ResourceTemplate>| catalog_pagination::serialized_len(templates),
            subject,
            |error| format!("upstream resource template listing failed: {error}"),
            format!(
                "upstream resource template listing timed out after {}ms",
                deadline.as_millis()
            ),
        )
        .await?;
        for template in &mut templates {
            rewrite_resource_template(template, upstream);
        }
        Ok(templates)
    }
}
