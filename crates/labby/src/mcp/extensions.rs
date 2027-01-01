//! Announces and routes the optional MCP extensions Labby implements itself.
//!
//! `labby_runtime::mcp_extensions` holds each extension's setting, pinned
//! specification revision and capability keys. This module is where one meets
//! the MCP server: [`LabMcpServer::announce_extensions`] adds the enabled ones
//! to Labby's capabilities, [`LabMcpServer::handle_extension_request`] serves
//! their methods, and [`client_settings`] says what the calling app declared.
//!
//! Extensions of connected servers stay in `extension_proxy.rs`. Labby's own
//! handlers run first.

use labby_runtime::mcp_extensions::{McpExtension, enabled};
use rmcp::model::{CustomRequest, CustomResult, JsonObject, ServerCapabilities};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};

use crate::mcp::server::LabMcpServer;

/// The settings object the calling app declared for `key`, one of the
/// extension's `client_keys`. `None` when the extension is off or the app did
/// not declare it, so nothing of it may be sent.
#[allow(dead_code)] // The first extension to read a client key uses it.
pub(crate) fn client_settings(
    context: &RequestContext<RoleServer>,
    extension: McpExtension,
    key: &str,
) -> Option<JsonObject> {
    if !enabled(extension) || !extension.spec().client_keys.contains(&key) {
        return None;
    }
    let declared = context
        .meta
        .client_capabilities()
        .or_else(|| Some(context.peer.peer_info()?.capabilities.clone()))?;
    declared.extensions?.get(key).cloned()
}

impl LabMcpServer {
    /// Capability entries of one enabled extension: each key from its
    /// `server_keys` with the settings to announce. Return nothing while this
    /// server cannot serve the extension.
    fn extension_capabilities(&self, extension: McpExtension) -> Vec<(&'static str, JsonObject)> {
        match extension {
            #[cfg(feature = "gateway")]
            McpExtension::Labels => super::labels::capabilities(),
            #[cfg(not(feature = "gateway"))]
            McpExtension::Labels => Vec::new(),
            #[cfg(feature = "gateway")]
            McpExtension::OpenAi => {
                if super::openai::served_on(&self.registry, &self.route_scope) {
                    vec![(
                        labby_gateway::upstream::pool::extensions::MENTIONS_EXTENSION_ID,
                        super::openai::mentions_capability(),
                    )]
                } else {
                    Vec::new()
                }
            }
            #[cfg(not(feature = "gateway"))]
            McpExtension::OpenAi => Vec::new(),
            McpExtension::Filesystems => super::resource_operations::capabilities(),
            McpExtension::Interceptors | McpExtension::Dpop => Vec::new(),
        }
    }

    /// Add every enabled extension to the capabilities that `initialize` and
    /// `server/discover` return.
    pub(crate) fn announce_extensions(&self, capabilities: &mut ServerCapabilities) {
        for extension in McpExtension::ALL.into_iter().filter(|one| enabled(*one)) {
            for (key, settings) in self.extension_capabilities(extension) {
                debug_assert!(extension.spec().server_keys.contains(&key), "{key}");
                capabilities
                    .extensions
                    .get_or_insert_with(Default::default)
                    .insert(key.to_owned(), settings);
            }
        }
    }

    /// Serve a method of an enabled extension. `None` leaves the method to
    /// connected servers, and then to `-32601`. Call it on the caller's view
    /// of the server, so the route's limits apply.
    pub(crate) async fn handle_extension_request(
        &self,
        request: &CustomRequest,
        context: &RequestContext<RoleServer>,
    ) -> Option<Result<CustomResult, ErrorData>> {
        // One arm per method, guarded by the extension's switch.
        if enabled(McpExtension::Filesystems)
            && let Some(method) = super::resource_operations::Method::parse(&request.method)
        {
            return Some(
                self.handle_resource_operation(method, request, context)
                    .await,
            );
        }
        None
    }
}

#[cfg(test)]
#[path = "extensions_tests.rs"]
mod tests;
