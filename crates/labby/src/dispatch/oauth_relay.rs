//! Shared dispatch for OAuth callback relay machines.
//!
//! Lists, checks and changes the machines this Labby can pass an OAuth sign-in
//! callback on to. Machines come from two places: the public relay registry,
//! which these actions change, and `[oauth.machines]` in `config.toml`, which
//! `labby auth relay local` uses and which is only read here. Every action is
//! admin-only: a relay machine receives one-time sign-in codes.

mod catalog;
mod dispatch;
mod view;

#[cfg(test)]
mod tests;

use labby_primitives::plugin::{Category, PluginMeta};

pub use catalog::ACTIONS;
pub use dispatch::{dispatch, dispatch_with_manager};

/// Compile-time metadata for OAuth relay machines.
pub const META: PluginMeta = PluginMeta {
    name: "oauth_relay",
    display_name: "OAuth Relay",
    description: "Manage and check the machines OAuth sign-in callbacks are passed on to",
    category: Category::Bootstrap,
    docs_url: "https://github.com/dinglebear-ai/labby",
    required_env: &[],
    optional_env: &[],
    default_port: None,
    supports_multi_instance: false,
};
