use super::{
    PermanentToolId, PermanentToolRegistry, SkillLibraryDescriptorMode, atomic_action_input_schema,
    atomic_action_tool_name, dispatch_envelope_output_schema, with_labby_security,
};
#[cfg(feature = "gateway")]
use crate::mcp::call_tool_codemode::CODE_MODE_DESCRIPTION_MAX_BYTES;
#[cfg(feature = "gateway")]
use crate::mcp::catalog::{
    ADD_SERVER_TOOL_NAME, CODE_MODE_UI_TOOL_NAME, GATEWAY_STATUS_TOOL_NAME, MCP_APP_TOOL_NAME,
    SETTINGS_TOOL_NAME,
};
use crate::mcp::catalog::{CODE_MODE_READ_TOOL_NAME, CODE_MODE_TOOL_NAME, SERVER_LOGS_TOOL_NAME};
use crate::registry::RegisteredService;
use crate::registry::ToolProjectionMode;
#[cfg(feature = "gateway")]
use crate::tool_names::is_reserved_non_upstream_tool_name;
use rmcp::model::Tool;
use serde_json::Value;

fn noop_dispatch(
    _action: String,
    _params: Value,
) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, crate::dispatch::error::ToolError>> + Send>>
{
    Box::pin(async { Ok(serde_json::json!({})) })
}

fn service(name: &'static str) -> RegisteredService {
    RegisteredService {
        name,
        description: "Test service",
        category: "test",
        kind: crate::registry::RegisteredServiceKind::BootstrapOperator,
        status: "available",
        actions: &[],
        dispatch: noop_dispatch,
    }
}

/// AC-15 drift protection: the runtime envelope schema must match the
/// published JSON Schema artifact, read as plain data (no validator
/// dependency) — same pattern as
/// `crates/labby-runtime/tests/agent_error_schema.rs`.
#[test]
fn envelope_output_schema_matches_published_schema() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/contracts/schemas/dispatch-envelope.schema.json");
    let published: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!("published schema unreadable at {}: {error}", path.display())
        }))
        .expect("published schema parses");
    let runtime = dispatch_envelope_output_schema();

    assert_eq!(runtime["type"], published["type"]);
    assert_eq!(runtime["required"], published["required"]);
    assert_eq!(
        runtime["additionalProperties"],
        published["additionalProperties"]
    );
    let runtime_props = runtime["properties"].as_object().expect("properties");
    let published_props = published["properties"].as_object().expect("properties");
    assert_eq!(
        runtime_props.keys().collect::<Vec<_>>(),
        published_props.keys().collect::<Vec<_>>(),
        "property sets must match"
    );
    assert_eq!(
        runtime_props["ok"]["const"], published_props["ok"]["const"],
        "`ok` must be const true in both"
    );
    for key in ["service", "action"] {
        assert_eq!(
            runtime_props[key]["type"], published_props[key]["type"],
            "`{key}` core type must match"
        );
    }
}

#[test]
fn native_tools_publish_stable_display_metadata() {
    let registry = PermanentToolRegistry::new();
    let descriptor = || {
        registry.builtin_service_tool(
            &service("gateway-alpha"),
            true,
            SkillLibraryDescriptorMode::Hidden,
        )
    };
    let tool = descriptor();
    assert_eq!(tool.title.as_deref(), Some("Gateway Alpha"));
    assert_eq!(
        tool.icons.as_deref().map(<[_]>::len),
        Some(1),
        "a service without an icon of its own has Labby's"
    );
    assert_eq!(
        serde_json::to_value(&tool).unwrap(),
        serde_json::to_value(descriptor()).unwrap()
    );
}

#[test]
fn builtin_service_tool_advertises_envelope_schema() {
    let registry = PermanentToolRegistry::new();
    let tool = registry.builtin_service_tool(
        &service("gateway-alpha"),
        true,
        SkillLibraryDescriptorMode::Hidden,
    );
    let schema = tool.output_schema.as_ref().expect("outputSchema");
    assert_eq!(schema["properties"]["ok"]["const"], serde_json::json!(true));
    assert!(
        tool.meta.is_some(),
        "every Labby-owned tool carries auth metadata"
    );
    let annotations = tool.annotations.expect("fallback annotations");
    assert_eq!(annotations.read_only_hint, Some(false));
    assert_eq!(annotations.destructive_hint, Some(true));
    assert_eq!(annotations.idempotent_hint, Some(false));
    assert_eq!(annotations.open_world_hint, Some(true));
}

