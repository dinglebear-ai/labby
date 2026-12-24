use super::projection::service_surfaces;
use super::types::{ActionDoc, ParamDoc, SurfaceAvailability};
use crate::registry::RegisteredService;

/// Product actions reached by a concrete CLI command.
///
/// This is intentionally narrower than the set of actions registered by a
/// CLI-capable service. Keep it aligned with the command-to-dispatch bindings
/// in `crate::cli`; an action is not a CLI surface merely because another
/// action from the same service has a CLI adapter.
const CLI_ACTION_BINDINGS: &[(&str, &str)] = &[
    ("doctor", "audit.full"),
    ("doctor", "auth.check"),
    ("doctor", "oauth.relay.check"),
    ("doctor", "proxy.check"),
    ("doctor", "proxy.preflight"),
    ("doctor", "system.checks"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.add"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.clients.list"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.code_mode.get"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.code_mode.set"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.discover"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.enrich.apply"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.enrich.preview"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.get"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.import"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.import_pending.approve"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.import_pending.list"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.import_pending.reject"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.list"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.loadout.add"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.loadout.get"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.loadout.list_state"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.loadout.patch"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.loadout.remove"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.loadout.stage_patch"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.loadout.stage_remove"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.mcp.cleanup"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.mcp.disable"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.mcp.enable"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.mcp.list"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.mcp.restart"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.oauth.clear"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.oauth.google_revoke"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.oauth.start"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.oauth.status"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.oauth.wait"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.protected_route.add"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.protected_route.get"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.protected_route.list_state"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.protected_route.remove"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.protected_route.stage_add"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.protected_route.stage_remove"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.protected_route.stage_update"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.protected_route.test"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.protected_route.update"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.public_urls.get"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.reload"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.remove"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.skills.list"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.test"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.update"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.usage.calls"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.usage.metrics"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.virtual_server.quarantine.list"),
    #[cfg(feature = "gateway")]
    ("gateway", "gateway.virtual_server.quarantine.restore"),
    ("server_logs", "server_logs.query"),
    ("setup", "check"),
    ("setup", "draft.discard"),
    ("setup", "proxy.configure"),
    ("setup", "repair"),
    ("setup", "state"),
    #[cfg(feature = "gateway")]
    ("snippets", "snippets.create"),
    #[cfg(feature = "gateway")]
    ("snippets", "snippets.exec"),
    #[cfg(feature = "gateway")]
    ("snippets", "snippets.fixture"),
    #[cfg(feature = "gateway")]
    ("snippets", "snippets.get"),
    #[cfg(feature = "gateway")]
    ("snippets", "snippets.list"),
    #[cfg(feature = "gateway")]
    ("snippets", "snippets.remove"),
    #[cfg(feature = "gateway")]
    ("snippets", "snippets.test"),
    #[cfg(feature = "gateway")]
    ("snippets", "snippets.validate"),
];

const WEB_ACTION_CLIENT_SOURCES: &[&str] = &[
    include_str!("../../../../apps/web/lib/api/doctor-client.ts"),
    include_str!("../../../../apps/web/lib/api/gateway-client.ts"),
    include_str!("../../../../apps/web/lib/api/metrics-client.ts"),
    include_str!("../../../../apps/web/lib/api/server-logs-client.ts"),
    include_str!("../../../../apps/web/lib/api/setup-client.ts"),
    include_str!("../../../../apps/web/lib/api/snippets-client.ts"),
    include_str!("../../../../apps/web/lib/api/skill-library-client.ts"),
    include_str!("../../../../apps/web/lib/api/artifact-control-client.ts"),
    include_str!("../../../../apps/web/components/skills/artifact-control-plane.tsx"),
    include_str!("../../../../apps/web/lib/fs/client.ts"),
];

/// Stash uses dedicated REST routes and its caller-bound action endpoint.
/// Keep this list aligned with `apps/web/lib/stash/client.ts`; only
/// registered actions that the web client invokes through those routes belong
/// here.
const STASH_WEB_ACTION_BINDINGS: &[(&str, &str)] = &[
    ("stash", "stash.delete"),
    ("stash", "stash.grants.create"),
    ("stash", "stash.grants.list"),
    ("stash", "stash.grants.revoke"),
    ("stash", "stash.list"),
    ("stash", "stash.folders"),
    ("stash", "stash.move"),
    ("stash", "stash.rename"),
    ("stash", "stash.search"),
    ("stash", "stash.stats"),
];

#[cfg(test)]
const STASH_WEB_CLIENT_SOURCE: &str = include_str!("../../../../apps/web/lib/stash/client.ts");

