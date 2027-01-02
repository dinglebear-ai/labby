#![recursion_limit = "256"]
#![allow(clippy::multiple_crate_versions)]
#![cfg_attr(
    test,
    allow(
        clippy::await_holding_lock,
        clippy::bool_assert_comparison,
        clippy::err_expect,
        clippy::float_cmp,
        clippy::items_after_test_module,
        clippy::iter_on_single_items,
        clippy::manual_string_new,
        clippy::mem_replace_option_with_some,
        clippy::needless_borrows_for_generic_args,
        clippy::needless_raw_string_hashes,
        clippy::panic,
        clippy::single_char_pattern,
        clippy::single_element_loop,
        clippy::zombie_processes,
    )
)]

//! Core Labby runtime, command, API, gateway, setup, and operator surfaces.

#[cfg(feature = "gateway")]
pub(crate) mod a2ui;
#[allow(dead_code)]
mod access;
#[allow(unreachable_pub)]
pub mod api;
pub(crate) mod app_assets;
pub(crate) mod app_catalog;
pub(crate) mod app_manifest;
pub mod catalog;
#[cfg(feature = "skills")]
pub(crate) mod chat_library;
#[allow(unreachable_pub)]
pub mod cli;
#[cfg(target_os = "linux")]
mod cli_mcp;
pub(crate) mod composition;
pub mod config;
#[cfg(feature = "gateway")]
pub(crate) mod discover;
#[allow(unreachable_pub)]
pub mod dispatch;
#[allow(unreachable_pub)]
pub mod docs;
pub mod durable_state;
pub(crate) mod elicitation;
mod entrypoint;
#[allow(dead_code)]
pub(crate) mod file_stash;
pub(crate) mod http_connections;
pub(crate) mod in_place;
pub mod installation;
pub(crate) mod integration_identity;
#[cfg(feature = "gateway")]
#[allow(unreachable_pub)]
pub mod live_gateway;
#[allow(dead_code)]
pub mod log_fmt;
#[allow(unreachable_pub)]
pub mod mcp;
pub(crate) mod memory;
pub mod net;
pub(crate) mod notifications;
#[allow(unreachable_pub)]
pub mod oauth;
#[allow(unreachable_pub)]
pub mod observability;
#[cfg(feature = "gateway")]
pub(crate) mod openapi_registration;
pub use labby_output as output;
#[cfg(feature = "skills")]
pub(crate) mod plugin_layout;
#[cfg(feature = "skills")]
mod plugin_servers;
#[allow(unreachable_pub)]
pub mod process;
#[allow(unreachable_pub)]
pub mod proxy;
#[allow(unreachable_pub)]
pub mod registry;
#[doc(hidden)]
pub mod restart_listener;
pub(crate) mod runtime_health;
mod self_update;
#[cfg(feature = "skills")]
pub(crate) mod skills;
mod stdio_sandbox;
pub(crate) mod storage_health;
#[cfg(test)]
pub mod test_support;
#[doc(hidden)]
pub mod testkit;
pub(crate) mod tool_names;
#[cfg(unix)]
pub(crate) mod unix_listener;

pub use entrypoint::run;