#[test]
fn builtin_service_tool_advertises_security_schemes_extension() {
    let registry = PermanentToolRegistry::new();
    let tool = registry.builtin_service_tool(
        &service("gateway-alpha"),
        false,
        SkillLibraryDescriptorMode::Hidden,
    );
    let expected = serde_json::json!([{"type": "oauth2", "scopes": ["lab:read"]}]);
    let serialized = serde_json::to_value(&tool).expect("Tool descriptor serializes");
    assert_eq!(
        serialized["_meta"]["securitySchemes"], expected,
        "OAI-AUTH-002"
    );
    let round_trip: Tool = serde_json::from_value(serialized).expect("Tool round trips");
    assert_eq!(
        round_trip.meta.expect("auth metadata").0["securitySchemes"],
        expected
    );
}

#[test]
fn every_registry_service_tool_declares_the_required_oauth_scope() {
    let registry = crate::registry::build_default_registry();
    let permanent = PermanentToolRegistry::new();
    let expected = serde_json::json!([{"type": "oauth2", "scopes": ["lab:read"]}]);

    for service in registry.services() {
        assert!(
            !service.actions.is_empty(),
            "registered customer-facing service `{}` must expose an auditable action denominator",
            service.name
        );
        let tool =
            permanent.builtin_service_tool(service, true, SkillLibraryDescriptorMode::Hidden);
        let serialized = serde_json::to_value(tool).expect("Tool descriptor serializes");
        assert_eq!(
            serialized["_meta"]["securitySchemes"], expected,
            "OAI-CLAUSE-001: registered MCP service `{}` lacks the OAuth scope required before dispatch",
            service.name
        );
    }
}

#[test]
fn builtin_service_tool_keeps_security_schemes_in_meta() {
    let tool = PermanentToolRegistry::new().builtin_service_tool(
        &service("gateway-alpha"),
        false,
        SkillLibraryDescriptorMode::Hidden,
    );
    let serialized = serde_json::to_value(tool).expect("Tool descriptor serializes");
    assert!(serialized["_meta"]["securitySchemes"].is_array());
}

#[test]
fn protected_boundary_rebinds_upstream_descriptor_security_policy() {
    // Decode the same wire descriptor an upstream MCP peer supplies. Tests
    // must not use the project-banned rmcp `Tool::new` constructor because
    // it silently leaves contract fields at SDK defaults.
    let upstream: Tool = serde_json::from_value(serde_json::json!({
        "name": "upstream_search",
        "description": "Search an upstream",
        "inputSchema": {"type": "object"},
        "securitySchemes": [{
            "type": "oauth2",
            "scopes": ["upstream:private"]
        }]
    }))
    .unwrap();

    let serialized = serde_json::to_value(with_labby_security(upstream)).unwrap();
    let expected = serde_json::json!([{"type": "oauth2", "scopes": ["lab:read"]}]);
    assert_eq!(serialized["_meta"]["securitySchemes"], expected);
    assert!(
        serialized.get("title").is_none(),
        "do not invent provider titles"
    );
    assert!(
        serialized.get("icons").is_none(),
        "do not add Labby branding to provider tools"
    );
}

#[cfg(feature = "gateway")]
#[test]
fn upstream_app_bindings_respect_the_labby_uri_authority() {
    let registry = crate::registry::ToolRegistry::new();
    for (uri, retained) in [("ui://lab/app", false), ("ui://vendor/app", true)] {
        let tool = serde_json::from_value(serde_json::json!({
            "name": "search",
            "inputSchema": {"type": "object"},
            "_meta": {
                "ui": {"resourceUri": uri, "visibility": ["model"]},
                "openai/outputTemplate": uri
            }
        }))
        .unwrap();
        let published =
            serde_json::to_value(super::proxy_upstream_descriptor(&registry, "vendor", tool))
                .unwrap();
        let meta = &published["_meta"];
        assert_eq!(meta["ui"]["resourceUri"].as_str(), retained.then_some(uri));
        assert_eq!(
            meta["openai/outputTemplate"].as_str(),
            retained.then_some(uri)
        );
        assert_eq!(meta["ui"]["visibility"][0], "model");
    }
}