#[cfg(test)]
const CLI_DISPATCH_SOURCES: &[&str] = &[
    include_str!("../cli/doctor.rs"),
    include_str!("../cli/gateway/code.rs"),
    include_str!("../cli/gateway/dispatch.rs"),
    include_str!("../cli/gateway/oauth.rs"),
    include_str!("../cli/setup.rs"),
    include_str!("../cli/skills.rs"),
    include_str!("../cli/snippets.rs"),
];

pub(super) fn build_action_catalog(services: &[RegisteredService]) -> Vec<ActionDoc> {
    let mut actions = Vec::new();
    for service in services {
        let surfaces = service_surfaces(service.name);
        let service_actions = canonical_actions_for_service(service);
        if !service_actions.iter().any(|action| action.name == "help") {
            actions.push(builtin_action(
                service.name,
                "help",
                "Show service actions",
                &surfaces,
            ));
        }
        if !service_actions.iter().any(|action| action.name == "schema") {
            actions.push(builtin_action(
                service.name,
                "schema",
                "Show the schema for a specific action",
                &surfaces,
            ));
        }
        for action in service_actions {
            let action_surfaces = action_surfaces(service.name, action.name, &surfaces);
            let authority = authority_metadata(service.name, action.name, action.requires_admin);
            actions.push(ActionDoc {
                service: service.name.to_string(),
                action: action.name.to_string(),
                description: action.description.to_string(),
                destructive: action.destructive,
                requires_admin: action.requires_admin,
                required_scopes: if action.requires_admin {
                    vec!["lab:admin".to_string()]
                } else {
                    Vec::new()
                },
                authorization_boundary: authority.boundary.to_string(),
                required_capability: authority.capability.map(str::to_string),
                resource_family: authority.resource_family.map(str::to_string),
                params: action
                    .params
                    .iter()
                    .map(|param| ParamDoc {
                        name: param.name.to_string(),
                        ty: param.ty.to_string(),
                        required: param.required,
                        description: param.description.to_string(),
                    })
                    .collect(),
                returns: action.returns.to_string(),
                surface_availability: action_surfaces,
                requires_http_subject: crate::catalog::http_only_action(service.name, action.name)
                    || (service.name == "gateway" && action.name == "gateway.oauth.authorize"),
                auth_posture: auth_posture(service.name, action.name, action.requires_admin),
                inventory_scope: "global_inventory_not_active_runtime_exposure".to_string(),
                builtin: false,
            });
        }
    }
    actions.sort_by(|a, b| {
        (a.service.as_str(), a.action.as_str()).cmp(&(b.service.as_str(), b.action.as_str()))
    });
    actions
}

fn canonical_actions_for_service<'a>(
    service: &'a RegisteredService,
) -> &'a [labby_primitives::action::ActionSpec] {
    #[cfg(feature = "fs")]
    if service.name == "fs" {
        return crate::dispatch::fs::catalog::ACTIONS;
    }
    service.actions
}

fn action_surfaces(
    service: &str,
    action: &str,
    service_surfaces: &SurfaceAvailability,
) -> SurfaceAvailability {
    let mut surfaces = service_surfaces.clone();
    surfaces.cli = CLI_ACTION_BINDINGS.contains(&(service, action));
    surfaces.web_ui &= web_action_bound(service, action);
    if service == "fs" && action == "fs.preview" {
        surfaces.mcp = false;
        surfaces.api = true;
        surfaces.web_ui = true;
    }
    if crate::catalog::http_only_action(service, action) {
        surfaces.mcp = false;
        surfaces.api = true;
    }
    surfaces
}

fn web_action_bound(service: &str, action: &str) -> bool {
    STASH_WEB_ACTION_BINDINGS.contains(&(service, action))
        || binding_literal_exists(WEB_ACTION_CLIENT_SOURCES, action)
        || (service == "fs"
            && action == "fs.preview"
            && WEB_ACTION_CLIENT_SOURCES.iter().any(|source| {
                source.contains("'/v1/fs/preview'") || source.contains("\"/v1/fs/preview\"")
            }))
}

