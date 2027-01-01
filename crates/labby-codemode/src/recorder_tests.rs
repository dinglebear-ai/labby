#![allow(clippy::panic)]

use super::*;
use serde_json::json;

#[test]
fn recorded_text_is_redacted_and_bounded() {
    let text = recorded_text(&json!({"password": "hunter2", "q": "x"}), 512).unwrap();
    assert!(!text.contains("hunter2"), "{text}");
    assert!(text.contains("\"q\":\"x\""), "{text}");
    assert_eq!(recorded_text(&json!("x".repeat(600)), 512), None);
}

#[test]
fn a_failure_keeps_whether_it_may_have_changed_something() {
    let end = |error| match call_end(&Err(error)) {
        CallEnd::Failed {
            no_effects,
            answered,
            ..
        } => (no_effects, answered),
        CallEnd::Ok { .. } => panic!("an error is no success"),
    };
    let new = CodeModeCallError::new;
    assert_eq!(end(new("timeout", "no answer")), (false, false));
    assert_eq!(end(new("cancelled", "stopped")), (false, false));
    assert_eq!(end(new("invalid_param", "bad")), (true, false));
    assert_eq!(
        end(new("conflict", "row exists").answered_by_server()),
        (false, true)
    );
    // The server picks the kind; that a tool ran is what counts.
    let ran = end(CodeModeCallError::tool_execution(
        "a::b",
        "conflict",
        None,
        "the tool said no",
        Default::default(),
        Default::default(),
        None,
    ));
    assert_eq!(ran, (false, true));
}
