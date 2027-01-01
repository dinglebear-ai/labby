//! MCP interceptors (SEP-2624, experimental): check, change or record calls
//! passing through Labby.
//!
//! Labby is the invoker. Interceptors live on connected servers and run only
//! when the operator lists them under
//! `[mcp.extensions.interceptors]`. The wire contract and
//! the order of the steps follow the revision in `McpExtension::Interceptors`.
//!
//! - [`wire`]: what goes over the connection.
//! - [`policy`]: one listed interceptor with its declared and configured policy
//!   resolved.
//! - [`run`]: the order, blocking and failure rules, over an abstract
//!   [`run::InterceptorLink`].
//! - [`host`]: the gateway manager's side, discovery included.
//!
//! Labby keeps no payload: a recording interceptor (a sink) decides what it
//! stores. Labby logs who ran and what was decided, and counts it for the
//! status report.

pub mod host;
mod payload;
pub mod policy;
pub mod run;
pub mod status;
pub mod wire;

pub use host::{InterceptTarget, InterceptedCall};
pub use run::{InterceptorRefusal, RefusalCause};
