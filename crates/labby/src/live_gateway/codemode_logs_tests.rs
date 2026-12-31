//! What `labby code run` shows of a script's console lines.
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{Value, json};

use super::codemode_result_value;

/// A `codemode` answer: the trace as structure, the whole response as text.
fn answer(logs: Value) -> CallToolResult {
    let response = json!({"result": {"ok": true}, "calls": [], "logs": logs});
    let mut result = CallToolResult::success(vec![
        ContentBlock::text(response.to_string()),
        ContentBlock::text("a notice from the server"),
    ]);
    result.structured_content = Some(json!({
        "kind": "code_mode_execute_trace",
        "call_count": 0,
        "calls": [],
        "result": {"ok": true},
        "logs_count": logs.as_array().map_or(0, Vec::len),
    }));
    result
}

#[test]
fn a_run_keeps_the_lines_that_the_script_logged() {
    let value = codemode_result_value(answer(json!(["checked 12 rows, row 7 is bad"]))).unwrap();
    assert_eq!(value["logs"], json!(["checked 12 rows, row 7 is bad"]));
    assert_eq!(value["logs_count"], 1);
    assert_eq!(value["result"], json!({"ok": true}));
}

#[test]
fn a_run_that_logged_nothing_says_nothing_of_logs() {
    let value = codemode_result_value(answer(json!([]))).unwrap();
    assert!(value.get("logs").is_none(), "{value}");
}
