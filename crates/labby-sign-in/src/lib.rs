//! Signing in from the command line: to a Labby on another machine, and to the
//! MCP servers of a Labby that runs over stdio.
//!
//! The OAuth work itself is in `labby-auth`. This crate adds what needs an
//! installation and a person at a terminal: where a session is kept, the
//! browser, the local callback, and errors that say what to do next.

pub mod cli_session;
pub mod upstream_stdio;
