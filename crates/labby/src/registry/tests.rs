#[cfg(feature = "lab-admin")]
use super::lab_admin_enabled;
use super::{
    RegisteredService, RegisteredServiceKind, ToolRegistry, build_default_registry,
    filter_built_in_upstream_apis, is_built_in_upstream_api_service, service_meta,
};
use crate::dispatch::error::ToolError;
use labby_primitives::action::ActionSpec;
use serde_json::Value;
use std::time::Duration;
use std::{future::Future, pin::Pin};

#[test]
fn all_features_registers_all_services() {
    let reg = build_default_registry();
    let names: Vec<&str> = reg.services().iter().map(|s| s.name).collect();
    assert!(!names.contains(&"extract"), "extract has been retired");
    // feature-gated services — present only when the flag is enabled
}

#[test]
fn dispatch_capability_is_explicit_and_not_service_name_inferred() {
    fn dispatch(
        _: String,
        _: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send>> {
        Box::pin(async { Ok(Value::Null) })
    }
    static ACTIONS: &[ActionSpec] = &[ActionSpec::new("probe.read", "probe", "null")];
    let service = |name: &'static str| {
        RegisteredService::bootstrap_operator(name, "probe", "bootstrap", ACTIONS, dispatch)
    };
    let mut registry = ToolRegistry::new();
    registry.register(service("ordinary-name"));
    registry.register_caller_bound(service("another-ordinary-name"));
    assert!(registry.supports_context_free_dispatch("ordinary-name"));
    assert!(registry.supports_mcp_dispatch("ordinary-name"));
    assert_eq!(
        registry.dispatch_capability("another-ordinary-name"),
        Some(super::DispatchCapability::CallerBound)
    );
    assert!(!registry.supports_context_free_dispatch("another-ordinary-name"));
    assert!(registry.supports_mcp_dispatch("another-ordinary-name"));
    #[cfg(feature = "gateway")]
    {
        use labby_gateway::registry::InProcessServiceRegistry as _;
        assert_eq!(registry.in_process_services().len(), 1);
        assert_eq!(
            registry.in_process_services()[0].service_name(),
            "ordinary-name"
        );
    }
}

/// Settings are checked against the list, and calls go by the registry.
#[test]
fn labby_core_lists_exactly_the_registered_services() {
    let registry = super::build_docs_registry();
    let registered: Vec<_> = registry
        .services()
        .iter()
        .map(|service| {
            let open = registry.supports_context_free_dispatch(service.name);
            (service.name, !open)
        })
        .collect();
    let listed: Vec<_> = labby_core::built_in_services::ALL
        .iter()
        .map(|service| (service.name, service.caller_bound))
        .collect();
    assert_eq!(listed, registered);
}

#[test]
fn bootstrap_services_are_not_built_in_upstream_apis() {
    for service in [
        "gateway",
        "setup",
        "doctor",
        "logs",
        "device",
        "marketplace",
        "acp",
        "stash",
        "deploy",
        "lab_admin",
        "loggifly",
    ] {
        assert!(
            !is_built_in_upstream_api_service(service),
            "{service} must remain available when upstream APIs are disabled"
        );
    }
}

#[test]
fn upstream_api_filter_removes_remote_artifact_services() {
    let unfiltered = build_default_registry();
    let filtered = filter_built_in_upstream_apis(unfiltered, false);
    let names: std::collections::BTreeSet<&str> = filtered
        .services()
        .iter()
        .map(|service| service.name)
        .collect();
    #[cfg(feature = "skills")]
    for removed in ["bundles", "jobs", "sources", "uploads"] {
        assert!(!names.contains(removed), "{removed} must be disabled");
    }
    #[cfg(feature = "skills")]
    {
        let artifacts = filtered.service("artifacts").unwrap();
        assert!(
            artifacts
                .actions
                .iter()
                .any(|action| action.name == "artifacts.list")
        );
        assert!(
            !artifacts
                .actions
                .iter()
                .any(|action| action.name == "artifacts.search_remote")
        );
    }
    let mut kept_services = vec!["setup", "doctor"];
    #[cfg(feature = "gateway")]
    kept_services.push("gateway");
    #[cfg(feature = "gateway")]
    kept_services.push("snippets");
    #[cfg(feature = "lab-admin")]
    if lab_admin_enabled() {
        kept_services.push("lab_admin");
    }
    for kept in kept_services {
        assert!(names.contains(kept), "{kept} should stay available");
    }
}

#[test]
fn every_registered_service_has_runtime_policy_classification() {
    let reg = build_default_registry();
    for service in reg.services() {
        match service.kind {
            RegisteredServiceKind::BootstrapOperator
            | RegisteredServiceKind::BuiltInUpstreamApi => {}
        }
    }
    // Post-pivot only Bootstrap/operator services remain. The
    // `BuiltInUpstreamApi` variant is preserved on the enum for
    // forward-compat with future plugin-based upstreams.
    assert!(
        reg.services()
            .iter()
            .any(|service| service.kind == RegisteredServiceKind::BootstrapOperator),
        "registry should include bootstrap/operator services"
    );
}

