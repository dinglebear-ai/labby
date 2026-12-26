//! Shared catalog module — single source of truth for service + action
//! discovery, feeding three surfaces: the `lab.help` MCP meta-tool, the
//! `lab://catalog` MCP resource, and the `labby help` CLI subcommand.

use serde::{Deserialize, Serialize};

use crate::registry::ToolRegistry;

/// Top-level discovery document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    /// One entry per registered service.
    pub services: Vec<ServiceCatalog>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Stdio,
    Http,
}

/// Per-service slice of the discovery document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceCatalog {
    /// Service identifier (matches the MCP tool name and CLI subcommand).
    pub name: String,
    /// Short human description from `PluginMeta::description`.
    pub description: String,
    /// Category slug (Network, Notifications, Bootstrap, etc.).
    pub category: String,
    /// Implementation status: `"available"` or `"stub"`.
    ///
    /// Filter on `status == "available"` to find services that are callable.
    /// `"stub"` means compiled-in but not yet dispatching real actions.
    pub status: String,
    /// Whether invocation requires a transport-resolved caller identity.
    #[serde(default)]
    pub caller_bound: bool,
    /// True when the service requires an authenticated HTTP request context and
    /// therefore must be hidden from stdio catalogs.
    #[serde(default)]
    pub requires_http_subject: bool,
    /// List of actions exposed by the service.
    pub actions: Vec<ActionEntry>,
}

/// One action inside a service's catalog.
///
/// Includes the full parameter list so agents can plan from a single
/// `lab://catalog` resource read without issuing per-action `schema` calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionEntry {
    /// Dotted action name (e.g., `status.get`).
    pub name: String,
    /// Short description.
    pub description: String,
    /// Whether the action can cause permanent, hard-to-recreate data loss and
    /// therefore requires destructive-action confirmation.
    pub destructive: bool,
    /// Whether this action requires an administrator authorization context.
    #[serde(default)]
    pub requires_admin: bool,
    /// Additional OAuth scopes required by the action.
    #[serde(default)]
    pub required_scopes: Vec<String>,
    /// Declared parameters for this action. Empty when the action takes no params.
    pub params: Vec<ParamEntry>,
    /// Type-name hint for the return shape, e.g. `"Movie[]"`. Informational only.
    pub returns: String,
    /// Set on an action that only the HTTP API runs. MCP and the CLI do not
    /// list one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub http_only: bool,
}

/// One declared parameter in an action's catalog entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamEntry {
    /// Parameter name.
    pub name: String,
    /// Free-form type label: `"string"`, `"integer"`, `"boolean"`, `"object"`,
    /// `"array"`, union literals like `"string|null"`, or enum literals like
    /// `"queued|running|done"`.
    pub ty: String,
    /// Whether this parameter must be present for the action to succeed.
    pub required: bool,
    /// Human-readable description of the parameter.
    pub description: String,
}

impl From<&labby_primitives::action::ActionSpec> for ActionEntry {
    fn from(a: &labby_primitives::action::ActionSpec) -> Self {
        Self {
            name: a.name.into(),
            description: a.description.into(),
            destructive: a.destructive,
            requires_admin: a.requires_admin,
            required_scopes: if a.requires_admin {
                vec!["lab:admin".to_string()]
            } else {
                Vec::new()
            },
            returns: a.returns.into(),
            http_only: false,
            params: a
                .params
                .iter()
                .map(|p| ParamEntry {
                    name: p.name.into(),
                    ty: p.ty.into(),
                    required: p.required,
                    description: p.description.into(),
                })
                .collect(),
        }
    }
}

