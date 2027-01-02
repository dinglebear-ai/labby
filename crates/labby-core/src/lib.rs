//! What the rest of Labby stands on: its settings, where an installation keeps
//! its files, and the small helpers that every service uses.
//!
//! It knows nothing of the services or of the command line, MCP and HTTP
//! surfaces.

pub mod built_in_services;
pub mod config;
pub mod helpers;
pub mod installation;
pub mod proxy_config;