#[test]
fn server_logs_meta_is_gated_on_admin_visibility() {
    let registry = PermanentToolRegistry::new();
    let visible = registry.builtin_service_tool(
        &service(SERVER_LOGS_TOOL_NAME),
        true,
        SkillLibraryDescriptorMode::Hidden,
    );
    assert!(visible.meta.is_some(), "admin-visible server_logs has meta");
    let hidden = registry.builtin_service_tool(
        &service(SERVER_LOGS_TOOL_NAME),
        false,
        SkillLibraryDescriptorMode::Hidden,
    );
    assert_eq!(
        hidden.meta.as_ref().and_then(|meta| meta.0.get("ui")),
        Some(&serde_json::json!({ "visibility": ["model"] })),
        "non-admin server_logs has no app binding and is model-only"
    );
    // The schema is not audience-dependent.
    assert_eq!(visible.output_schema, hidden.output_schema);
    assert_eq!(visible.annotations, hidden.annotations);
}

fn ui_visibility(tool: &Tool) -> Option<Value> {
    tool.meta
        .as_ref()
        .and_then(|meta| meta.0.get("ui"))
        .and_then(|ui| ui.get("visibility"))
        .cloned()
}

#[test]
fn labby_tools_no_widget_calls_back_are_model_only() {
    // Every proxied MCP App shares Labby's one connection, so a tool that
    // admits `"app"` is callable from any upstream widget the host renders.
    let registry = PermanentToolRegistry::new();
    let model_only = serde_json::json!(["model"]);
    for name in ["gateway", "setup", "stash"] {
        let tool =
            registry.builtin_service_tool(&service(name), true, SkillLibraryDescriptorMode::Hidden);
        assert_eq!(ui_visibility(&tool), Some(model_only.clone()), "{name}");
    }
    // The Code Mode inspector widget calls `snippets` back.
    let snippets = registry.builtin_service_tool(
        &service("snippets"),
        true,
        SkillLibraryDescriptorMode::Hidden,
    );
    assert_eq!(ui_visibility(&snippets), None);
    // Server Logs' own widget calls its tool back.
    let logs = registry.builtin_service_tool(
        &service(SERVER_LOGS_TOOL_NAME),
        true,
        SkillLibraryDescriptorMode::Hidden,
    );
    assert_eq!(
        ui_visibility(&logs),
        Some(serde_json::json!(["model", "app"]))
    );
}

#[cfg(feature = "gateway")]
#[test]
fn code_mode_and_session_tools_are_model_only() {
    let registry = PermanentToolRegistry::new();
    let model_only = Some(serde_json::json!(["model"]));
    for tool in [
        registry.code_mode_descriptor(&[]),
        registry.code_mode_read_descriptor(&[]),
        registry.code_mode_ui_tool(&[]),
        registry.session_messages_tool(),
    ] {
        assert_eq!(ui_visibility(&tool), model_only, "{}", tool.name);
        assert_ne!(
            tool.meta
                .as_ref()
                .and_then(|meta| meta.0.get("openai/widgetAccessible")),
            Some(&Value::Bool(true)),
            "{}",
            tool.name
        );
    }
    // The Code Mode inspector still renders for the model.
    let ui = registry.code_mode_ui_tool(&[]);
    assert!(
        ui.meta
            .as_ref()
            .and_then(|meta| meta.0.get("ui"))
            .and_then(|ui| ui.get("resourceUri"))
            .is_some()
    );
    // Labby's own app callbacks stay app-callable.
    for tool in [
        registry.add_server_tool(),
        registry.gateway_status_tool(),
        registry.settings_tool(),
        registry.mcp_app_tool(true, true),
    ] {
        assert!(
            ui_visibility(&tool)
                .and_then(|value| value.as_array().cloned())
                .is_some_and(|values| values.contains(&serde_json::json!("app"))),
            "{}",
            tool.name
        );
    }
}