impl ActionEntry {
    /// Dispatch uses `type` for parameter types and `action` for schema requests.
    pub(crate) fn dispatch_value(self, name_key: &str) -> serde_json::Value {
        serde_json::json!({
            (name_key): self.name,
            "description": self.description,
            "destructive": self.destructive,
            "requires_admin": self.requires_admin,
            "required_scopes": self.required_scopes,
            "returns": self.returns,
            "params": self.params.into_iter().map(|p| serde_json::json!({
                "name": p.name, "type": p.ty, "required": p.required, "description": p.description,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Actions implemented only by authenticated HTTP adapters, never MCP discovery.
pub(crate) fn http_only_action(service: &str, action: &str) -> bool {
    service == "setup"
        && matches!(
            action,
            "clients.session.start"
                | "clients.session.revoke"
                | "readiness.state"
                | "readiness.clients.defer"
                | "mcp.verification.tools"
                | "mcp.verification.call"
        )
}

/// Build a [`Catalog`] from the current tool registry, without the actions that
/// only the HTTP API runs.
#[must_use]
pub fn build_catalog(registry: &ToolRegistry) -> Catalog {
    let mut catalog = build_http_catalog(registry);
    for service in &mut catalog.services {
        service.actions.retain(|action| !action.http_only);
    }
    catalog
}

/// Build the [`Catalog`] that the HTTP API answers with: every action, with the
/// ones that no other surface runs marked `http_only`.
#[must_use]
pub fn build_http_catalog(registry: &ToolRegistry) -> Catalog {
    let services = registry
        .services()
        .iter()
        .map(|svc| ServiceCatalog {
            name: svc.name.to_string(),
            description: svc.description.to_string(),
            category: svc.category.to_string(),
            status: svc.status.to_string(),
            caller_bound: registry.dispatch_capability(svc.name)
                == Some(crate::registry::DispatchCapability::CallerBound),
            requires_http_subject: false,
            actions: svc
                .actions
                .iter()
                .map(|action| ActionEntry {
                    http_only: http_only_action(svc.name, action.name),
                    ..ActionEntry::from(action)
                })
                .collect(),
        })
        .collect();

    Catalog { services }
}

#[allow(dead_code)]
#[must_use]
pub fn actions_for(catalog: &Catalog, service: &str, transport: Transport) -> Vec<ActionEntry> {
    let Some(entry) = catalog.services.iter().find(|entry| entry.name == service) else {
        return Vec::new();
    };

    if matches!(transport, Transport::Stdio) && entry.requires_http_subject {
        return Vec::new();
    }

    entry.actions.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_preserves_catalog_and_dispatch_parameter_spellings() {
        let actions = crate::dispatch::setup::ACTIONS;
        let spec = actions
            .iter()
            .find(|a| a.requires_admin && !a.params.is_empty())
            .unwrap();
        let catalog = serde_json::to_value(ActionEntry::from(spec)).unwrap();
        let help = crate::dispatch::helpers::help_payload("setup", std::slice::from_ref(spec));
        let schema = crate::dispatch::helpers::action_schema(actions, spec.name).unwrap();
        assert_eq!(catalog["name"], help["actions"][0]["name"]);
        assert_eq!(catalog["name"], schema["action"]);
        assert_eq!(catalog["params"][0]["ty"], schema["params"][0]["type"]);
        assert_eq!(help["actions"][0]["params"], schema["params"]);
        assert_eq!(catalog["required_scopes"], schema["required_scopes"]);
        assert_eq!(catalog["required_scopes"], serde_json::json!(["lab:admin"]));
        assert!(catalog["params"][0].get("type").is_none());
        assert!(schema["params"][0].get("ty").is_none());
    }

    #[test]
    fn mcp_catalog_excludes_http_only_first_use_actions_but_retains_settings() {
        let registry = crate::registry::build_docs_registry();
        let catalog = build_catalog(&registry);
        let setup = catalog
            .services
            .iter()
            .find(|service| service.name == "setup")
            .expect("setup is registered");
        for action in [
            "clients.session.start",
            "clients.session.revoke",
            "readiness.state",
            "readiness.clients.defer",
            "mcp.verification.tools",
            "mcp.verification.call",
        ] {
            assert!(
                !setup.actions.iter().any(|entry| entry.name == action),
                "HTTP-only {action} must not be advertised as callable by MCP"
            );
        }
        assert!(
            setup
                .actions
                .iter()
                .any(|entry| entry.name == "settings.schema")
        );
        assert!(
            setup
                .actions
                .iter()
                .any(|entry| entry.name == "settings.state")
        );
    }

    #[test]
    fn catalog_hides_oauth_upstreams_on_stdio() {
        let catalog = Catalog {
            services: vec![ServiceCatalog {
                name: "oauth-upstream".to_string(),
                description: "OAuth protected upstream".to_string(),
                category: "Gateway".to_string(),
                status: "available".to_string(),
                caller_bound: false,
                requires_http_subject: true,
                actions: vec![ActionEntry {
                    name: "tool.call".to_string(),
                    description: "Call upstream tool".to_string(),
                    destructive: false,
                    requires_admin: false,
                    required_scopes: vec![],
                    params: vec![],
                    returns: String::new(),
                    http_only: false,
                }],
            }],
        };

        assert!(actions_for(&catalog, "oauth-upstream", Transport::Stdio).is_empty());
        assert_eq!(
            actions_for(&catalog, "oauth-upstream", Transport::Http).len(),
            1
        );
    }
}
