//! Shared dispatch for git skill sources (`[[skills.sources]]`).
//!
//! Lists each source with its sync status, fetches on demand, and adds or
//! removes sources in `config.toml`. Every action is admin-only: a source
//! decides what Labby serves as its own first-party skills.

mod catalog;
mod config_write;
mod dispatch;

use labby_primitives::plugin::{Category, PluginMeta};

pub use catalog::ACTIONS;
pub(crate) use config_write::Picked;
pub(crate) use dispatch::pick;
pub use dispatch::{dispatch, dispatch_for_agent};

/// Compile-time metadata for git skill sources.
pub const META: PluginMeta = PluginMeta {
    name: "skill_sources",
    display_name: "Skill Sources",
    description: "Ingest Agent Skills from git repositories and keep them in sync",
    category: Category::Bootstrap,
    docs_url: "https://github.com/dinglebear-ai/labby",
    required_env: &[],
    optional_env: &[],
    default_port: None,
    supports_multi_instance: false,
};