/// Reviewed hint table: `(service, readOnly, destructive, idempotent, openWorld)`.
///
/// One row per registry-backed service. A service with no row falls through
/// to the least-safe `_` arm, which
/// `every_registry_service_has_a_reviewed_hint_row` turns into a CI failure
/// rather than a silent conservative default.
const EXPECTED_SERVICE_ANNOTATIONS: &[(&str, bool, bool, bool, bool)] = &[
    ("a2ui", true, false, true, false),
    ("access", false, false, false, false),
    ("doctor", false, false, true, true),
    ("artifacts", false, true, false, true),
    ("browser", false, true, false, true),
    ("discover", false, true, false, true),
    ("gateway", false, true, false, true),
    ("lab_admin", true, false, true, false),
    ("oauth_relay", false, true, false, true),
    ("server_logs", false, true, false, false),
    ("skill_sources", false, true, false, true),
    ("setup", false, true, false, true),
    ("snippets", false, true, false, true),
    ("stash", false, true, false, false),
    ("memory", false, true, false, false),
];

/// Pinned action sets for services advertising `readOnlyHint: true`.
///
/// `readOnlyHint` claims **every** action is non-mutating. That is strictly
/// stronger than "declares no destructive action" and therefore cannot be
/// derived from `ActionSpec` — a mutating-but-non-destructive action would
/// satisfy the derived check while making the advertised hint a lie (the
/// `doctor` trap: `system.checks` writes a probe file, which is why `doctor`
/// is deliberately *not* in this list). Pinning the action set forces a
/// re-audit whenever one is added.
const READ_ONLY_SERVICE_ACTIONS: &[(&str, &[&str])] =
    &[("lab_admin", &["help", "schema", "onboarding.audit"])];

fn expected_annotation_row(name: &str) -> Option<(bool, bool, bool, bool)> {
    EXPECTED_SERVICE_ANNOTATIONS
        .iter()
        .find(|(row, ..)| *row == name)
        .map(|&(_, read_only, destructive, idempotent, open_world)| {
            (read_only, destructive, idempotent, open_world)
        })
}

#[test]
fn every_registry_service_advertises_reviewed_explicit_annotations() {
    let registry = crate::registry::build_docs_registry();
    let permanent = PermanentToolRegistry::new();

    for service in registry.services() {
        let name = service.name;
        let Some((read_only, destructive, idempotent, open_world)) = expected_annotation_row(name)
        else {
            panic!(
                "service `{name}` has no row in EXPECTED_SERVICE_ANNOTATIONS; \
                 it is silently shipping the least-safe fallback hints. Audit \
                 its actions and add a reviewed row."
            );
        };
        let annotations = permanent
            .builtin_service_tool(service, true, SkillLibraryDescriptorMode::Hidden)
            .annotations
            .expect("every Labby-owned service tool must carry annotations");
        assert_eq!(annotations.read_only_hint, Some(read_only), "{name}");
        assert_eq!(annotations.destructive_hint, Some(destructive), "{name}");
        assert_eq!(annotations.idempotent_hint, Some(idempotent), "{name}");
        assert_eq!(annotations.open_world_hint, Some(open_world), "{name}");
        if !matches!(name, SERVER_LOGS_TOOL_NAME | "artifacts" | "discover") {
            assert_eq!(
                destructive,
                service.actions.iter().any(|action| action.destructive),
                "{name} destructiveHint drifted from ActionSpec"
            );
        }
    }
}

#[test]
fn stash_annotations_reflect_its_local_mixed_mutability_action_set() {
    let registry = crate::registry::build_docs_registry();
    let stash = registry.service("stash").expect("stash service");
    let annotations = PermanentToolRegistry::new()
        .builtin_service_tool(stash, true, SkillLibraryDescriptorMode::Hidden)
        .annotations
        .expect("stash annotations");

    assert_eq!(annotations.read_only_hint, Some(false));
    assert_eq!(annotations.destructive_hint, Some(true));
    assert_eq!(annotations.idempotent_hint, Some(false));
    assert_eq!(annotations.open_world_hint, Some(false));
    assert!(
        stash
            .actions
            .iter()
            .any(|action| action.name == "stash.rename" && !action.destructive)
    );
    assert!(
        stash
            .actions
            .iter()
            .any(|action| action.name == "stash.delete" && action.destructive)
    );
}

