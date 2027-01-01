//! Shared dispatch for A2UI: read Labby's component catalogs, check a surface
//! against them, and show one.
//!
//! `crate::a2ui` holds the catalogs and the check. Labby keeps no surfaces here: a
//! saved one is a Stash file like any other.

mod catalog;
mod dispatch;

use labby_primitives::plugin::{Category, PluginMeta};

pub use catalog::ACTIONS;
pub use dispatch::dispatch;
pub(crate) use dispatch::{SHOW, take_surface};

/// Compile-time metadata for A2UI.
pub const META: PluginMeta = PluginMeta {
    name: "a2ui",
    display_name: "A2UI",
    description: "Make interfaces that a client draws itself: read the component catalogs, check an A2UI surface, and show it",
    category: Category::Bootstrap,
    docs_url: "https://a2ui.org",
    required_env: &[],
    optional_env: &[],
    default_port: None,
    supports_multi_instance: false,
};
