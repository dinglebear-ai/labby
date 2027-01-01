use super::*;

#[test]
fn a_call_that_changes_a_resource_is_metered_like_a_tool() {
    for id in ["stat_resource", "list_directory", "read_resource"] {
        assert!(is_internal_tool_id(&format!("__lab_internal::{id}")));
    }
    for id in ["write_resource", "delete_resource"] {
        let id = format!("__lab_internal::{id}");
        assert!(!is_internal_tool_id(&id) && is_reserved_tool_id(&id));
    }
}

#[test]
fn over_ceiling_fallback_is_limited_to_discovery_contracts() {
    for (id, expected) in [
        ("__lab_internal::semantic_rank", json!({"ranked": []})),
        ("__lab_internal::describe_types", json!({"dts": null})),
    ] {
        assert_eq!(
            internal_call_over_ceiling_response(7, id.into(), false),
            CodeModeRunnerInput::ToolResult {
                seq: 7,
                result: expected
            }
        );
    }
    for id in [
        "__lab_internal::read_resource",
        "__lab_internal::read_artifact",
        "__lab_internal::get_prompt",
        "__lab_internal::get_skill",
        "__lab_internal::unknown",
    ] {
        let (seq, error) = match internal_call_over_ceiling_response(7, id.into(), false) {
            CodeModeRunnerInput::ToolError { seq, error } => Some((seq, error)),
            _ => None,
        }
        .expect("retrieval must reject");
        assert_eq!(seq, 7);
        assert_eq!(error.kind(), "internal_call_budget_exceeded");
        assert_eq!(error.origin, crate::CodeModeErrorOrigin::Budget);
        assert_eq!(error.tool.as_deref(), Some(id));
    }
}