/// The table→registry direction: a row for a renamed or removed service is
/// as silent as a missing row. Only meaningful when every service feature is
/// compiled, which is the authoritative build per the root `CLAUDE.md`.
#[cfg(all(feature = "gateway", feature = "lab-admin"))]
#[test]
fn every_reviewed_hint_row_names_a_live_service() {
    let registry = crate::registry::build_docs_registry();
    for (name, ..) in EXPECTED_SERVICE_ANNOTATIONS {
        assert!(
            registry.service(name).is_some(),
            "EXPECTED_SERVICE_ANNOTATIONS has a stale row for `{name}`, \
             which no longer resolves to a registered service"
        );
    }
}

#[test]
fn read_only_services_pin_their_action_sets() {
    let registry = crate::registry::build_docs_registry();

    for (name, pinned) in READ_ONLY_SERVICE_ACTIONS {
        assert_eq!(
            expected_annotation_row(name).map(|(read_only, ..)| read_only),
            Some(true),
            "`{name}` is pinned as read-only here but its hint row disagrees"
        );
        let Some(service) = registry.service(name) else {
            // Feature slices intentionally omit services they do not compile.
            continue;
        };
        let actual: Vec<&str> = service.actions.iter().map(|action| action.name).collect();
        assert_eq!(
            actual, *pinned,
            "`{name}` advertises readOnlyHint: true, so its action set is pinned. \
             A new action must be audited as non-mutating before it is added here — \
             `readOnlyHint` is the hint clients act on (Claude Code gates parallel \
             execution on it, VS Code skips confirmation)."
        );
    }
}

#[cfg(feature = "gateway")]
#[test]
fn admin_app_tools_advertise_their_own_schemas() {
    let registry = PermanentToolRegistry::new();
    let synthetic = [
        registry.add_server_tool(),
        registry.gateway_status_tool(),
        registry.settings_tool(),
        registry.mcp_app_tool(true, true),
        registry.mcp_app_tool(false, false),
        registry.session_messages_tool(),
        registry.code_mode_descriptor(&[]),
        registry.code_mode_read_descriptor(&[]),
        registry.code_mode_ui_tool(&[]),
    ];
    for tool in synthetic.into_iter().chain(registry.openai_tools()) {
        let schema = tool.output_schema.expect("native synthetic outputSchema");
        let schema = serde_json::to_value(schema).unwrap();
        jsonschema::validator_for(&schema).unwrap_or_else(|error| panic!("{}: {error}", tool.name));
    }
    assert!(registry.add_server_tool().output_schema.is_some());
    assert!(registry.gateway_status_tool().output_schema.is_some());
    // mcp_app returns `{"kind": "mcp_app_control", …}`, not the dispatch
    // envelope — advertising the envelope schema would be a lie strict
    // clients enforce.
    assert!(registry.mcp_app_tool(true, true).output_schema.is_some());
    assert_ne!(
        registry.mcp_app_tool(true, true).output_schema,
        registry.add_server_tool().output_schema
    );
    assert!(registry.session_messages_tool().output_schema.is_some());
    // codemode_ui carries the trace schema, not the envelope schema.
    let ui_schema = registry.code_mode_ui_tool(&[]).output_schema;
    assert!(ui_schema.is_some());
    assert_ne!(ui_schema, registry.add_server_tool().output_schema);

    let cases = [
        (registry.mcp_app_tool(true, true), false, false, true, false),
        (registry.add_server_tool(), false, true, false, true),
        (registry.gateway_status_tool(), true, false, true, false),
        (registry.code_mode_ui_tool(&[]), false, true, false, true),
    ];
    for (tool, read_only, destructive, idempotent, open_world) in cases {
        let name = tool.name.to_string();
        let annotations = tool.annotations.expect("owned meta tool annotations");
        assert_eq!(annotations.read_only_hint, Some(read_only), "{name}");
        assert_eq!(annotations.destructive_hint, Some(destructive), "{name}");
        assert_eq!(annotations.idempotent_hint, Some(idempotent), "{name}");
        assert_eq!(annotations.open_world_hint, Some(open_world), "{name}");
    }
}

