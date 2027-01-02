use labby_primitives::action::{ActionSpec, ParamSpec};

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
        "capabilities.status",
        "Report configuration and runtime degradations that disable or limit Labby capabilities",
        "DoctorReport",
    )
    .output(labby_primitives::action::schema_for::<super::types::Report>),
    ActionSpec::new(
        "system.checks",
        "Run local system probes: env vars, disk, ports, config files",
        "DoctorReport",
    )
    .output(labby_primitives::action::schema_for::<super::types::Report>),
    ActionSpec::new(
        "audit.full",
        "Run system, auth, gateway-upstream, and OAuth-relay checks; streams results",
        "stream<Finding>",
    )
    .output(labby_primitives::action::schema_for::<super::types::Report>),
    ActionSpec::new(
        "auth.check",
        "Check auth/OAuth configuration and optionally probe Authelia discovery and JWKS",
        "DoctorReport",
    )
    .params(&[ParamSpec::optional(
        "live",
        "boolean",
        "When true and Authelia is selected, probe its discovery and JWKS endpoints",
    )])
    .output(labby_primitives::action::schema_for::<super::types::Report>),
    ActionSpec::new(
        "access.check",
        "Inspect access-control store readiness and safety without modifying it",
        "DoctorReport",
    )
    .output(labby_primitives::action::schema_for::<super::types::Report>),
    ActionSpec::new(
        "proxy.preflight",
        "Validate persisted stdio-proxy configuration and read-only local dependencies",
        "DoctorReport",
    )
    .output(labby_primitives::action::schema_for::<super::types::Report>),
    ActionSpec {
        name: "proxy.check",
        description: "Check public Lab and protected MCP proxy endpoints from caller-visible URLs. \
                       Probes: app health, protected-resource metadata, OAuth bearer challenge, \
                       wrong-path 404 behavior, and (when backend_url is provided) backend-leak \
                       redaction.",
        destructive: false,
        requires_admin: false,
        returns: "DoctorReport",
        output_schema: Some(labby_primitives::action::schema_for::<super::types::Report>),
        params: &[
            ParamSpec::required(
                "app_url",
                "string",
                "Public Lab app URL, e.g. https://lab.example.com",
            ),
            ParamSpec::required(
                "mcp_url",
                "string",
                "Public MCP gateway URL, e.g. https://mcp.example.com",
            ),
            ParamSpec::required(
                "route",
                "string",
                "Protected MCP public route path, e.g. /telemetry",
            ),
            ParamSpec {
                name: "backend_url",
                ty: "string",
                required: false,
                description: "Optional private backend origin, e.g. http://mcp-backend:3100. \
                               When provided, enables the backend-leak redaction probe.",
            },
        ],
    },
    ActionSpec {
        name: "oauth.relay.check",
        description: "Check public OAuth callback relay registry readiness; optionally probe registered target sockets",
        destructive: false,
        // `requires_admin: true` is enforced at the API dispatch gate, not
        // here -- see `api/router.rs::doctor_admin_actions_are_enforced_by_api_dispatch_gate`.
        requires_admin: true,
        returns: "DoctorReport",
        output_schema: Some(labby_primitives::action::schema_for::<super::types::Report>),
        params: &[ParamSpec::optional(
            "probe_targets",
            "boolean",
            "When true, perform bounded TCP reachability probes for registered target hosts",
        )],
    },
];
