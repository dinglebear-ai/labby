//! Ephemeral stdio MCP proxy runtime.

pub mod command;
pub use labby_core::proxy_config as config;
#[cfg(feature = "gateway")]
pub mod mcp_json;
#[cfg(feature = "gateway")]
pub mod oauth;
#[cfg(feature = "gateway")]
pub mod runtime;
#[cfg(feature = "gateway")]
pub mod tailscale;

#[cfg(test)]
#[cfg(feature = "gateway")]
mod runtime_tests;