fn binding_literal_exists(sources: &[&str], action: &str) -> bool {
    let single_quoted = format!("'{action}'");
    let double_quoted = format!("\"{action}\"");
    sources
        .iter()
        .any(|source| source.contains(&single_quoted) || source.contains(&double_quoted))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn first_use_actions_require_authenticated_http_context() {
        let registry = crate::registry::build_docs_registry();
        let actions = build_action_catalog(registry.services());
        for name in [
            "clients.session.start",
            "clients.session.revoke",
            "readiness.state",
            "readiness.clients.defer",
            "mcp.verification.tools",
            "mcp.verification.call",
        ] {
            let action = actions
                .iter()
                .find(|row| row.service == "setup" && row.action == name)
                .unwrap();
            assert!(action.surface_availability.api);
            assert!(!action.surface_availability.mcp);
            assert!(action.requires_http_subject);
            assert!(action.auth_posture.contains("CSRF"));
            if name.starts_with("mcp.verification.") {
                assert!(action.requires_admin);
                assert!(action.auth_posture.contains("lab:admin"));
            }
        }
    }

    #[test]
    fn cli_action_bindings_are_unique_registered_actions() {
        let bindings = CLI_ACTION_BINDINGS.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!(bindings.len(), CLI_ACTION_BINDINGS.len());

        let registry = crate::registry::build_docs_registry();
        let actions = build_action_catalog(registry.services());
        let projected = actions
            .iter()
            .filter(|action| action.surface_availability.cli)
            .map(|action| (action.service.as_str(), action.action.as_str()))
            .collect::<BTreeSet<_>>();
        assert_eq!(projected, bindings);
        assert!(
            actions
                .iter()
                .all(|action| { !action.builtin || !action.surface_availability.cli })
        );
    }

    #[cfg(feature = "all")]
    #[test]
    fn all_features_cli_action_denominator_excludes_retired_plugin_management() {
        assert_eq!(CLI_ACTION_BINDINGS.len(), 69);

        let retired = BTreeSet::from([
            ("setup", "plugin.install"),
            ("setup", "plugin.uninstall"),
            ("setup", "plugin_connectivity"),
            ("setup", "plugin_export"),
            ("setup", "plugin_hook"),
            ("setup", "plugin_sync"),
            ("setup", "plugins.installed"),
            ("setup", "services.status"),
        ]);
        assert!(retired.is_disjoint(&CLI_ACTION_BINDINGS.iter().copied().collect()));
    }

    #[test]
    fn cli_catalog_covers_actions_named_by_compiled_dispatch_adapters() {
        let registry = crate::registry::build_docs_registry();
        let actions = build_action_catalog(registry.services());
        let projected = actions
            .iter()
            .filter(|action| action.surface_availability.cli)
            .map(|action| (action.service.as_str(), action.action.as_str()))
            .collect::<BTreeSet<_>>();
        let source_bound = actions
            .iter()
            .filter(|action| !action.builtin)
            .filter(|action| binding_literal_exists(CLI_DISPATCH_SOURCES, &action.action))
            .map(|action| (action.service.as_str(), action.action.as_str()))
            .collect::<BTreeSet<_>>();
        let direct_adapters = BTreeSet::from([
            ("doctor", "audit.full"),
            ("doctor", "auth.check"),
            ("doctor", "oauth.relay.check"),
            ("doctor", "system.checks"),
            ("server_logs", "server_logs.query"),
        ]);
        assert_eq!(
            projected,
            source_bound.union(&direct_adapters).copied().collect()
        );
    }

    #[test]
    fn web_catalog_is_derived_from_concrete_frontend_client_bindings() {
        let registry = crate::registry::build_docs_registry();
        let actions = build_action_catalog(registry.services());
        let projected = actions
            .iter()
            .filter(|action| action.surface_availability.web_ui)
            .map(|action| (action.service.as_str(), action.action.as_str()))
            .collect::<BTreeSet<_>>();
        assert!(
            projected
                .iter()
                .all(|(service, action)| web_action_bound(service, action))
        );
        assert!(!projected.is_empty());
    }

    #[test]
    fn stash_web_catalog_matches_direct_route_client() {
        let registry = crate::registry::build_docs_registry();
        let actions = build_action_catalog(registry.services());
        let projected = actions
            .iter()
            .filter(|action| action.service == "stash" && action.surface_availability.web_ui)
            .map(|action| (action.service.as_str(), action.action.as_str()))
            .collect::<BTreeSet<_>>();
        let expected = STASH_WEB_ACTION_BINDINGS
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();

        assert_eq!(projected, expected);
        for route_fragment in [
            "request(suffix",
            "request('/stats'",
            "request(`/folders?${query}`",
            "action: 'stash.move'",
            "method: 'PATCH'",
            "method: 'DELETE'",
            "/grants?${query}`",
            "/grants`,",
            "/grants/${encodeURIComponent(grantId)}`",
        ] {
            assert!(
                STASH_WEB_CLIENT_SOURCE.contains(route_fragment),
                "stash web client no longer contains direct route binding {route_fragment}"
            );
        }
    }

    #[test]
    fn action_catalog_exposes_structured_resource_authority_when_dispatch_has_it() {
        let registry = crate::registry::build_docs_registry();
        let actions = build_action_catalog(registry.services());
        for (service, action, capability, family) in [
            (
                "access",
                "access.team.create",
                "platform.manage",
                "platform",
            ),
            (
                "access",
                "access.team.member.add",
                "membership.manage",
                "platform",
            ),
            ("projects", "projects.get", "scope.read", "project"),
            ("agents", "agents.delete", "scope.delete", "agent"),
            ("tasks", "tasks.result", "scope.read", "task"),
            (
                "dev_containers",
                "dev_containers.reconcile",
                "scope.operate",
                "dev_container",
            ),
        ] {
            let projected = actions
                .iter()
                .find(|item| item.service == service && item.action == action)
                .unwrap_or_else(|| panic!("missing {service}.{action}"));
            assert_eq!(projected.authorization_boundary, "resource_capability");
            assert_eq!(projected.required_capability.as_deref(), Some(capability));
            assert_eq!(projected.resource_family.as_deref(), Some(family));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ownership_authority_is_not_misreported_as_transport_admin() {
        let registry = crate::registry::build_docs_registry();
        let actions = build_action_catalog(registry.services());
        let stash = actions
            .iter()
            .find(|item| item.service == "stash" && item.action == "stash.metadata")
            .expect("stash.metadata action");
        assert_eq!(stash.authorization_boundary, "resource_capability");
        assert_eq!(stash.required_capability.as_deref(), Some("scope.read"));
        assert_eq!(stash.resource_family.as_deref(), Some("stash"));
        assert!(!stash.requires_admin);
    }

    /// `requires_admin` is exactly the platform-capability axis for every
    /// service that has a capability table; the catalog never hand-maintains
    /// a fourth copy of that decision.
    #[test]
    fn requires_admin_equals_platform_capability_across_all_services() {
        let registry = crate::registry::build_docs_registry();
        let mut checked = 0;
        for service in registry.services() {
            for action in canonical_actions_for_service(service) {
                let Some(capability) = dispatch_required_capability(service.name, action.name)
                else {
                    continue;
                };
                checked += 1;
                assert_eq!(
                    action.requires_admin,
                    capability.is_platform(),
                    "{}:{} requires_admin disagrees with {}",
                    service.name,
                    action.name,
                    capability.as_wire()
                );
            }
        }
        assert!(checked > 0);
        let actions = build_action_catalog(registry.services());
        let create = actions
            .iter()
            .find(|item| item.service == "access" && item.action == "access.team.create")
            .expect("access.team.create");
        assert_eq!(
            create.required_capability.as_deref(),
            Some("platform.manage")
        );
        assert!(create.requires_admin);
        assert_eq!(create.authorization_boundary, "resource_capability");
        #[cfg(feature = "gateway")]
        {
            let loadout = actions
                .iter()
                .find(|item| item.service == "gateway" && item.action == "gateway.loadout.add")
                .expect("gateway.loadout.add");
            assert_eq!(loadout.required_capability.as_deref(), Some("scope.manage"));
            assert!(!loadout.requires_admin);
            let add = actions
                .iter()
                .find(|item| item.service == "gateway" && item.action == "gateway.add")
                .expect("gateway.add");
            assert_eq!(add.required_capability.as_deref(), Some("platform.manage"));
            assert!(add.requires_admin);
        }
        let projects = actions
            .iter()
            .find(|item| item.service == "projects" && item.action == "projects.archive")
            .expect("projects.archive");
        assert_eq!(
            projects.required_capability.as_deref(),
            Some("scope.manage")
        );
        assert!(
            !projects.destructive,
            "archive is reversible through projects.activate"
        );
        let activate = actions
            .iter()
            .find(|item| item.service == "projects" && item.action == "projects.activate")
            .expect("projects.activate");
        assert_eq!(
            activate.required_capability.as_deref(),
            Some("scope.manage")
        );
        assert!(!activate.destructive);
    }
}

fn auth_posture(service: &str, action: &str, requires_admin: bool) -> String {
    if service == "setup" && crate::catalog::http_only_action(service, action) {
        if requires_admin {
            "HTTP-only authenticated identity with lab:admin and installation gateway authority; browser mutations require CSRF".to_string()
        } else {
            "HTTP-only authenticated personal identity; browser mutations require CSRF; caller-bound evidence grants no access".to_string()
        }
    } else if service == "fs" && action == "fs.preview" {
        "HTTP-only admin/browser session path; intentionally unavailable on MCP".to_string()
    } else if service == "gateway" && action == "gateway.oauth.authorize" {
        "requires authenticated personal identity and scope.manage; rejects shared credentials and subject overrides".to_string()
    } else if requires_admin {
        "requires lab:admin in addition to the selected transport authentication".to_string()
    } else {
        "uses the selected transport auth and gateway visibility policy".to_string()
    }
}

#[derive(Clone, Copy)]
struct AuthorityMetadata {
    boundary: &'static str,
    capability: Option<&'static str>,
    resource_family: Option<&'static str>,
}

/// Exact capability a dispatch table demands for `service:action`, read from
/// the same `required_capability` tables the dispatchers evaluate. This is not
/// a second catalog: a service without such a table reports `None`.
pub(crate) fn dispatch_required_capability(
    service: &str,
    action: &str,
) -> Option<labby_primitives::access::Capability> {
    match service {
        "access" => crate::dispatch::access::required_capability(action),
        "agents" => crate::dispatch::agents::required_capability(action),
        "tasks" => crate::dispatch::tasks::required_capability(action),
        "projects" => crate::dispatch::projects::required_capability(action),
        "dev_containers" => crate::dispatch::dev_containers::required_capability(
            action,
            labby_primitives::access::OwnerKind::Personal,
        ),
        "stash" => crate::dispatch::file_stash::required_capability(action),
        #[cfg(feature = "gateway")]
        "gateway" => {
            let bare = action.strip_prefix("gateway.").unwrap_or(action);
            if matches!(bare, "help" | "schema") || !action.starts_with("gateway.") {
                None
            } else if crate::access::gateway_transport_requires_admin(action) {
                Some(labby_primitives::access::Capability::PlatformManage)
            } else if matches!(
                action,
                "gateway.loadout.list"
                    | "gateway.loadout.list_state"
                    | "gateway.loadout.get"
                    | "gateway.protected_route.list"
                    | "gateway.protected_route.list_state"
                    | "gateway.protected_route.get"
            ) {
                Some(labby_primitives::access::Capability::ScopeRead)
            } else {
                Some(labby_primitives::access::Capability::ScopeManage)
            }
        }
        _ => None,
    }
}

/// Resource family the dispatch table authorizes against; `None` for services
/// without a capability model.
fn dispatch_resource_family(service: &str) -> Option<&'static str> {
    Some(match service {
        "access" => "platform",
        "agents" => "agent",
        "tasks" => "task",
        "projects" => "project",
        "dev_containers" => "dev_container",
        "stash" => "stash",
        "gateway" => "gateway",
        _ => return None,
    })
}

fn authority_metadata(service: &str, action: &str, requires_admin: bool) -> AuthorityMetadata {
    if crate::dispatch::depot_publish::is_publish_call(service, action) {
        return AuthorityMetadata {
            boundary: "project_artifact_publish",
            capability: None,
            resource_family: Some("artifact_library"),
        };
    }
    let capability =
        dispatch_required_capability(service, action).map(|capability| capability.as_wire());
    if let Some(capability) = capability {
        return AuthorityMetadata {
            boundary: "resource_capability",
            capability: Some(capability),
            resource_family: dispatch_resource_family(service),
        };
    }
    AuthorityMetadata {
        boundary: if requires_admin {
            "transport_admin"
        } else if service == "access"
            && matches!(action, "access.team.list" | "access.project.effective.list")
        {
            "caller_membership_projection"
        } else if service == "access" && action == "access.whoami" {
            "caller_identity_projection"
        } else if service == "projects" && action == "projects.list" {
            "team_project_membership"
        } else {
            "transport"
        },
        capability: None,
        resource_family: None,
    }
}

fn builtin_action(
    service: &str,
    action: &str,
    description: &str,
    surfaces: &SurfaceAvailability,
) -> ActionDoc {
    let mut surfaces = surfaces.clone();
    surfaces.cli = false;
    surfaces.web_ui = false;
    let params = if action == "schema" {
        vec![ParamDoc {
            name: "action".to_string(),
            ty: "string".to_string(),
            required: true,
            description: "Action name to describe".to_string(),
        }]
    } else {
        Vec::new()
    };
    ActionDoc {
        service: service.to_string(),
        action: action.to_string(),
        description: description.to_string(),
        destructive: false,
        requires_admin: false,
        required_scopes: Vec::new(),
        authorization_boundary: "transport".to_string(),
        required_capability: None,
        resource_family: None,
        params,
        returns: if action == "schema" {
            "ActionSpec".to_string()
        } else {
            "HelpPayload".to_string()
        },
        surface_availability: surfaces,
        requires_http_subject: false,
        auth_posture: "uses the selected transport auth and gateway visibility policy".to_string(),
        inventory_scope: "global_inventory_not_active_runtime_exposure".to_string(),
        builtin: true,
    }
}
