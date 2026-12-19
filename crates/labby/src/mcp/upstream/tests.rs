//! Tests for direct upstream MCP result normalization.

use super::normalize_upstream_result;
use crate::mcp::envelope::build_error;
use labby_gateway::upstream::tool_error::{LABBY_ERROR_META_KEY, McpToolSafetyHints};
use rmcp::model::{CallToolResult, ContentBlock, MetaObject};
use serde_json::json;

#[test]
fn completed_user_error_is_enriched_without_poisoning_health() {
    let upstream = CallToolResult::error(vec![ContentBlock::text(
        build_error(
            "gateway-alpha",
            "status.update",
            "missing_param",
            "need title",
        )
        .to_string(),
    )]);

    let (normalized, kind) = normalize_upstream_result(
        "status",
        "call_tool",
        "gateway-alpha",
        upstream,
        &McpToolSafetyHints::default(),
    );

    assert_eq!(kind, "missing_param");
    assert_eq!(normalized.content.len(), 1, "no Labby block is prepended");
    let value = &normalized.meta.as_ref().expect("Labby meta")[LABBY_ERROR_META_KEY];
    assert_eq!(value["origin"], "tool_execution");
    assert_eq!(value["tool"], "gateway-alpha::status");
    assert_eq!(value["recovery"]["action"], "revise_and_retry");
}

/// FR-6 (issue #210, lab-41e7m.2): a SUCCESSFUL upstream result must relay
/// every payload channel byte-identically — structuredContent, content
/// blocks, and `_meta` all untouched. The error-path test below pins the same
/// for `isError` results, apart from Labby's own namespaced `_meta` key.
#[test]
fn successful_upstream_result_relays_every_channel_byte_identically() {
    let mut meta = MetaObject::default();
    meta.0.insert("vendor.trace".to_string(), json!("trace-7"));
    meta.0
        .insert("ui".to_string(), json!({"resourceUri": "ui://x/y.html"}));
    let mut upstream = CallToolResult::success(vec![
        ContentBlock::text("{\"rows\": [1, 2]}"),
        ContentBlock::image("aGVsbG8=", "image/png"),
    ]);
    upstream.structured_content = Some(json!({
        "rows": [1, 2],
        "falsy_but_present": false,
        "nested": {"unicode": "π ≠ 3.14"}
    }));
    upstream.meta = Some(meta);
    let original = upstream.clone();

    let (normalized, kind) = normalize_upstream_result(
        "status",
        "call_tool",
        "gateway-alpha",
        upstream,
        &McpToolSafetyHints::default(),
    );

    assert_eq!(kind, "ok");
    assert_eq!(
        normalized, original,
        "success results must pass through the proxy byte-identically — no enrichment, no rewrap, no meta edits"
    );
}

#[test]
fn completed_error_retains_every_upstream_payload_channel() {
    let mut meta = MetaObject::default();
    meta.0.insert("vendor.trace".to_string(), json!("trace-42"));
    let structured = json!({
        "machineReadable": true,
        "details": ["one", "two"]
    });
    let mut upstream = CallToolResult::structured_error(structured.clone()).with_meta(Some(meta));
    upstream.content = vec![
        ContentBlock::text(
            json!({
                "error": {
                    "kind": "server_error",
                    "message": "upstream exploded",
                    "vendorCode": 503
                }
            })
            .to_string(),
        ),
        ContentBlock::text("second diagnostic block"),
    ];
    let original_content = upstream.content.clone();

    let (normalized, kind) = normalize_upstream_result(
        "status",
        "call_tool",
        "gateway-alpha",
        upstream,
        &McpToolSafetyHints::default(),
    );

    assert_eq!(kind, "tool_error");
    assert_eq!(normalized.is_error, Some(true));
    assert_eq!(normalized.content, original_content);
    assert_eq!(
        normalized.structured_content,
        Some(structured),
        "structuredContent must still match the tool's outputSchema"
    );
    let meta = normalized.meta.expect("metadata preserved and enriched");
    assert_eq!(meta.0["vendor.trace"], "trace-42");
    assert!(meta.0.contains_key(LABBY_ERROR_META_KEY));
    assert_eq!(
        meta.0.len(),
        2,
        "Labby adds only its own namespaced _meta key"
    );
}
