use super::{ToolError, checked_authorization_deadline};
use std::time::Duration;
use tokio::time::Instant;

#[test]
fn deadline_accepts_representable_durations_and_refuses_overflow() {
    let now = Instant::now();
    for timeout in [
        Duration::ZERO,
        Duration::from_secs(1),
        Duration::from_secs(60),
    ] {
        assert_eq!(
            checked_authorization_deadline(now, timeout).unwrap(),
            now + timeout
        );
    }
    assert!(matches!(
        checked_authorization_deadline(now, Duration::MAX),
        Err(ToolError::Sdk { sdk_kind, message })
            if sdk_kind == "invalid_param" && message == "authorization timeout is too large"
    ));
}
