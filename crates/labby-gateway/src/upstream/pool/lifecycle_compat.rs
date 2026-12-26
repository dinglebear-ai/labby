//! Compatibility negotiation for gateway-to-upstream MCP connections.
//!
//! Labby's downstream server remains on the current stateless lifecycle. This
//! module only handles independently versioned upstream servers.

use rmcp::model::{ErrorCode, ProtocolVersion, ServerResult};
use rmcp::service::{ClientInitializeError, ClientLifecycleMode};

const DISCOVERY_SERVER_INFO_META_KEY: &str = "io.modelcontextprotocol/serverInfo";

pub(super) fn legacy_protocol_version() -> ProtocolVersion {
    ProtocolVersion::LATEST_WITH_INITIALIZE
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LifecycleAttempt {
    Modern,
    LegacyInitialize,
}

impl LifecycleAttempt {
    pub(super) fn mode(self) -> ClientLifecycleMode {
        match self {
            // Modern first. Callers retry on a newly-created transport when a
            // peer rejects discovery or returns a discovery-shaped result that
            // the active SDK cannot decode; never reuse a partially-negotiated
            // stream for the initialize fallback.
            Self::Modern => ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
            Self::LegacyInitialize => ClientLifecycleMode::Initialize,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Modern => "discover-2026",
            Self::LegacyInitialize => "initialize",
        }
    }
}

fn result_carries_discovery_server_info(result: &ServerResult) -> bool {
    let Ok(value) = serde_json::to_value(result) else {
        return false;
    };

    value
        .get("_meta")
        .and_then(|meta| meta.as_object())
        .is_some_and(|meta| meta.contains_key(DISCOVERY_SERVER_INFO_META_KEY))
}

fn discovery_response_was_misclassified(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let Some(ClientInitializeError::ExpectedInitResult(Some(result))) =
            cause.downcast_ref::<ClientInitializeError>()
        else {
            return false;
        };

        result_carries_discovery_server_info(result)
    })
}

fn no_compatible_protocol_version(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ClientInitializeError>(),
            Some(ClientInitializeError::NoCompatibleProtocolVersion { .. })
        )
    })
}

fn modern_discovery_error_must_not_downgrade(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let Some(ClientInitializeError::JsonRpcError(error)) =
            cause.downcast_ref::<ClientInitializeError>()
        else {
            return false;
        };
        error.code == ErrorCode::HEADER_MISMATCH
            || error.code == ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY
            || error.code == ErrorCode::UNSUPPORTED_PROTOCOL_VERSION
    })
}

/// The peer answered the handshake request with the standard "method not found"
/// code. The code decides; the message is free text that each server words its
/// own way.
pub(super) fn handshake_method_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ClientInitializeError>(),
            Some(ClientInitializeError::JsonRpcError(error))
                if error.code == ErrorCode::METHOD_NOT_FOUND
        )
    })
}

// Older middleware uses generic JSON-RPC error codes rather than the modern
// typed protocol contract. Require the attempted version and an advertised
// supported retry version, not merely a message mentioning a protocol error.
fn legacy_jsonrpc_version_rejection(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let Some(ClientInitializeError::JsonRpcError(error)) =
            cause.downcast_ref::<ClientInitializeError>()
        else {
            return false;
        };
        let message = error.message.to_ascii_lowercase();
        matches!(error.code.0, -32600 | -32000)
            && message.contains("unsupported protocol version")
            && message.contains("2026-07-28")
            && message.contains("supported versions:")
            && message.contains("2025-11-25")
    })
}

fn http_status_code(message: &str) -> Option<u16> {
    let start = message.find("http ")? + "http ".len();
    message.get(start..start + 3)?.parse().ok()
}

/// Which kind of transport produced a connect error.
///
/// The distinction matters for one signal only: a discovery stream that closed
/// before any response arrived. rmcp's streamable HTTP worker does not surface
/// a JSON-RPC *error* frame received over SSE during the initialize phase; it
/// keeps draining for a success response and then quits with an empty stream.
/// A legacy HTTP server's `-32601` for `server/discover` is therefore only ever
/// observable as `connection closed: discover response`, so on network
/// transports that message is treated as legacy evidence. On stdio the same
/// message means the child closed stdout, which proves nothing about the
/// lifecycle it speaks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LifecycleTransport {
    /// Streamable HTTP, Unix-socket HTTP, or WebSocket.
    Network,
    /// A child process speaking MCP over its stdio pipes.
    Stdio,
}

