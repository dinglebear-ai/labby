//! SEP-2624 wire types, as far as an invoker needs them.

use labby_runtime::mcp_extensions::interceptors::{
    InterceptorHook, InterceptorMode, InterceptorPhase, InterceptorPriority,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const INTERCEPTORS_EXTENSION_ID: &str = "io.modelcontextprotocol/interceptors";
pub const METHOD_LIST: &str = "interceptors/list";
/// Singular in the draft; the working group is considering the plural.
pub const METHOD_INVOKE: &str = "interceptor/invoke";
/// `_meta` key on an invocation naming the server whose call is intercepted,
/// which the draft's `context` has no field for.
pub const INTERCEPTED_SERVER_META_KEY: &str = "ai.dinglebear.labby/interceptedServer";

pub const EVENT_TOOLS_CALL: &str = "tools/call";
pub const EVENT_PROMPTS_GET: &str = "prompts/get";
pub const EVENT_RESOURCES_READ: &str = "resources/read";
/// The events Labby runs interceptors for.
pub const SUPPORTED_EVENTS: [&str; 3] = [EVENT_TOOLS_CALL, EVENT_PROMPTS_GET, EVENT_RESOURCES_READ];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum InterceptorKind {
    Validation,
    Mutation,
    Sink,
}

/// One entry of `interceptors/list`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterceptorDescriptor {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(rename = "type")]
    pub kind: InterceptorKind,
    pub hooks: Vec<InterceptorHook>,
    #[serde(default)]
    pub mode: Option<InterceptorMode>,
    #[serde(default)]
    pub fail_open: Option<bool>,
    #[serde(default)]
    pub priority_hint: Option<InterceptorPriority>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvokeParams<'a> {
    pub name: &'a str,
    pub event: &'a str,
    pub phase: InterceptorPhase,
    pub payload: &'a Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<&'a serde_json::Map<String, Value>>,
    pub timeout_ms: u64,
    pub context: &'a InvokeContext,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvokeContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<Principal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    pub timestamp: String,
}

/// The caller, as the redacted tag Labby's own usage records use.
#[derive(Debug, Clone, Serialize)]
pub struct Principal {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ValidationMessage {
    #[serde(default)]
    pub path: Option<String>,
    pub message: String,
    #[serde(default)]
    pub severity: Option<Severity>,
}

/// The result of one invocation. `type` decides which fields must be there.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum InvokeResult {
    Validation {
        valid: bool,
        #[serde(default)]
        severity: Option<Severity>,
        #[serde(default)]
        messages: Vec<ValidationMessage>,
    },
    Mutation {
        modified: bool,
        #[serde(default)]
        payload: Option<Value>,
    },
    Sink {
        #[serde(default)]
        recorded: bool,
    },
}
