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
    ActionSpec {
        name: "help",
        description: "Show this action catalog",
        destructive: false,
        requires_admin: false,
        returns: "Catalog",
        output_schema: None,
        params: &[],
    },
    ActionSpec {
        name: "schema",
        description: "Return the parameter schema for a named action",
        destructive: false,
        requires_admin: false,
        returns: "Schema",
        output_schema: None,
        params: &[ParamSpec {
            name: "action",
            ty: "string",
            required: true,
            description: "Action name to describe",
        }],
    },
    ActionSpec {
        name: "snippets.list",
        description: "List built-in and user executable Code Mode snippets",
        destructive: false,
        requires_admin: false,
        returns: "SnippetList",
        output_schema: Some(labby_primitives::action::schema_for::<SnippetListSchema>),
        params: &[],
    },
    ActionSpec {
        name: "snippets.get",
        description: "Return one snippet body and metadata",
        destructive: false,
        requires_admin: true,
        returns: "ResolvedSnippet",
        output_schema: Some(
            labby_primitives::action::schema_for::<labby_codemode::snippet::store::ResolvedSnippet>,
        ),
        params: &[ParamSpec {
            name: "name",
            ty: "string",
            required: true,
            description: "Snippet name",
        }],
    },
    ActionSpec {
        name: "snippets.preview",
        description: "Inspect current snippet metadata and owner-scoped replay drift without executing JavaScript or upstream tools",
        destructive: false,
        requires_admin: true,
        returns: "SnippetPreview",
        output_schema: Some(labby_primitives::action::schema_for::<super::preview::SnippetPreview>),
        params: &[
            ParamSpec {
                name: "name",
                ty: "string",
                required: false,
                description: "Snippet name; mutually exclusive with execution_id",
            },
            ParamSpec {
                name: "execution_id",
                ty: "string",
                required: false,
                description: "Owner-scoped historical execution for replay comparison",
            },
            ParamSpec {
                name: "params",
                ty: "object",
                required: false,
                description: "Ephemeral caller-supplied inputs; never recovered from receipts",
            },
        ],
    },
    ActionSpec {
        name: "snippets.replay",
        description: "Explicitly rerun the current snippet with new inputs after guarding its preview and acknowledging all drift",
        destructive: true,
        requires_admin: true,
        returns: "CodeModeExecutionResponse",
        output_schema: Some(labby_primitives::action::schema_for::<SnippetExecutionResponseSchema>),
        params: &[
            ParamSpec {
                name: "execution_id",
                ty: "string",
                required: true,
                description: "Owner-scoped historical execution",
            },
            ParamSpec {
                name: "params",
                ty: "object",
                required: true,
                description: "Required caller-supplied inputs; receipts contain no input payloads",
            },
            ParamSpec {
                name: "expected_preview_fingerprint",
                ty: "string",
                required: true,
                description: "Fingerprint of the current replay preview",
            },
            ParamSpec {
                name: "acknowledged_drift",
                ty: "array",
                required: true,
                description: "Exact set of current changed or unverifiable drift field names",
            },
        ],
    },
    ActionSpec {
        name: "snippets.exec",
        description: "Execute a snippet through gateway Code Mode",
        destructive: false,
        requires_admin: false,
        returns: "CodeModeExecutionResponse",
        output_schema: Some(labby_primitives::action::schema_for::<SnippetExecutionResponseSchema>),
        params: &[
            ParamSpec {
                name: "name",
                ty: "string",
                required: true,
                description: "Snippet name",
            },
            ParamSpec {
                name: "body",
                ty: "string",
                required: false,
                description: "Optional ephemeral caller-selected source; validated and executed with receipts without publishing it. Cannot combine with a saved-source preview guard.",
            },
            ParamSpec {
                name: "source_format",
                ty: "string",
                required: false,
                description: "Inline body format: markdown (default) or javascript for legacy bare .js source. Frontmatter declarations remain authoritative in either format.",
            },
            ParamSpec {
                name: "params",
                ty: "object",
                required: false,
                description: "Input object passed to the snippet async function",
            },
            ParamSpec {
                name: "expected_preview_fingerprint",
                ty: "string",
                required: false,
                description: "Optional current preview fingerprint; stale source, input, scope, runtime or tool metadata fails before execution",
            },
        ],
    },
    ActionSpec {
        name: "snippets.receipt",
        description: "Read bounded execution metadata in the original caller and route scope",
        destructive: false,
        requires_admin: true,
        returns: "SnippetExecutionReceipt",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_gateway::codemode_journal::receipts::SnippetExecutionReceipt,
            >,
        ),
        params: &[ParamSpec {
            name: "execution_id",
            ty: "string",
            required: true,
            description: "Saved snippet execution identifier",
        }],
    },
    ActionSpec {
        name: "snippets.history",
        description: "List bounded execution receipts in the current caller and route scope",
        destructive: false,
        requires_admin: true,
        returns: "SnippetReceiptHistory",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_gateway::codemode_journal::receipts::SnippetReceiptHistory,
            >,
        ),
        params: &[
            ParamSpec {
                name: "name",
                ty: "string",
                required: false,
                description: "Filter by snippet name",
            },
            ParamSpec {
                name: "limit",
                ty: "integer",
                required: false,
                description: "Page size: 1 to 50, default 20",
            },
            ParamSpec {
                name: "cursor",
                ty: "string",
                required: false,
                description: "Opaque continuation for the same caller, route and filter",
            },
        ],
    },
    ActionSpec {
        name: "snippets.artifact",
        description: "Read an authorized receipt artifact, with size, digest and containment verification",
        destructive: false,
        requires_admin: true,
        returns: "SnippetArtifactResponse",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::history::SnippetArtifactResponse>,
        ),
        params: &[
            ParamSpec {
                name: "execution_id",
                ty: "string",
                required: true,
                description: "Saved snippet execution identifier",
            },
            ParamSpec {
                name: "path",
                ty: "string",
                required: true,
                description: "Exact relative artifact path from the authorized receipt",
            },
        ],
    },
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
            ParamSpec {
                name: "name",
                ty: "string",
                required: true,
                description: "Snippet name",
            },
            ParamSpec {
                name: "body",
                ty: "string",
                required: true,
                description: "Markdown or JavaScript snippet body",
            },
            ParamSpec {
                name: "description",
                ty: "string",
                required: false,
                description: "Description written to generated frontmatter",
            },
            ParamSpec {
                name: "force",
                ty: "boolean",
                required: false,
                description: "Overwrite an existing user snippet",
            },
            ParamSpec {
                name: "expected_digest",
                ty: "string",
                required: false,
                description: "Reject a stale edit unless the current user snippet has this content_digest",
            },
            ParamSpec {
                name: "shadow_builtin",
                ty: "boolean",
                required: false,
                description: "Allow creating a user snippet that shadows a built-in snippet",
            },
        ],
    },
    ActionSpec {
        name: "snippets.promote",
        description: "Promote a successful live Code Mode execution into a user snippet",
        destructive: true,
        requires_admin: true,
        returns: "SnippetPromotionResult",
        output_schema: Some(labby_primitives::action::schema_for::<SnippetPromotionResultSchema>),
        params: &[
            ParamSpec {
                name: "execution_id",
                ty: "string",
                required: true,
                description: "Live gateway Code Mode execution id",
            },
            ParamSpec {
                name: "name",
                ty: "string",
                required: true,
                description: "Target user snippet name",
            },
            ParamSpec {
                name: "description",
                ty: "string",
                required: false,
                description: "Snippet description",
            },
            ParamSpec {
                name: "force",
                ty: "boolean",
                required: false,
                description: "Overwrite an existing user snippet",
            },
            ParamSpec {
                name: "shadow_builtin",
                ty: "boolean",
                required: false,
                description: "Allow creating a user snippet that shadows a built-in snippet",
            },
        ],
    },
    ActionSpec {
        name: "snippets.validate",
        description: "Validate a snippet body or existing snippet without executing it",
        destructive: false,
        requires_admin: false,
        returns: "SnippetValidation",
        output_schema: Some(labby_primitives::action::schema_for::<SnippetValidationSchema>),
        params: &[
            ParamSpec {
                name: "name",
                ty: "string",
                required: false,
                description: "Snippet name or filename stem",
            },
            ParamSpec {
                name: "body",
                ty: "string",
                required: false,
                description: "Markdown or JavaScript snippet body to validate",
            },
        ],
    },
    ActionSpec {
        name: "snippets.set_agent_access",
        description: "Turn a snippet on or off for agents; while it is off, they cannot find or run it",
        destructive: false,
        requires_admin: true,
        returns: "SnippetAccess",
        output_schema: Some(
            labby_primitives::action::schema_for::<labby_codemode::snippet::store::SnippetAccess>,
        ),
        params: &[
            ParamSpec {
                name: "name",
                ty: "string",
                required: true,
                description: "Snippet name, of a user snippet or a built-in one",
            },
            ParamSpec {
                name: "allowed",
                ty: "boolean",
                required: true,
                description: "true turns the snippet on, false turns it off",
            },
        ],
    },
    ActionSpec {
        name: "snippets.remove",
        description: "Remove a user snippet",
        destructive: true,
        requires_admin: true,
        returns: "SnippetRemoveResult",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_codemode::snippet::store::SnippetRemoveResult,
            >,
        ),
        params: &[ParamSpec {
            name: "name",
            ty: "string",
            required: true,
            description: "User snippet name",
        }],
    },
    ActionSpec {
        name: "snippets.test",
        description: "Test with deterministic fixtures; real upstream calls require live: true",
        destructive: false,
        requires_admin: false,
        returns: "SnippetTestResult",
        output_schema: Some(labby_primitives::action::schema_for::<SnippetTestResultSchema>),
        params: &[
            ParamSpec {
                name: "fixture",
                ty: "object",
                required: false,
                description: "Synthetic calls, JSON Pointer assertions, snapshot and resource budgets",
            },
            ParamSpec {
                name: "live",
                ty: "boolean",
                required: false,
                description: "Explicitly execute real upstream calls instead of deterministic fixtures",
            },
            ParamSpec {
                name: "name",
                ty: "string",
                required: false,
                description: "Snippet name",
            },
            ParamSpec {
                name: "params",
                ty: "object",
                required: false,
                description: "Input object passed to the snippet async function",
            },
            ParamSpec {
                name: "all",
                ty: "boolean",
                required: false,
                description: "Test every listed snippet with sibling .test.json fixtures (or explicitly live)",
            },
        ],
    },
    ActionSpec {
        name: "snippets.fixture",
        description: "Generate an editable offline fixture draft from visible tool schemas without executing tools",
        destructive: false,
        requires_admin: true,
        returns: "SnippetFixtureDraft",
        output_schema: Some(labby_primitives::action::schema_for::<super::fixtures::FixtureDraft>),
        params: &[
            ParamSpec {
                name: "name",
                ty: "string",
                required: true,
                description: "Saved snippet name",
            },
            ParamSpec {
                name: "params",
                ty: "object",
                required: false,
                description: "Synthetic snippet input values",
            },
            ParamSpec {
                name: "tools",
                ty: "string[]",
                required: false,
                description: "Explicit exact tool IDs for legacy snippets; can only narrow declarations",
            },
            ParamSpec {
                name: "check",
                ty: "object",
                required: false,
                description: "Saved fixture to compare with current contracts without execution",
            },
            ParamSpec {
                name: "schemas",
                ty: "object",
                required: false,
                description: "Saved contracts keyed by exact tool ID; omit to discover caller-visible schemas",
            },
            ParamSpec {
                name: "results",
                ty: "object",
                required: false,
                description: "Explicit synthetic response overrides keyed by exact tool ID",
            },
            ParamSpec {
                name: "variant",
                ty: "string",
                required: false,
                description: "populated (default) or minimal",
            },
        ],
    },
];