/// Select a retry only when an error proves lifecycle incompatibility.
pub(super) fn compatibility_retry(
    error: &anyhow::Error,
    transport: LifecycleTransport,
) -> Option<LifecycleAttempt> {
    if modern_discovery_error_must_not_downgrade(error) {
        return None;
    }
    if discovery_response_was_misclassified(error) || no_compatible_protocol_version(error) {
        return Some(LifecycleAttempt::LegacyInitialize);
    }

    // Ahead of every text check: HTTP statuses that must not downgrade arrive as
    // transport errors, never as a typed JSON-RPC error, so a status quoted in
    // this message is only the server's wording.
    if handshake_method_not_found(error) {
        return Some(LifecycleAttempt::LegacyInitialize);
    }

    let message = format!("{error:#}").to_ascii_lowercase();

    if let Some(status) = http_status_code(&message) {
        if matches!(status, 401 | 403 | 429) || status >= 500 {
            return None;
        }
        // HTTP middleware strips the body to a bounded compatibility marker.
        // This legacy header rejection is distinct from typed modern errors.
        if transport == LifecycleTransport::Network
            && status == 400
            && message.contains("unsupported mcp-protocol-version")
        {
            return Some(LifecycleAttempt::LegacyInitialize);
        }
    }

    if legacy_jsonrpc_version_rejection(error) {
        return Some(LifecycleAttempt::LegacyInitialize);
    }

    if message.contains("unsupported mcp-protocol-version")
        || message.contains("unsupported protocol version")
    {
        return None;
    }

    if transport == LifecycleTransport::Network
        && http_status_code(&message)
            .is_some_and(|status| matches!(status, 400 | 404 | 405 | 415 | 422))
    {
        return Some(LifecycleAttempt::LegacyInitialize);
    }

    if message.contains("method not found")
        || message.contains("method not supported")
        || message.contains("unknown method")
        || (message.contains("-32601") && message.contains("server/discover"))
    {
        return Some(LifecycleAttempt::LegacyInitialize);
    }

    if message.contains("missing session id")
        || message.contains("no valid session id")
        || message.contains("expect initialize request")
        || message.contains("expected initialize request")
        || message.contains("invalid params")
        || message.contains("invalid request parameters")
    {
        return Some(LifecycleAttempt::LegacyInitialize);
    }

    // See `LifecycleTransport`: only a network peer's closed discovery stream
    // carries a swallowed legacy rejection.
    if transport == LifecycleTransport::Network
        && message.contains("connection closed: discover response")
    {
        return Some(LifecycleAttempt::LegacyInitialize);
    }

    None
}

/// Name the cause when a peer that rejected `server/discover` rejects the
/// `initialize` fallback as an unknown method too. Any other fallback failure is
/// returned as it came, so auth and rate-limit handling still sees it.
pub(super) fn explain_failed_fallback(error: anyhow::Error) -> anyhow::Error {
    if !handshake_method_not_found(&error) {
        return error;
    }
    anyhow::anyhow!(
        "upstream knows neither MCP handshake method (server/discover, initialize); \
         check that its address or command is an MCP server: {error}"
    )
}

