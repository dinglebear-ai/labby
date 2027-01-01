//! Replacing the running Labby without cutting off what it does.
//!
//! The controller, `labby host service restart`, runs as root beside the
//! service. It asks the running Labby over a private socket ([`control`]) to
//! close its door once nothing runs, and only then has systemd restart it.
//! With a new version it leaves an [`order`] for the process that starts next.
//! That one copies the state ([`state_copy`]) before it opens any of it, comes
//! up with its door held, and serves only once the controller has seen that it
//! is healthy. If it never is, the controller puts back the old program and the
//! copied state, and no request was answered from the state that is thrown
//! away.
//!
//! See `docs/design/IN_PLACE_UPDATES.md`.

#[cfg(target_os = "linux")]
pub(crate) mod control;
pub(crate) mod door;
#[cfg(target_os = "linux")]
pub(crate) mod order;
#[cfg(target_os = "linux")]
pub(crate) mod state_copy;

#[cfg(target_os = "linux")]
pub(crate) use start::{Startup, start};

/// The first thing that a starting server does.
#[cfg(target_os = "linux")]
mod start;
