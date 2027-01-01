//! What is kept of Code Mode runs whose caller holds a handle.
//!
//! A run that outlives its request, as an MCP task or while it waits for the
//! caller's answer, lives in this process. [`RunStore`] keeps on disk what a
//! later process needs to say what became of it: the final result, or else
//! which calls ended, which may have taken effect without an answer, and which
//! waited for a person. Nothing here runs a script or a call again.

mod recorder;
mod store;

pub use recorder::{RunOutcome, RunRecorder};
pub use store::{RunStore, SCHEMA_VERSION, StoredCall, StoredCallState, StoredRun, StoredRunState};

#[cfg(test)]
mod tests;