#[cfg(feature = "skills")]
#[test]
fn skill_library_descriptor_has_versioned_dual_host_binding_and_text_fallback() {
    let permanent = PermanentToolRegistry::new();
    let artifacts = service("artifacts");
    let tool = permanent.skill_library_tool(
        &artifacts,
        SkillLibraryDescriptorMode::Management { app_visible: true },
    );
    assert_eq!(
        tool,
        permanent.builtin_service_tool(
            &artifacts,
            false,
            SkillLibraryDescriptorMode::Management { app_visible: true },
        ),
        "every service-advertisement path must reuse the canonical Skill Library builder"
    );
    assert_eq!(tool.name.as_ref(), "artifacts");
    assert!(
        tool.description
            .as_deref()
            .is_some_and(|description| description.contains("non-App hosts")),
        "the descriptor must document its text fallback"
    );
    assert_eq!(tool.input_schema["required"], serde_json::json!(["action"]));
    assert_eq!(
        tool.input_schema["properties"]["action"]["enum"]
            .as_array()
            .expect("bounded action enum")
            .len(),
        20
    );
    let annotations = tool.annotations.as_ref().expect("mixed-operation hints");
    assert_eq!(annotations.read_only_hint, Some(false));
    assert_eq!(annotations.destructive_hint, Some(true));
    assert_eq!(annotations.idempotent_hint, Some(false));

    let meta = tool.meta.expect("Skill Library app metadata");
    let resource_uri = meta.0["ui"]["resourceUri"]
        .as_str()
        .expect("MCP Apps resource URI");
    let output_template = meta.0["openai/outputTemplate"]
        .as_str()
        .expect("Skybridge output template");
    assert!(resource_uri.starts_with("ui://lab/skill-library/app?v="));
    assert!(output_template.starts_with("ui://lab/skill-library/app.skybridge?v="));
    assert_eq!(
        meta.0["ui"]["visibility"],
        serde_json::json!(["model", "app"])
    );
    assert_eq!(meta.0["openai/widgetAccessible"], serde_json::json!(true));
    assert_eq!(
        meta.0["securitySchemes"][0]["scopes"],
        serde_json::json!(["lab:read"])
    );

    let hidden_app = permanent.skill_library_tool(
        &artifacts,
        SkillLibraryDescriptorMode::Management { app_visible: false },
    );
    assert!(
        hidden_app
            .meta
            .as_ref()
            .is_some_and(|meta| !meta.0.contains_key("ui"))
    );
    assert!(
        hidden_app
            .description
            .as_deref()
            .is_some_and(|description| !description.contains("opens Labby's Artifact Library app")),
        "a disabled Skill Library must not advertise an app binding"
    );
    assert_eq!(hidden_app.input_schema, tool.input_schema);
}

