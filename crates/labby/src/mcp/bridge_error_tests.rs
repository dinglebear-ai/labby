use rmcp::service::ServiceError;

use super::bridge_error;

/// The SDK's own text tells the caller to change Labby's source code.
#[test]
fn an_answer_above_the_size_limit_says_what_the_caller_can_do() {
    let error = bridge_error(
        "call_tool",
        ServiceError::ResponseTooLarge {
            max_line_length: 25_165_825,
        },
    );
    let data = error.data.as_ref().expect("agent metadata");
    assert_eq!(data["kind"], "response_too_large");
    let text = format!("{} {data}", error.message);
    assert!(text.contains("LABBY_UPSTREAM_MAX_RESPONSE_BYTES"), "{text}");
    assert!(!text.contains("AsyncRwTransport"), "{text}");
}
