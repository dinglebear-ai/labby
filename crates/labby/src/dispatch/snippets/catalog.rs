use labby_primitives::action::{ActionSpec, ParamSpec};
use schemars::JsonSchema;
use std::path::PathBuf;

#[allow(dead_code)]
#[derive(JsonSchema)]
struct SnippetListSchema {
    snippets: Vec<labby_codemode::snippet::store::SnippetInfo>,
    diagnostics: Vec<labby_codemode::snippet::store::SnippetDiagnostic>,
    diagnostics_omitted: usize,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct SnippetPromotionResultSchema {
    execution_id: String,
    source: SnippetPromotionSourceSchema,
    snippet: labby_codemode::snippet::store::SnippetInfo,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct SnippetPromotionSourceSchema {
    created_at_ms: i64,
    is_admin: bool,
    surface: String,
    route_scope: String,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct SnippetValidationSchema {
    valid: bool,
    name: String,
    mode: String,
    source: Option<labby_codemode::snippet::store::SnippetSource>,
    path: Option<PathBuf>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
#[serde(untagged)]
enum SnippetTestResultSchema {
    Mock(Box<labby_codemode::snippet::harness::SnippetFixtureReport>),
    Single(Box<SnippetTestSingleSchema>),
    All(SnippetTestAllSchema),
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct SnippetTestSingleSchema {
    mode: String,
    metrics: serde_json::Value,
    name: String,
    passed: bool,
    response: labby_codemode::CodeModeExecutionResponse,
    receipt_status: String,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct SnippetTestAllSchema {
    passed: bool,
    results: Vec<SnippetTestItemSchema>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct SnippetTestItemSchema {
    name: String,
    passed: bool,
    mode: Option<String>,
    metrics: Option<serde_json::Value>,
    failures: Option<Vec<String>>,
    trace_truncated: Option<bool>,
    error: Option<AgentErrorEnvelopeSchema>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct AgentErrorEnvelopeSchema {
    contract_version: u32,
    kind: String,
    message: String,
    origin: labby_runtime::agent_error::AgentErrorOrigin,
    recovery: labby_runtime::agent_error::AgentRecoveryAdvice,
    side_effects: labby_runtime::agent_error::AgentSideEffectRisk,
    service: Option<String>,
    action: Option<String>,
    tool: Option<String>,
    upstream: Option<String>,
    command: Option<String>,
    prompt: Option<String>,
    resource: Option<String>,
    cause: Option<String>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct SnippetExecutionResponseSchema {
    #[serde(flatten)]
    response: labby_codemode::CodeModeExecutionResponse,
    receipt_status: String,
}

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec::new("help", "Show this action catalog", "Catalog"),
    ActionSpec::new("schema", "Return the parameter schema for a named action", "Schema").params(&[ParamSpec::required("action", "string", "Action name to describe")]),
    ActionSpec::new("snippets.list", "List built-in and user executable Code Mode snippets", "SnippetList").output(labby_primitives::action::schema_for::<SnippetListSchema>),
    ActionSpec::new("snippets.get", "Return one snippet body and metadata", "ResolvedSnippet").admin().params(&[ParamSpec::required("name", "string", "Snippet name")]).output(
            labby_primitives::action::schema_for::<labby_codemode::snippet::store::ResolvedSnippet>),
    ActionSpec::new("snippets.preview", "Inspect current snippet metadata and owner-scoped replay drift without executing JavaScript or upstream tools", "SnippetPreview").admin().params(&[
            ParamSpec::optional("name", "string", "Snippet name; mutually exclusive with execution_id"),
            ParamSpec::optional("execution_id", "string", "Owner-scoped historical execution for replay comparison"),
            ParamSpec::optional("params", "object", "Ephemeral caller-supplied inputs; never recovered from receipts"),
        ]).output(labby_primitives::action::schema_for::<super::preview::SnippetPreview>),
    ActionSpec::new("snippets.replay", "Explicitly rerun the current snippet with new inputs after guarding its preview and acknowledging all drift", "CodeModeExecutionResponse").admin().destructive().params(&[
            ParamSpec::required("execution_id", "string", "Owner-scoped historical execution"),
            ParamSpec::required("params", "object", "Required caller-supplied inputs; receipts contain no input payloads"),
            ParamSpec::required("expected_preview_fingerprint", "string", "Fingerprint of the current replay preview"),
            ParamSpec::required("acknowledged_drift", "array", "Exact set of current changed or unverifiable drift field names"),
        ]).output(labby_primitives::action::schema_for::<SnippetExecutionResponseSchema>),
    ActionSpec::new("snippets.exec", "Execute a snippet through gateway Code Mode", "CodeModeExecutionResponse").params(&[
            ParamSpec::required("name", "string", "Snippet name"),
            ParamSpec::optional("body", "string", "Optional ephemeral caller-selected source; validated and executed with receipts without publishing it. Cannot combine with a saved-source preview guard."),
            ParamSpec::optional("source_format", "string", "Inline body format: markdown (default) or javascript for legacy bare .js source. Frontmatter declarations remain authoritative in either format."),
            ParamSpec::optional("params", "object", "Input object passed to the snippet async function"),
            ParamSpec::optional("expected_preview_fingerprint", "string", "Optional current preview fingerprint; stale source, input, scope, runtime or tool metadata fails before execution"),
        ]).output(labby_primitives::action::schema_for::<SnippetExecutionResponseSchema>),
    ActionSpec::new("snippets.receipt", "Read bounded execution metadata in the original caller and route scope", "SnippetExecutionReceipt").admin().params(&[ParamSpec::required("execution_id", "string", "Saved snippet execution identifier")]).output(
            labby_primitives::action::schema_for::<
                labby_gateway::codemode_journal::receipts::SnippetExecutionReceipt,
            >),
    ActionSpec::new("snippets.history", "List bounded execution receipts in the current caller and route scope", "SnippetReceiptHistory").admin().params(&[
            ParamSpec::optional("name", "string", "Filter by snippet name"),
            ParamSpec::optional("limit", "integer", "Page size: 1 to 50, default 20"),
            ParamSpec::optional("cursor", "string", "Opaque continuation for the same caller, route and filter"),
        ]).output(
            labby_primitives::action::schema_for::<
                labby_gateway::codemode_journal::receipts::SnippetReceiptHistory,
            >),
    ActionSpec::new("snippets.artifact", "Read an authorized receipt artifact, with size, digest and containment verification", "SnippetArtifactResponse").admin().params(&[
            ParamSpec::required("execution_id", "string", "Saved snippet execution identifier"),
            ParamSpec::required("path", "string", "Exact relative artifact path from the authorized receipt"),
        ]).output(
            labby_primitives::action::schema_for::<super::history::SnippetArtifactResponse>),
    ActionSpec {
        name: "snippets.create",
        description: "Create a user snippet under LABBY_HOME/snippets",
        // Destructive: with `force` it overwrites an existing user snippet, and
        // any create installs code that later runs by name.
        destructive: true,
        requires_admin: false,
        returns: "SnippetInfo",
        output_schema: Some(
            labby_primitives::action::schema_for::<labby_codemode::snippet::store::SnippetInfo>,
        ),
        params: &[
            ParamSpec::required("name", "string", "Snippet name"),
            ParamSpec::required("body", "string", "Markdown or JavaScript snippet body"),
            ParamSpec::optional("description", "string", "Description written to generated frontmatter"),
            ParamSpec::optional("force", "boolean", "Overwrite an existing user snippet"),
            ParamSpec::optional("expected_digest", "string", "Reject a stale edit unless the current user snippet has this content_digest"),
            ParamSpec::optional("shadow_builtin", "boolean", "Allow creating a user snippet that shadows a built-in snippet"),
        ],
    },
    ActionSpec::new("snippets.promote", "Promote a successful live Code Mode execution into a user snippet", "SnippetPromotionResult").admin().destructive().params(&[
            ParamSpec::required("execution_id", "string", "Live gateway Code Mode execution id"),
            ParamSpec::required("name", "string", "Target user snippet name"),
            ParamSpec::optional("description", "string", "Snippet description"),
            ParamSpec::optional("force", "boolean", "Overwrite an existing user snippet"),
            ParamSpec::optional("shadow_builtin", "boolean", "Allow creating a user snippet that shadows a built-in snippet"),
        ]).output(labby_primitives::action::schema_for::<SnippetPromotionResultSchema>),
    ActionSpec::new("snippets.validate", "Validate a snippet body or existing snippet without executing it", "SnippetValidation").params(&[
            ParamSpec::optional("name", "string", "Snippet name or filename stem"),
            ParamSpec::optional("body", "string", "Markdown or JavaScript snippet body to validate"),
        ]).output(labby_primitives::action::schema_for::<SnippetValidationSchema>),
    ActionSpec::new("snippets.set_agent_access", "Turn a snippet on or off for agents; while it is off, they cannot find or run it", "SnippetAccess").admin().params(&[
            ParamSpec::required("name", "string", "Snippet name, of a user snippet or a built-in one"),
            ParamSpec::required("allowed", "boolean", "true turns the snippet on, false turns it off"),
        ]).output(
            labby_primitives::action::schema_for::<labby_codemode::snippet::store::SnippetAccess>),
    ActionSpec::new("snippets.remove", "Remove a user snippet", "SnippetRemoveResult").admin().destructive().params(&[ParamSpec::required("name", "string", "User snippet name")]).output(
            labby_primitives::action::schema_for::<
                labby_codemode::snippet::store::SnippetRemoveResult,
            >),
    ActionSpec::new("snippets.test", "Test with deterministic fixtures; real upstream calls require live: true", "SnippetTestResult").params(&[
            ParamSpec::optional("fixture", "object", "Synthetic calls, JSON Pointer assertions, snapshot and resource budgets"),
            ParamSpec::optional("live", "boolean", "Explicitly execute real upstream calls instead of deterministic fixtures"),
            ParamSpec::optional("name", "string", "Snippet name"),
            ParamSpec::optional("params", "object", "Input object passed to the snippet async function"),
            ParamSpec::optional("all", "boolean", "Test every listed snippet with sibling .test.json fixtures (or explicitly live)"),
        ]).output(labby_primitives::action::schema_for::<SnippetTestResultSchema>),
    ActionSpec::new("snippets.fixture", "Generate an editable offline fixture draft from visible tool schemas without executing tools", "SnippetFixtureDraft").admin().params(&[
            ParamSpec::required("name", "string", "Saved snippet name"),
            ParamSpec::optional("params", "object", "Synthetic snippet input values"),
            ParamSpec::optional("tools", "string[]", "Explicit exact tool IDs for legacy snippets; can only narrow declarations"),
            ParamSpec::optional("check", "object", "Saved fixture to compare with current contracts without execution"),
            ParamSpec::optional("schemas", "object", "Saved contracts keyed by exact tool ID; omit to discover caller-visible schemas"),
            ParamSpec::optional("results", "object", "Explicit synthetic response overrides keyed by exact tool ID"),
            ParamSpec::optional("variant", "string", "populated (default) or minimal"),
        ]).output(labby_primitives::action::schema_for::<super::fixtures::FixtureDraft>),
];
