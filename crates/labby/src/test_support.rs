//! Shared test utilities for the `lab` binary crate.
//!
//! Only compiled in `#[cfg(test)]` builds. Import via `use crate::test_support::*;`.

use std::sync::Mutex;

pub use labby_access::test_support::logs::{
    SharedBuf, TRACING_TEST_LOCK, captured_logs, rebuild_tracing_interest_cache,
};

/// Serializes tests that mutate the process-global MCP catalog coalescer and
/// churn counters. The production state is intentionally process-global, so
/// module-local locks do not prevent one parallel test from resetting another's
/// pending notification or in-flight call gauge.
pub static CATALOG_TEST_LOCK: Mutex<()> = Mutex::new(());
