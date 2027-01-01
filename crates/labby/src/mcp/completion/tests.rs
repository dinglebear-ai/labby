//! Tests for completion helpers. Suggestions for Labby's own prompts are
//! tested in `prompts/tests.rs`.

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
