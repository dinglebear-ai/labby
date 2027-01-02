//! Labby's settings. Reading and writing them lives in `labby-core`; following
//! changes while Labby runs needs the running services, so it lives here.

pub use labby_core::config::*;

#[cfg(feature = "gateway")]
pub(crate) mod watch;

#[cfg(test)]
mod tests;
