//! Tests for completion helpers. Distributed from `server.rs`
//! (bead `lab-kvji.24.1.6`). Hosts the shared `completion_test_registry`
//! fixture (also duplicated in `handlers_tools/tests.rs` to keep each
//! `tests.rs` self-contained per the test-distribution plan).

use super::complete_prompt_arg;
use crate::dispatch::error::ToolError;
use crate::registry::{RegisteredService, ToolRegistry};
use labby_primitives::action::ActionSpec;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;

const TEST_ACTIONS_ONE: &[ActionSpec] = &[
    ActionSpec {
        name: "health.list",
        description: "List queue",
        destructive: false,
        requires_admin: false,
        params: &[],
        returns: "object",
        output_schema: None,
    },
    ActionSpec {
        name: "status.get",
        description: "Search movies",
        destructive: false,
        requires_admin: false,
        params: &[],
        returns: "object",
        output_schema: None,
    },
];

const TEST_ACTIONS_TWO: &[ActionSpec] = &[
    ActionSpec {
        name: "metrics.list",
        description: "List calendar",
        destructive: false,
        requires_admin: false,
        params: &[],
        returns: "object",
        output_schema: None,
    },
    ActionSpec {
        name: "status.inspect",
        description: "Inspect status",
        destructive: false,
        requires_admin: false,
        params: &[],
        returns: "object",
        output_schema: None,
    },
];

fn noop_dispatch(
    _action: String,
    _params: Value,
) -> Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send>> {
    Box::pin(async { Ok(Value::Null) })
}

fn completion_test_registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(RegisteredService {
        name: "gateway-alpha",
        description: "Gateway alpha",
        category: "ops",
        kind: crate::registry::RegisteredServiceKind::BuiltInUpstreamApi,
        status: "available",
        actions: TEST_ACTIONS_ONE,
        dispatch: noop_dispatch,
    });
    registry.register(RegisteredService {
        name: "gateway-beta",
        description: "Gateway beta",
        category: "ops",
        kind: crate::registry::RegisteredServiceKind::BuiltInUpstreamApi,
        status: "available",
        actions: TEST_ACTIONS_TWO,
        dispatch: noop_dispatch,
    });
    registry
}

#[test]
fn completion_run_action_empty_action_prefix_lists_all_visible_action_names() {
    let registry = completion_test_registry();

    let completion = complete_prompt_arg(
        &crate::catalog::build_catalog(&registry),
        "run-action",
        "action",
        "",
    );

    assert_eq!(completion.values, registry.action_name_completions(""));
    assert_eq!(completion.total, Some(registry.action_names().len() as u32));
    assert_eq!(completion.has_more, Some(false));
}

#[test]
fn completion_run_action_action_prefix_filters_action_names() {
    let registry = completion_test_registry();

    let completion = complete_prompt_arg(
        &crate::catalog::build_catalog(&registry),
        "run-action",
        "action",
        "status.",
    );

    assert_eq!(
        completion.values,
        vec!["status.get".to_string(), "status.inspect".to_string()]
    );
}

#[test]
fn completion_prompt_service_arguments_filter_service_names() {
    let registry = completion_test_registry();

    let run_action = complete_prompt_arg(
        &crate::catalog::build_catalog(&registry),
        "run-action",
        "service",
        "gateway-a",
    );
    let discover = complete_prompt_arg(
        &crate::catalog::build_catalog(&registry),
        "service-discover",
        "service",
        "gateway-b",
    );

    assert_eq!(run_action.values, vec!["gateway-alpha".to_string()]);
    assert_eq!(discover.values, vec!["gateway-beta".to_string()]);
}

#[test]
fn completion_unknown_prompt_argument_returns_empty_result() {
    let registry = completion_test_registry();

    let completion = complete_prompt_arg(
        &crate::catalog::build_catalog(&registry),
        "run-action",
        "params",
        "{",
    );

    assert_eq!(completion.values, Vec::<String>::new());
    assert_eq!(completion.total, Some(0));
    assert_eq!(completion.has_more, Some(false));
}

/// A held completion was never sent: its error names the kind and the wait.
#[cfg(feature = "gateway")]
#[test]
fn a_held_completion_reports_rate_limited() {
    let error = super::completion_proxy_error(
        &labby_gateway::upstream::pool::CapabilityCallError::RateLimited {
            message: "alpha is rate limiting this gateway (HTTP 429 Too Many Requests); \
                      retry after 40 s"
                .to_string(),
        },
    );
    assert_eq!(error.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
    assert_eq!(
        error.data,
        Some(serde_json::json!({ "kind": "rate_limited" }))
    );
    assert!(error.message.contains("retry after 40 s"), "{error:?}");
}
