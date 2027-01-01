use super::*;

#[test]
fn an_answer_above_the_limit_keeps_the_connection_and_says_what_to_do() {
    let dropped = rmcp::ServiceError::ResponseTooLarge {
        max_line_length: 1000,
    };
    assert!(!service_error_affects_connection_health(&dropped));

    let error = CapabilityCallError::from_service_error(dropped, "failed".to_owned());
    assert!(
        matches!(&error, CapabilityCallError::ResponseTooLarge { message }
            if message.contains("1000 bytes")
                && message.contains("LABBY_UPSTREAM_MAX_RESPONSE_BYTES")
                && !message.contains("AsyncRwTransport")),
        "{error:?}"
    );
}