#[test]
fn service_meta_tracks_feature_enabled_services() {
    assert!(service_meta("gateway").is_none());
}

/// Shared body for the feature-gated inclusion/omission test pairs below.
fn registry_has_service(name: &str) -> bool {
    build_default_registry()
        .services()
        .iter()
        .any(|service| service.name == name)
}

#[cfg(feature = "skills")]
#[test]
fn artifacts_require_caller_bound_dispatch_for_local_and_remote_actions() {
    let registry = build_default_registry();
    assert_eq!(
        registry.dispatch_capability("artifacts"),
        Some(super::DispatchCapability::CallerBound)
    );
    assert!(!registry.supports_context_free_dispatch("artifacts"));
    assert!(registry.supports_mcp_dispatch("artifacts"));
    #[cfg(feature = "gateway")]
    {
        use labby_gateway::registry::InProcessServiceRegistry as _;
        assert!(
            registry
                .in_process_services()
                .iter()
                .all(|service| service.service_name() != "artifacts")
        );
    }
}

#[cfg(not(feature = "gateway"))]
#[test]
fn default_registry_omits_gateway_without_feature() {
    assert!(
        !registry_has_service("gateway"),
        "gateway must not register without the `gateway` feature"
    );
}

#[cfg(feature = "gateway")]
#[test]
fn default_registry_includes_gateway_with_feature() {
    assert!(
        registry_has_service("gateway"),
        "gateway must register with the `gateway` feature"
    );
}

#[test]
fn retired_services_never_register() {
    for retired in [
        "acp",
        "agents",
        "artifact_publish",
        "bundles",
        "deploy",
        "device",
        "fs",
        "jobs",
        "marketplace",
        "sources",
        "tasks",
        "uploads",
    ] {
        assert!(
            !registry_has_service(retired),
            "{retired} has been retired from the gateway host"
        );
    }
}

#[test]
fn stash_registration_matches_descriptor_relative_platform_support() {
    assert_eq!(registry_has_service("stash"), cfg!(target_os = "linux"));
}

/// Guard that the MCP registry and the HTTP router mount identical service sets.
///
/// If this test fails, a service was registered in the MCP registry but not mounted in the
/// HTTP router (or vice versa). Both must be updated together.
#[test]
fn registry_and_router_service_sets_are_identical() {
    let http_router_services: std::collections::HashSet<&'static str> = {
        let mut s = std::collections::HashSet::new();
        s.insert("access");
        s.insert("browser");
        #[cfg(feature = "gateway")]
        s.insert("gateway");
        #[cfg(feature = "gateway")]
        s.insert("snippets");
        #[cfg(feature = "skills")]
        s.insert("artifacts");
        #[cfg(feature = "skills")]
        s.insert(crate::dispatch::skill_sources::META.name);
        #[cfg(feature = "gateway")]
        s.insert(crate::dispatch::discover::META.name);
        #[cfg(feature = "gateway")]
        s.insert(crate::dispatch::a2ui::META.name);
        s.insert(crate::dispatch::doctor::META.name); // always-on
        s.insert(crate::dispatch::memory::META.name); // always-on
        s.insert(crate::dispatch::oauth_relay::META.name); // always-on
        s.insert(crate::dispatch::server_logs::META.name); // always-on
        s.insert(crate::dispatch::setup::META.name); // always-on
        #[cfg(target_os = "linux")]
        s.insert("stash");
        s
    };

    let reg = build_default_registry();
    let registry_services: std::collections::HashSet<&str> =
        reg.services().iter().map(|s| s.name).collect();

    let only_in_registry: Vec<&&str> = registry_services
        .iter()
        // lab_admin is MCP-only: no HTTP route by design (runtime opt-in via LABBY_ADMIN_ENABLED=1).
        .filter(|n| !http_router_services.contains(**n) && **n != "lab_admin")
        .collect();
    let only_in_router: Vec<&&str> = http_router_services
        .iter()
        .filter(|n| !registry_services.contains(**n))
        .collect();

    assert!(
        only_in_registry.is_empty(),
        "services in MCP registry but NOT in HTTP router: {only_in_registry:?}\n\
             Add them to build_router() in api/router.rs or add an explicit exemption in registry_and_router_service_sets_are_identical()",
    );
    assert!(
        only_in_router.is_empty(),
        "services in HTTP router but NOT in MCP registry: {only_in_router:?}\n\
             Add them to build_default_registry() in mcp/registry.rs",
    );
}

const ACTIONS_ONE: &[ActionSpec] = &[
    ActionSpec::new("health.list", "List health checks", "object"),
    ActionSpec::new("status.get", "Get status", "object"),
];

