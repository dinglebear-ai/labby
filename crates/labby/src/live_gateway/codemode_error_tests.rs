//! What the CLI makes of an error that a server's `codemode` tool answers with.
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::json;

use super::codemode_result_value;
use crate::dispatch::error::ToolError;

/// The envelope a Labby MCP tool answers with, as text and as structure.
#[test]
fn a_labby_envelope_keeps_its_error_and_advice() {
    let error = ToolError::Sdk {
        sdk_kind: "code_mode_timeout".to_owned(),
        message: "the run passed its time limit".to_owned(),
    };
    let envelope = crate::mcp::result_format::tool_error_envelope("codemode", "call_tool", &error);
    let text = CallToolResult::error(vec![ContentBlock::text(envelope.to_string())]);
    for result in [text, CallToolResult::structured_error(envelope.clone())] {
        let read = codemode_result_value(result).expect_err("isError must fail");
        assert_eq!(read.kind(), "code_mode_timeout", "{read:?}");
        assert_eq!(read.user_message(), "the run passed its time limit");
        let advice = read.to_agent_value();
        for field in ["recovery", "side_effects", "origin"] {
            assert_eq!(advice[field], envelope["error"][field], "{field}: {advice}");
        }
    }
}

/// `error` that is no envelope says nothing about the kind, so the rest of the
/// answer still counts.
#[test]
fn an_error_field_without_a_kind_is_not_an_envelope() {
    let result = CallToolResult::structured_error(json!({
        "kind": "auth_failed",
        "message": "configured token was rejected",
        "error": "rejected",
    }));
    let read = codemode_result_value(result).expect_err("isError must fail");
    assert_eq!(read.kind(), "auth_failed");
    assert_eq!(read.user_message(), "configured token was rejected");
}
