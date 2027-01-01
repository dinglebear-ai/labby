//! Passing an OAuth callback on to the machine that started the sign-in.
//!
//! `local_relay` listens on this computer's loopback address and forwards to
//! one target. `public_relay` is the registry of machines behind Labby's public
//! callback address, and the forwarder for it. Both use the same header policy.
//! The routes and commands for them are in `labby`.

pub mod error;
pub mod header_filter;
pub mod local_relay;
pub mod public_relay;
pub mod target;
