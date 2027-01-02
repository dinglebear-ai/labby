//! Action discovery metadata.
//!
//! Every service exposes a `&'static [ActionSpec]` describing its dotted
//! actions. The MCP `help` action, the `lab://<service>/actions` resource,
//! the top-level `lab.help` meta-tool, the `lab://catalog` resource, and
//! the CLI `labby help` command all read from this same slice. One source of
//! truth for discovery.

/// Generate the complete JSON Schema for a typed action payload.
#[must_use]
pub fn schema_for<T: schemars::JsonSchema>() -> serde_json::Value {
    schemars::generate::SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<T>()
        .into()
}

/// Compile-time metadata for one dotted action exposed by a service.
#[derive(Debug, Clone, Copy)]
pub struct ActionSpec {
    /// Dotted action name, e.g. `"status.get"` or `"health.list"`.
    pub name: &'static str,
    /// One-line human-readable description.
    pub description: &'static str,
    /// True if this action can cause permanent loss of data that cannot be
    /// quickly and easily regenerated or recreated with minimal effort.
    ///
    /// This is intentionally narrower than "mutates state": restarting a
    /// process, toggling a gateway, removing a disposable container, or clearing
    /// an OAuth token may change state but is not destructive under Lab's
    /// policy. Formatting a drive, deleting a source tree, hard-resetting away
    /// unrecoverable work, or deleting a whole irreplaceable media folder is
    /// destructive.
    ///
    /// Drives both MCP elicitation and CLI confirmation prompts as the single
    /// source of truth.
    pub destructive: bool,
    /// True if this action requires the `lab:admin` scope on authenticated HTTP
    /// and MCP transports. Defaults to `false` for all services except gateway,
    /// which sets it to `true` on every action except `help` and `schema`.
    ///
    /// Mirrors `destructive` as the single source of truth for scope gating:
    /// - API surface: `api/services/gateway.rs` reads this field instead of a
    ///   bespoke match arm.
    /// - MCP surface: `mcp/context.rs` reads this field instead of a bespoke
    ///   match arm.
    /// - Stdio transport: `None` auth is always trusted (admin by design).
    pub requires_admin: bool,
    /// Declared parameter list.
    pub params: &'static [ParamSpec],
    /// Type-name hint for the return shape, e.g. `"Movie[]"`. Not a runtime
    /// contract — purely informational, echoed in `help` output.
    pub returns: &'static str,
    /// Complete JSON Schema for the action-specific success payload.
    /// Atomic MCP projection requires this; the legacy router does not.
    pub output_schema: Option<fn() -> serde_json::Value>,
}

impl ActionSpec {
    /// A read-only action anyone may call, with no parameters.
    #[must_use]
    pub const fn new(name: &'static str, description: &'static str, returns: &'static str) -> Self {
        Self {
            name,
            description,
            destructive: false,
            requires_admin: false,
            params: &[],
            returns,
            output_schema: None,
        }
    }

    /// Require the `lab:admin` scope.
    #[must_use]
    pub const fn admin(mut self) -> Self {
        self.requires_admin = true;
        self
    }

    /// Mark the action as one that can lose data for good.
    #[must_use]
    pub const fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    /// Set the parameters.
    #[must_use]
    pub const fn params(mut self, params: &'static [ParamSpec]) -> Self {
        self.params = params;
        self
    }

    /// Set the schema of the success payload.
    #[must_use]
    pub const fn output(mut self, schema: fn() -> serde_json::Value) -> Self {
        self.output_schema = Some(schema);
        self
    }
}

/// One declared action parameter.
#[derive(Debug, Clone, Copy)]
pub struct ParamSpec {
    /// Parameter name.
    pub name: &'static str,
    /// Free-form type label: `"string"`, `"integer"`, `"number"`, `"boolean"`,
    /// `"object"`, `"array"`, `"string[]"`, `"integer[]"`, union literals like
    /// `"string|null"`, or enum literals like `"queued|running|done"`.
    /// Translated to JSON Schema by the MCP layer in one helper.
    pub ty: &'static str,
    /// True if this parameter must be present.
    pub required: bool,
    /// Description shown by `help`.
    pub description: &'static str,
}

impl ParamSpec {
    /// A parameter that must be present.
    #[must_use]
    pub const fn required(name: &'static str, ty: &'static str, description: &'static str) -> Self {
        Self {
            name,
            ty,
            required: true,
            description,
        }
    }

    /// A parameter that may be left out.
    #[must_use]
    pub const fn optional(name: &'static str, ty: &'static str, description: &'static str) -> Self {
        Self {
            name,
            ty,
            required: false,
            description,
        }
    }
}
