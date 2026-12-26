//! Which failures say that an upstream does not have a capability at all.
use rmcp::ServiceError;
use rmcp::model::{ErrorCode, ErrorData};
use rmcp::transport::DynamicTransportError;

use super::is_capability_unsupported;

fn answer(code: i32, message: &str) -> ServiceError {
    ServiceError::McpError(ErrorData::new(ErrorCode(code), message.to_owned(), None))
}

fn transport(message: &str) -> ServiceError {
    ServiceError::TransportSend(DynamicTransportError::from_parts(
        "test",
        std::any::TypeId::of::<()>(),
        Box::new(std::io::Error::other(message.to_owned())),
    ))
}

#[test]
fn an_answer_that_says_so_is_an_absent_capability() {
    for error in [
        answer(-32_601, "tools/list"),
        answer(-32_601, "anything at all"),
        answer(-32_000, "Method not found"),
        answer(-32_603, "method not found: tools/list"),
        answer(-32_000, "Not implemented"),
        transport(r#"HTTP 400: {"error": {"code": -32601, "message": "no such method"}}"#),
        transport("JSON-RPC error: -32601: Method not supported"),
    ] {
        assert!(is_capability_unsupported(&error), "{error}");
    }
}

/// Such a server has tools and failed to list them. Taking it for one without
/// tools would connect it with an empty list.
#[test]
fn a_failure_that_only_mentions_the_code_or_the_text_is_a_failure() {
    for error in [
        answer(-32_603, "search backend answered -32601"),
        answer(-32_603, "ticket 4-32601 could not be read"),
        answer(-32_000, "database: Method not found on driver"),
        transport("connection reset after 1-32601 bytes"),
    ] {
        assert!(!is_capability_unsupported(&error), "{error}");
    }
}
