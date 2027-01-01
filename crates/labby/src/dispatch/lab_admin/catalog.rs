use labby_primitives::action::{ActionSpec, ParamSpec};

/// Action catalog for the internal `lab_admin` tool.
///
/// This is the single authoritative source. MCP, CLI, and API re-export
/// or reference it.
pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec::new("help", "Show this action catalog", "Catalog"),
    ActionSpec::new(
        "schema",
        "Return the parameter schema for a named action",
        "Schema",
    )
    .params(&[ParamSpec::required(
        "action",
        "string",
        "Action name to describe",
    )]),
    ActionSpec::new(
        "onboarding.audit",
        "Audit service onboarding against the current repo contract",
        "AuditReport",
    )
    .params(&[ParamSpec::required(
        "services",
        "string[]",
        "Services to audit",
    )]),
];
