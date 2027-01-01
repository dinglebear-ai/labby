//! Shared dispatch for Discover: look for MCP servers, skills and plugins in the
//! MCP Registry, skills.sh, the public Claude and Codex marketplaces and the
//! repositories in Stash, and add what is found.
//!
//! [`crate::discover`] reads and merges them. Adding goes through the gateway's
//! own `gateway.add` and the skill sources' own config edits, so their checks
//! apply. Every action is admin-only: it reaches out from the machine Labby is
//! on, and what it adds runs there.

mod add;
mod catalog;
mod dispatch;

use labby_primitives::plugin::{Category, PluginMeta};

pub use catalog::ACTIONS;
pub use dispatch::{dispatch, dispatch_for_agent};

/// Compile-time metadata for Discover.
pub const META: PluginMeta = PluginMeta {
    name: "discover",
    display_name: "Discover",
    description: "Find MCP servers, skills and plugins in public lists and Stash repositories, and add them",
    category: Category::Bootstrap,
    docs_url: "https://github.com/dinglebear-ai/labby",
    required_env: &[],
    optional_env: &[],
    default_port: None,
    supports_multi_instance: false,
};
