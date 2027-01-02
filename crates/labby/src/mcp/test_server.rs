//! The MCP server that tests start from.

use std::sync::Arc;

use super::route_scope::McpRouteScope;
use super::server::LabMcpServer;

impl LabMcpServer {
    /// A server on the root route with every built-in service, no gateway and
    /// blocked access and Stash stores. Override what the test is about.
    pub(crate) fn for_test() -> Self {
        Self {
            registry: Arc::new(crate::registry::build_default_registry()),
            access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
            installation_id: None,
            file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
            #[cfg(feature = "gateway")]
            gateway_manager: None,
            peers: Default::default(),
            code_mode_app_state: Default::default(),
            last_listed_tool_contract: Default::default(),
            route_runtime: Default::default(),
            #[cfg(feature = "gateway")]
            client_registry: Default::default(),
            transport_label: "test",
            route_scope: McpRouteScope::Root,
            relay_session_id: 0,
            noted_caller: Default::default(),
            code_mode_widget_callbacks_enabled_for_test: false,
        }
    }
}
