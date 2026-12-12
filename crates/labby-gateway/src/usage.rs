//! Gateway call-usage telemetry: a small SQLite-backed store recording every
//! tool/resource/prompt call proxied through the upstream pool, every skill
//! read and snippet run Labby serves, plus the aggregation queries backing the
//! `gateway.usage.*` actions.

pub mod query;
pub mod store;
pub mod types;

pub use store::UsageStore;
pub use types::{
    CAPABILITY_SKILLS, CAPABILITY_SNIPPETS, CAPABILITY_TOOLS, LABBY_ORIGIN, UNRESOLVED_NAME,
    UpstreamCallRecord,
};