/// F9 regression guard — the compensating control for accepting the widened
/// next-hop reach (design decision "Option A").
///
/// In a labby → labby chain the downstream gateway derives its own
/// `UpstreamTool.destructive` from the annotations we advertise
/// (`upstream_destructive_from_annotations`), and that value is a hard gate:
/// Code Mode, the palette, and widget callbacks all refuse a destructive
/// tool unless `destructive_permitted(Mcp, caller) == caller.can_execute()`.
///
/// Before annotations existed every Labby tool arrived with none and failed
/// closed to `destructive: true`, so a non-execute caller could reach none of
/// them. Advertising hints deliberately opens the subset below. That is
/// accepted, but it rests on deployment configuration rather than an
/// invariant, so the set is pinned here: widening it must be a reviewed
/// change, not a side effect of editing a hint row.
#[cfg(feature = "gateway")]
#[test]
fn labby_owned_annotations_pin_the_next_hop_destructive_gate() {
    use labby_gateway::upstream::pool::upstream_destructive_from_annotations;

    let permanent = PermanentToolRegistry::new();
    let services = crate::registry::build_docs_registry();

    // Reachable by a caller with `can_execute() == false` at hop 2.
    // Arbitrary browser callbacks require execute permission at downstream hops.
    // `a2ui` reads catalogs and checks or draws what it is given: it changes
    // nothing and needs only the read scope.
    // Narrowing this set follows the shared metadata; only widening it
    // needs a fresh review.
    let expected_callable = [
        "a2ui",
        "access",
        "doctor",
        "lab_admin",
        "mcp_app",
        "gateway_status",
        CODE_MODE_READ_TOOL_NAME,
    ];

    let mut descriptors: Vec<Tool> = services
        .services()
        .iter()
        .map(|service| {
            permanent.builtin_service_tool(service, true, SkillLibraryDescriptorMode::Hidden)
        })
        .collect();
    descriptors.extend([
        permanent.mcp_app_tool(true, true),
        permanent.add_server_tool(),
        permanent.gateway_status_tool(),
        permanent.code_mode_descriptor(&[]),
        permanent.code_mode_read_descriptor(&[]),
        permanent.code_mode_ui_tool(&[]),
    ]);

    let mut callable: Vec<String> = descriptors
        .iter()
        .filter(|tool| !upstream_destructive_from_annotations(tool.annotations.as_ref()))
        .map(|tool| tool.name.to_string())
        .collect();
    callable.sort();

    let mut expected: Vec<String> = expected_callable
        .iter()
        .filter(|name| {
            // Feature slices omit services they do not compile; the meta
            // tools are all gateway-gated alongside this test.
            services.service(name).is_some()
                || !EXPECTED_SERVICE_ANNOTATIONS
                    .iter()
                    .any(|(row, ..)| row == *name)
        })
        .map(|name| (*name).to_string())
        .collect();
    expected.sort();

    assert_eq!(
        callable, expected,
        "the set of Labby tools a non-execute caller can reach through a \
         downstream gateway changed. This is an authorization change, not a \
         hint tweak — re-review F9 before updating this list."
    );
}

#[test]
fn codemode_identity_is_registered_permanently() {
    let registry = PermanentToolRegistry::new();
    assert_eq!(
        registry.resolve(CODE_MODE_TOOL_NAME),
        Some(PermanentToolId::CodeMode)
    );
    assert_eq!(
        registry.resolve(CODE_MODE_READ_TOOL_NAME),
        Some(PermanentToolId::CodeModeRead)
    );
}

#[cfg(feature = "gateway")]
#[test]
fn every_synthetic_tool_name_is_conservatively_reserved() {
    for name in [
        CODE_MODE_TOOL_NAME,
        CODE_MODE_READ_TOOL_NAME,
        CODE_MODE_UI_TOOL_NAME,
        MCP_APP_TOOL_NAME,
        ADD_SERVER_TOOL_NAME,
        GATEWAY_STATUS_TOOL_NAME,
        SETTINGS_TOOL_NAME,
    ] {
        assert!(is_reserved_non_upstream_tool_name(name), "{name}");
    }
    assert!(!is_reserved_non_upstream_tool_name(
        "ordinary-upstream-tool"
    ));
}

#[cfg(feature = "gateway")]
#[test]
fn codemode_descriptor_is_dynamic_and_final_description_is_bounded() {
    let registry = PermanentToolRegistry::new();
    let descriptor = registry.code_mode_descriptor(&[]);
    let description = descriptor.description.expect("description");
    assert!(description.len() <= CODE_MODE_DESCRIPTION_MAX_BYTES);
    assert!(description.contains("codemode.search"));
    assert!(description.contains("nested upstream MCP Apps"));
}

#[test]
fn first_party_projection_mode_defaults_to_router_and_models_dual_publication() {
    assert_eq!(ToolProjectionMode::default(), ToolProjectionMode::Router);
    assert!(ToolProjectionMode::Router.includes_router());
    assert!(!ToolProjectionMode::Router.includes_atomic());
    assert!(!ToolProjectionMode::Atomic.includes_router());
    assert!(ToolProjectionMode::Atomic.includes_atomic());
    assert!(ToolProjectionMode::Both.includes_router());
    assert!(ToolProjectionMode::Both.includes_atomic());
}

