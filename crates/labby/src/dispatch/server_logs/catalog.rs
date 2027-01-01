use labby_primitives::action::{ActionSpec, ParamSpec};

/// Action catalog for the Labby server process log viewer.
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
        "server_logs.query",
        "Read and filter Labby's rolling JSON server process logs",
        "ServerLogsQueryResult",
    )
    .admin()
    .params(&[
        ParamSpec::optional(
            "limit",
            "integer",
            "Maximum matching entries to return, newest first after filtering",
        ),
        ParamSpec::optional(
            "level",
            "string",
            "Exact tracing level filter, such as INFO, WARN, or ERROR",
        ),
        ParamSpec::optional(
            "levels",
            "string[]",
            "Exact tracing levels to include; mutually exclusive with level",
        ),
        ParamSpec::optional(
            "target",
            "string",
            "Substring filter for the tracing target/module",
        ),
        ParamSpec::optional(
            "service",
            "string",
            "Exact or substring filter for the structured service field",
        ),
        ParamSpec::optional(
            "action",
            "string",
            "Exact or substring filter for the structured action field",
        ),
        ParamSpec::optional(
            "kind",
            "string",
            "Exact or substring filter for the structured kind/error field",
        ),
        ParamSpec::optional(
            "query",
            "string",
            "Case-insensitive text search across message, target, and fields",
        ),
        ParamSpec::optional(
            "file",
            "string",
            "Substring filter for a retained log filename",
        ),
        ParamSpec::optional(
            "max_scan_bytes",
            "integer",
            "Bounded byte budget scanned across newest retained log files",
        ),
        ParamSpec::optional(
            "stop_after_limit",
            "boolean",
            "Stop scanning once the returned entry limit is full instead of counting every match",
        ),
        ParamSpec::optional(
            "correlated_only",
            "boolean",
            "Return only entries carrying a request, trace, or execution correlation identifier",
        ),
    ]),
];