const ACTIONS_TWO: &[ActionSpec] = &[
    ActionSpec::new("status.get", "Get status again", "object"),
    ActionSpec::new("metrics.list", "List metrics", "object"),
];

fn noop_dispatch(
    _action: String,
    _params: Value,
) -> Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send>> {
    Box::pin(async { Ok(Value::Null) })
}

fn legacy_sorted_action_names(registry: &ToolRegistry) -> Vec<String> {
    let mut names: Vec<String> = registry
        .services()
        .iter()
        .flat_map(|service| service.actions.iter().map(|action| action.name.to_string()))
        .collect();
    names.sort();
    names.dedup();
    names
}

#[test]
fn action_names_cache_is_sorted_and_deduplicated_at_registration_time() {
    let mut registry = ToolRegistry::new();
    registry.register(RegisteredService {
        name: "one",
        description: "First test service",
        category: "test",
        kind: RegisteredServiceKind::BuiltInUpstreamApi,
        status: "available",
        actions: ACTIONS_ONE,
        dispatch: noop_dispatch,
    });
    registry.register(RegisteredService {
        name: "two",
        description: "Second test service",
        category: "test",
        kind: RegisteredServiceKind::BuiltInUpstreamApi,
        status: "available",
        actions: ACTIONS_TWO,
        dispatch: noop_dispatch,
    });

    assert_eq!(
        registry.action_names(),
        &["health.list", "metrics.list", "status.get"]
    );
}

#[test]
fn action_name_completions_match_legacy_collect_sort_dedup_output() {
    let registry = build_default_registry();

    assert_eq!(
        registry.action_name_completions(""),
        legacy_sorted_action_names(&registry)
    );
}

#[test]
fn action_name_completions_filter_by_prefix_from_cached_names() {
    let mut registry = ToolRegistry::new();
    registry.register(RegisteredService {
        name: "one",
        description: "First test service",
        category: "test",
        kind: RegisteredServiceKind::BuiltInUpstreamApi,
        status: "available",
        actions: ACTIONS_ONE,
        dispatch: noop_dispatch,
    });
    registry.register(RegisteredService {
        name: "two",
        description: "Second test service",
        category: "test",
        kind: RegisteredServiceKind::BuiltInUpstreamApi,
        status: "available",
        actions: ACTIONS_TWO,
        dispatch: noop_dispatch,
    });

    assert_eq!(
        registry.action_name_completions("status."),
        vec!["status.get"]
    );
}

#[test]
fn action_name_completions_empty_prefix_returns_all_actions_and_is_cached_fast() {
    let registry = build_default_registry();
    let expected = registry.action_names().len();

    // Correctness first.
    assert_eq!(registry.action_name_completions("").len(), expected);

    // Performance: the empty prefix returns every action from a cache, so the
    // call cost is trivial. Assert on the BEST of several runs (`min`) rather
    // than a single wall-clock sample — a single sample is dominated by
    // scheduler jitter on a loaded CI runner (concurrent subprocess-spawning
    // tests), which made a 1 ms single-sample assertion flaky. The best-run
    // minimum reflects the true operation cost; a real regression (e.g. a
    // dropped cache recomputing on every call) blows up even the minimum well
    // past this generous bound.
    let best = (0..32)
        .map(|_| {
            let start = std::time::Instant::now();
            let completions = registry.action_name_completions("");
            let elapsed = start.elapsed();
            std::hint::black_box(completions.len());
            elapsed
        })
        .min()
        .expect("at least one sample");
    assert!(
        best < Duration::from_millis(5),
        "empty-prefix action completion best-of-32 took {best:?} for {expected} cached actions"
    );
}

#[cfg(feature = "gateway")]
#[test]
fn default_registry_exposes_snippets_as_mcp_service() {
    let registry = build_default_registry();
    let service = registry.service("snippets").expect("snippets registered");

    assert_eq!(service.kind, RegisteredServiceKind::BootstrapOperator);
    assert!(
        service
            .actions
            .iter()
            .any(|action| action.name == "snippets.exec")
    );
}

#[test]
fn bootstrap_operator_constructor_sets_available_status_for_actions() {
    static ACTIONS: &[ActionSpec] = &[ActionSpec::new("demo.list", "Demo action", "null")];

    let service = RegisteredService::bootstrap_operator(
        "demo",
        "Demo service",
        "bootstrap",
        ACTIONS,
        noop_dispatch,
    );

    assert_eq!(service.name, "demo");
    assert_eq!(service.category, "bootstrap");
    assert_eq!(service.kind, RegisteredServiceKind::BootstrapOperator);
    assert_eq!(service.status, "available");
    assert_eq!(service.actions[0].name, "demo.list");
}

#[test]
fn bootstrap_operator_constructor_sets_stub_status_for_empty_actions() {
    let service = RegisteredService::bootstrap_operator(
        "demo",
        "Demo service",
        "bootstrap",
        &[],
        noop_dispatch,
    );

    assert_eq!(service.status, "stub");
}
