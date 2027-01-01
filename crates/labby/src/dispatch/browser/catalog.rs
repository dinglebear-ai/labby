//! Browser action metadata shared by CLI, MCP, API, and generated docs.

use labby_browser::{BrowserRecord, DocumentSession, PairingStatus, SessionPage};
use labby_primitives::action::{ActionSpec, ParamSpec};
use schemars::JsonSchema;

#[allow(dead_code)]
#[derive(JsonSchema)]
struct BrowserStatusSchema {
    available: bool,
    database: String,
    connected_browser_ids: Vec<String>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct BrowserListEntrySchema {
    id: String,
    display_name: String,
    extension_id: String,
    paired_at: i64,
    last_seen_at: Option<i64>,
    revoked_at: Option<i64>,
    connected: bool,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct BrowserListSchema {
    browsers: Vec<BrowserListEntrySchema>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct BrowserPairingEntrySchema {
    id: String,
    display_name: String,
    extension_id: String,
    status: PairingStatus,
    expires_at: i64,
    browser_id: Option<String>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct BrowserPairingListSchema {
    pairings: Vec<BrowserPairingEntrySchema>,
}

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec::new(
        "browser.status",
        "Show browser bridge health and live connection counts",
        "BrowserBridgeStatus",
    )
    .output(crate::dispatch::schema::for_type::<BrowserStatusSchema>),
    ActionSpec::new(
        "browser.list",
        "List paired browsers and current connection state",
        "BrowserList",
    )
    .admin()
    .output(crate::dispatch::schema::for_type::<BrowserListSchema>),
    ActionSpec::new(
        "browser.revoke",
        "Revoke one paired browser identity and close its active sessions",
        "Browser",
    )
    .admin()
    .params(&[ParamSpec::required(
        "browser_id",
        "string",
        "Paired browser id",
    )])
    .output(crate::dispatch::schema::for_type::<BrowserRecord>),
    ActionSpec::new(
        "browser.pairing.list",
        "List pending browser-extension pairing requests",
        "BrowserPairingList",
    )
    .admin()
    .output(crate::dispatch::schema::for_type::<BrowserPairingListSchema>),
    ActionSpec::new(
        "browser.pairing.approve",
        "Approve one pending browser-extension pairing request",
        "Browser",
    )
    .admin()
    .params(&[
        ParamSpec::required("pairing_id", "string", "Pending pairing request id"),
        ParamSpec::required(
            "pairing_fingerprint",
            "string",
            "Fingerprint displayed by the requesting browser extension",
        ),
    ])
    .output(crate::dispatch::schema::for_type::<BrowserRecord>),
    ActionSpec::new(
        "browser.sessions",
        "List a bounded page of observed browser document summaries",
        "BrowserSessionList",
    )
    .admin()
    .params(&[
        ParamSpec::optional("cursor", "string", "Opaque cursor from the previous page"),
        ParamSpec::optional("limit", "integer", "Page size from 1 through 100"),
    ])
    .output(crate::dispatch::schema::for_type::<SessionPage>),
    ActionSpec::new(
        "browser.session.get",
        "Fetch one exact observed document including its bounded WebMCP catalog",
        "BrowserSession",
    )
    .admin()
    .params(&[ParamSpec::required(
        "session_id",
        "string",
        "Observed document session id",
    )])
    .output(crate::dispatch::schema::for_type::<DocumentSession>),
    ActionSpec::new(
        "browser.session.enable",
        "Enable or disable WebMCP calls for one exact observed document",
        "BrowserSession",
    )
    .admin()
    .params(&[
        ParamSpec::required("session_id", "string", "Observed document session id"),
        ParamSpec::required(
            "catalog_digest",
            "string",
            "Server-computed catalog digest returned by browser.session.get",
        ),
        ParamSpec::required("enabled", "boolean", "Whether calls are allowed"),
    ])
    .output(crate::dispatch::schema::for_type::<DocumentSession>),
    ActionSpec {
        name: "browser.call",
        description: "Invoke one WebMCP tool on an exact browser document and catalog revision",
        // Page callbacks may delete durable data regardless of peer-provided annotations.
        destructive: true,
        requires_admin: true,
        returns: "PageToolResult",
        output_schema: None,
        params: &[
            ParamSpec::required("browser_id", "string", "Paired browser id"),
            ParamSpec::required("tab_id", "integer", "Chrome tab id"),
            ParamSpec::required("document_id", "string", "Immutable Chrome document id"),
            ParamSpec::required("catalog_revision", "integer", "Observed catalog revision"),
            ParamSpec::required(
                "catalog_digest",
                "string",
                "Server-computed catalog digest returned by browser.session.get",
            ),
            ParamSpec::required("tool_name", "string", "WebMCP tool name"),
            ParamSpec::optional("arguments", "object", "Tool arguments"),
            ParamSpec::optional(
                "timeout_ms",
                "integer",
                "Bounded call deadline in milliseconds",
            ),
        ],
    },
];
