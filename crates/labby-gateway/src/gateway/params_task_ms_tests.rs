use super::CodeModeSetParams;
use serde_json::{from_value, json};

#[test]
fn task_after_ms_preserves_optional_and_representable_values() {
    assert_eq!(
        from_value::<CodeModeSetParams>(json!({}))
            .unwrap()
            .task_after_ms,
        None
    );
    assert_eq!(
        from_value::<CodeModeSetParams>(json!({ "task_after_ms": null }))
            .unwrap()
            .task_after_ms,
        None
    );
    for value in [0, 2_000, i64::MAX as u64] {
        assert_eq!(
            from_value::<CodeModeSetParams>(json!({ "task_after_ms": value }))
                .unwrap()
                .task_after_ms,
            Some(value)
        );
    }
}

#[test]
fn task_after_ms_rejects_values_outside_the_stored_integer_range() {
    let error = from_value::<CodeModeSetParams>(json!({ "task_after_ms": i64::MAX as u64 + 1 }))
        .unwrap_err();
    assert!(error.to_string().contains("task_after_ms"));
    assert!(from_value::<CodeModeSetParams>(json!({ "task_after_ms": -1 })).is_err());
    assert!(from_value::<CodeModeSetParams>(json!({ "task_after_ms": "2000" })).is_err());
}