pub(super) fn log_fallback(
    upstream: &str,
    transport: &str,
    attempt: LifecycleAttempt,
    error: &anyhow::Error,
) {
    let reason = error
        .to_string()
        .lines()
        .map(labby_runtime::redact::redact_log_line)
        .collect::<Vec<_>>()
        .join("\n");
    tracing::info!(
        surface = "dispatch",
        service = "upstream.pool",
        action = "upstream.lifecycle.fallback",
        kind = "upstream_lifecycle_incompatible",
        upstream,
        transport,
        from = LifecycleAttempt::Modern.label(),
        to = attempt.label(),
        reason = %reason,
        "upstream is incompatible with the modern MCP lifecycle; retrying with compatibility negotiation"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_when_an_unexpected_result_carries_discovery_server_info() {
        let result = serde_json::from_value::<ServerResult>(serde_json::json!({
            "resultType": "complete",
            "supportedVersions": ["2026-07-28", "2025-11-25"],
            "capabilities": {"tools": {}},
            "ttlMs": 0,
            "cacheScope": "private",
            "_meta": {
                "io.modelcontextprotocol/serverInfo": {
                    "name": "modern-server",
                    "version": "1.0.0"
                }
            }
        }))
        .expect("unexpected result should deserialize through the SDK union");
        let error = anyhow::Error::new(ClientInitializeError::ExpectedInitResult(Some(result)));

        for transport in [LifecycleTransport::Network, LifecycleTransport::Stdio] {
            assert_eq!(
                compatibility_retry(&error, transport),
                Some(LifecycleAttempt::LegacyInitialize)
            );
        }
    }

    #[test]
    fn does_not_retry_an_unexpected_result_without_discovery_server_info() {
        let result = serde_json::from_value::<ServerResult>(serde_json::json!({
            "resultType": "complete",
            "_meta": {"traceId": "not-discovery"}
        }))
        .expect("tool-shaped result should deserialize");
        let error = anyhow::Error::new(ClientInitializeError::ExpectedInitResult(Some(result)));

        for transport in [LifecycleTransport::Network, LifecycleTransport::Stdio] {
            assert_eq!(compatibility_retry(&error, transport), None);
        }
    }

    #[test]
    fn retries_only_for_explicit_lifecycle_incompatibility() {
        for message in [
            "JSON-RPC error: -32601: server/discover",
            "server/discover failed: No valid session ID provided",
            "JSON-RPC error: -32601: server/discover",
            "server/discover: Invalid request parameters",
            "JSON-RPC error: -32602: Invalid request parameters(\"\")",
            "JSON-RPC error: -32601: Method not supported",
            "HTTP 422 Unprocessable Entity: Unexpected message, expect initialize request",
        ] {
            for transport in [LifecycleTransport::Network, LifecycleTransport::Stdio] {
                assert_eq!(
                    compatibility_retry(&anyhow::anyhow!(message), transport),
                    Some(LifecycleAttempt::LegacyInitialize),
                    "{message} over {transport:?}"
                );
            }
        }
    }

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

    #[test]
    fn closed_discovery_stream_is_legacy_evidence_only_on_network_transports() {
        let error = anyhow::anyhow!("connection closed: discover response");
        assert_eq!(
            compatibility_retry(&error, LifecycleTransport::Network),
            Some(LifecycleAttempt::LegacyInitialize),
            "rmcp swallows a legacy server's SSE error frame during initialize"
        );
        assert_eq!(
            compatibility_retry(&error, LifecycleTransport::Stdio),
            None,
            "a stdio child that closed stdout proved nothing about its lifecycle"
        );
    }

    #[test]
    fn retries_when_discovery_has_no_mutually_supported_version() {
        let error = anyhow::Error::new(ClientInitializeError::NoCompatibleProtocolVersion {
            client_supported: vec![ProtocolVersion::V_2026_07_28],
            server_supported: vec![ProtocolVersion::V_2025_11_25],
        });
        for transport in [LifecycleTransport::Network, LifecycleTransport::Stdio] {
            assert_eq!(
                compatibility_retry(&error, transport),
                Some(LifecycleAttempt::LegacyInitialize)
            );
        }
    }

    #[test]
    fn uncorrelated_discover_error_is_not_legacy_evidence() {
        let error = anyhow::Error::new(ClientInitializeError::UncorrelatedErrorResponse {
            expected: rmcp::model::RequestId::Number(0),
            received: rmcp::model::RequestId::String("server-error".into()),
        });
        for transport in [LifecycleTransport::Network, LifecycleTransport::Stdio] {
            assert_eq!(
                compatibility_retry(&error, transport),
                None,
                "uncorrelated middleware errors must not force a legacy downgrade over {transport:?}"
            );
        }
    }

    #[test]
    fn retries_explicit_legacy_jsonrpc_version_rejection() {
        for code in [-32600, -32000] {
            let error = anyhow::Error::new(ClientInitializeError::JsonRpcError(
                rmcp::model::ErrorData::new(
                    ErrorCode(code),
                    "Unsupported protocol version: 2026-07-28. Supported versions: 2025-11-25",
                    None,
                ),
            ));
            assert_eq!(
                compatibility_retry(&error, LifecycleTransport::Network),
                Some(LifecycleAttempt::LegacyInitialize)
            );
        }
    }

    #[test]
    fn retries_explicit_legacy_header_version_rejection_only_on_network() {
        let error = anyhow::anyhow!("HTTP 400: unsupported mcp-protocol-version");
        assert_eq!(
            compatibility_retry(&error, LifecycleTransport::Network),
            Some(LifecycleAttempt::LegacyInitialize)
        );
        assert_eq!(compatibility_retry(&error, LifecycleTransport::Stdio), None);
    }

    #[test]
    fn unsupported_protocol_text_alone_is_not_legacy_evidence() {
        for message in ["unsupported protocol version"] {
            for transport in [LifecycleTransport::Network, LifecycleTransport::Stdio] {
                assert_eq!(
                    compatibility_retry(&anyhow::anyhow!(message), transport),
                    None,
                    "{message} over {transport:?}"
                );
            }
        }
    }

    #[test]
    fn does_not_retry_ambiguous_legacy_version_rejection() {
        for message in [
            "Unsupported protocol version",
            "Unsupported protocol version: 2026-07-28",
            "Unsupported protocol version: 2026-07-28. Supported versions: 2025-06-18",
        ] {
            let error = anyhow::Error::new(ClientInitializeError::JsonRpcError(
                rmcp::model::ErrorData::new(ErrorCode(-32600), message, None),
            ));
            assert_eq!(
                compatibility_retry(&error, LifecycleTransport::Network),
                None
            );
        }
    }

    #[test]
    fn does_not_downgrade_modern_protocol_contract_errors() {
        for code in [
            ErrorCode::HEADER_MISMATCH,
            ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY,
            ErrorCode::UNSUPPORTED_PROTOCOL_VERSION,
        ] {
            let error = anyhow::Error::new(ClientInitializeError::JsonRpcError(
                rmcp::model::ErrorData::new(
                    code,
                    "Unsupported protocol version: 2026-07-28. Supported versions: 2025-11-25",
                    None,
                ),
            ));
            for transport in [LifecycleTransport::Network, LifecycleTransport::Stdio] {
                assert_eq!(compatibility_retry(&error, transport), None);
            }
        }
    }

    #[test]
    fn stdio_error_wrapper_preserves_typed_modern_protocol_rejection() {
        let wrapped = super::super::stdio_stderr::StdioConnectError::without_diagnostics(
            ClientInitializeError::JsonRpcError(rmcp::model::ErrorData::new(
                ErrorCode::UNSUPPORTED_PROTOCOL_VERSION,
                "unsupported protocol version",
                None,
            )),
        );

        assert_eq!(
            compatibility_retry(wrapped.protocol_error(), LifecycleTransport::Stdio),
            None,
            "stdio diagnostics must not erase typed fail-closed protocol errors"
        );
    }

    #[test]
    fn plain_legacy_http_4xx_can_retry_on_network_transports() {
        for message in [
            "HTTP 400 Bad Request",
            "HTTP 404 Not Found",
            "HTTP 405 Method Not Allowed",
            "HTTP 415 Unsupported Media Type",
            "HTTP 422 Unprocessable Entity",
        ] {
            assert_eq!(
                compatibility_retry(&anyhow::anyhow!(message), LifecycleTransport::Network),
                Some(LifecycleAttempt::LegacyInitialize),
                "{message}"
            );
        }
    }

    #[test]
    fn does_not_downgrade_operational_or_authentication_failures() {
        for message in [
            "HTTP 401 Unauthorized: Unsupported MCP-Protocol-Version: 2026-07-28",
            "HTTP 403 Forbidden: Unsupported MCP-Protocol-Version: 2026-07-28",
            "HTTP 429: Unsupported MCP-Protocol-Version: 2026-07-28",
            "HTTP 502: Unsupported MCP-Protocol-Version: 2026-07-28",
            "HTTP 401 Unauthorized",
            "HTTP 401 Unauthorized: method not found",
            "HTTP 403 Forbidden: expect initialize request",
            "HTTP 429 Too Many Requests: method not found",
            "HTTP 500 Internal Server Error",
            "HTTP 500 Internal Server Error: method not found",
            "connection timed out",
            "certificate verify failed",
            "connection closed: initialize response",
        ] {
            for transport in [LifecycleTransport::Network, LifecycleTransport::Stdio] {
                assert_eq!(
                    compatibility_retry(&anyhow::anyhow!(message), transport),
                    None,
                    "{message} over {transport:?}"
                );
            }
        }
    }
}
