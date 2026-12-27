use super::*;

#[test]
fn retries_on_the_method_not_found_code_whatever_its_message() {
    for message in [
        "",
        "no",
        "Not found",
        "Unauthorized method",
        "unsupported protocol version",
        "HTTP 501 Not Implemented",
    ] {
        let error = anyhow::Error::new(ClientInitializeError::JsonRpcError(
            rmcp::model::ErrorData::new(ErrorCode::METHOD_NOT_FOUND, message, None),
        ))
        .context("connect upstream");
        for transport in [LifecycleTransport::Network, LifecycleTransport::Stdio] {
            assert_eq!(
                compatibility_retry(&error, transport),
                Some(LifecycleAttempt::LegacyInitialize),
                "{message:?} over {transport:?}"
            );
        }
    }
}

#[test]
fn only_a_method_not_found_fallback_failure_is_explained() {
    let typed = |code| {
        anyhow::Error::new(ClientInitializeError::JsonRpcError(
            rmcp::model::ErrorData::new(code, "no", None),
        ))
    };
    let explained = explain_failed_fallback(typed(ErrorCode::METHOD_NOT_FOUND)).to_string();
    assert!(
        explained.contains("check that its address or command is an MCP server")
            && explained.ends_with("JSON-RPC error: -32601: no"),
        "{explained}"
    );

    let other = explain_failed_fallback(typed(ErrorCode::INTERNAL_ERROR));
    assert_eq!(other.to_string(), "JSON-RPC error: -32603: no");
    assert!(other.downcast_ref::<ClientInitializeError>().is_some());
}

#[test]
fn method_not_found_code_quoted_in_other_text_is_not_legacy_evidence() {
    let typed = |code, message: &'static str| {
        anyhow::Error::new(ClientInitializeError::JsonRpcError(
            rmcp::model::ErrorData::new(ErrorCode(code), message, None),
        ))
    };
    for error in [
        typed(-32603, "backend answered -32601: Not found"),
        typed(-32000, "Unauthorized (-32601)"),
        typed(-32001, "Not found"),
        anyhow::anyhow!("tools/list failed: -32601: Not found"),
        anyhow::anyhow!("HTTP 401 Unauthorized: -32601: Not found"),
        anyhow::anyhow!("HTTP 403 Forbidden: -32601: server/discover"),
    ] {
        for transport in [LifecycleTransport::Network, LifecycleTransport::Stdio] {
            assert_eq!(
                compatibility_retry(&error, transport),
                None,
                "{error:#} over {transport:?}"
            );
        }
    }
}