#[test]
fn atomic_input_schema_projects_action_params_without_router_wrapper() {
    static PARAMS: &[labby_primitives::action::ParamSpec] = &[
        labby_primitives::action::ParamSpec::required("name", "string", "Human-readable name."),
        labby_primitives::action::ParamSpec::optional("tags", "string[]", "Optional tags."),
        labby_primitives::action::ParamSpec::optional("mode", "fast|safe", "Execution mode."),
        labby_primitives::action::ParamSpec::optional("cursor", "string|null", "Optional cursor."),
    ];
    let action = labby_primitives::action::ActionSpec::new("status.get", "Get status", "Status")
        .params(PARAMS);

    let schema = atomic_action_input_schema(&action);
    assert_eq!(schema["type"], serde_json::json!("object"));
    assert_eq!(schema["additionalProperties"], serde_json::json!(false));
    assert_eq!(schema["required"], serde_json::json!(["name"]));
    assert_eq!(
        schema["properties"]["name"]["type"],
        serde_json::json!("string")
    );
    assert_eq!(
        schema["properties"]["tags"]["items"]["type"],
        serde_json::json!("string")
    );
    assert_eq!(
        schema["properties"]["mode"]["enum"],
        serde_json::json!(["fast", "safe"])
    );
    assert_eq!(
        schema["properties"]["cursor"]["anyOf"][1]["type"],
        serde_json::json!("null")
    );
    assert_eq!(
        schema["properties"]["name"]["description"],
        serde_json::json!("Human-readable name.")
    );
    assert!(schema["properties"].get("action").is_none());
    assert!(schema["properties"].get("params").is_none());
    assert_eq!(
        atomic_action_tool_name(&service("gateway"), &action),
        "gateway.status.get"
    );
}

#[test]
fn atomic_descriptor_requires_and_embeds_complete_output_schema() {
    fn status_output_schema() -> Value {
        serde_json::json!({
            "type": "object",
            "properties": { "healthy": { "type": "boolean" } },
            "required": ["healthy"],
            "additionalProperties": false
        })
    }

    let service = service("doctor");
    let missing = labby_primitives::action::ActionSpec::new("status.get", "Get status", "Status");
    assert!(
        PermanentToolRegistry::new()
            .atomic_action_tool(&service, &missing)
            .is_none()
    );

    let complete = labby_primitives::action::ActionSpec {
        output_schema: Some(status_output_schema),
        ..missing
    };
    let tool = PermanentToolRegistry::new()
        .atomic_action_tool(&service, &complete)
        .expect("complete schema publishes atomic tool");
    assert_eq!(tool.name.as_ref(), "doctor.status.get");
    let output = tool.output_schema.expect("atomic output schema");
    assert_eq!(
        output["properties"]["service"]["const"],
        serde_json::json!("doctor")
    );
    assert_eq!(
        output["properties"]["action"]["const"],
        serde_json::json!("status.get")
    );
    assert_eq!(
        output["properties"]["data"]["properties"]["healthy"]["type"],
        serde_json::json!("boolean")
    );
}

#[test]
fn atomic_output_references_resolve_in_the_advertised_document() {
    for service in crate::registry::build_default_registry().services() {
        for action in service.actions {
            let Some(schema) = super::atomic_dispatch_output_schema(service, action) else {
                continue;
            };
            let root = Value::Object((*schema).clone());
            assert!(root["properties"]["data"].get("$schema").is_none());
            jsonschema::validator_for(&root)
                .unwrap_or_else(|error| panic!("{}.{}: {error}", service.name, action.name));
        }
    }
}

#[cfg(feature = "gateway")]
#[test]
fn codemode_read_descriptor_is_truthfully_annotated_and_bounded() {
    let descriptor = PermanentToolRegistry::new().code_mode_read_descriptor(&[]);
    let annotations = descriptor.annotations.expect("annotations");
    assert_eq!(annotations.read_only_hint, Some(true));
    assert_eq!(annotations.destructive_hint, Some(false));
    assert_eq!(annotations.idempotent_hint, Some(true));
    assert_eq!(annotations.open_world_hint, Some(true));
    assert!(descriptor.description.expect("description").len() <= CODE_MODE_DESCRIPTION_MAX_BYTES);
}
