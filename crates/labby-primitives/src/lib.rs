#![forbid(unsafe_code)]

//! Leaf crate of shared vocabulary types with **no internal workspace
//! dependencies**.
//!
//! The product (service catalog metadata) and the gateway-extraction crates
//! (`labby-gateway`, and transitively `labby-auth` / `labby-codemode` through
//! `labby-runtime`) need to agree on the same `ActionSpec`/`ParamSpec` types
//! and the same static SSRF preflight checks, without depending on each other.

pub mod access;
pub mod action;
pub mod digest;
pub mod mcp;
pub mod plugin;
pub mod plugin_ui;
pub mod product_credential;
pub mod ssrf;
pub mod trace;
