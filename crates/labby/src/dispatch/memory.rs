//! Shared dispatch for Memory: save, find, list, edit and forget the facts that
//! a person keeps in Labby.
//!
//! [`crate::memory`] holds the facts and their rules. Every action runs for the
//! verified caller and reaches only that person's facts. An agent works for its
//! person, except that it cannot import facts or turn memory on or off.

mod catalog;
mod dispatch;

use labby_primitives::plugin::{Category, PluginMeta};

pub use catalog::ACTIONS;
pub use dispatch::dispatch;
pub(crate) use dispatch::{Caller, authorize, dispatch_for_owner, required_capability};

/// Compile-time metadata for Memory.
pub const META: PluginMeta = PluginMeta {
    name: "memory",
    display_name: "Memory",
    description: "Remember facts for a person and find the ones that fit",
    category: Category::Bootstrap,
    docs_url: "https://github.com/dinglebear-ai/labby",
    required_env: &[],
    optional_env: &[],
    default_port: None,
    supports_multi_instance: false,
};
