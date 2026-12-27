use super::*;

#[test]
fn redacts_url_logins_without_a_user_name_or_with_at_signs() {
    for (input, expected) in [
        (
            "redis://:only-password@cache.local:6379/0",
            "[REDACTED]cache.local:6379/0",
        ),
        (
            "postgres://admin:first@second@db.local/app",
            "[REDACTED]db.local/app",
        ),
        (
            "postgres://admin:trailing@@db.local/app",
            "[REDACTED]db.local/app",
        ),
        (
            "postgres://admin@tenant:password@db.local/app",
            "[REDACTED]db.local/app",
        ),
    ] {
        assert_eq!(redact_secret_like_segments(input), expected);
        assert_eq!(
            redact_secret_like_segments(&format!("--dsn={input} --verbose")),
            format!("--dsn={expected} --verbose")
        );
    }
}

#[test]
fn url_login_redaction_stops_at_the_host() {
    for text in [
        "https://db.local:5432/users/@me",
        "ssh://git@host.local:22/repo",
        "ssh://git@host.local/repo:v1@main",
        r#"{"repo":"ssh://git@host.local","contact":"a@b.local"}"#,
    ] {
        assert_eq!(redact_secret_like_segments(text), text);
    }
    assert_eq!(
        redact_secret_like_segments("postgres://u:p@db.local?contact=a@b.local"),
        "[REDACTED]db.local?contact=a@b.local"
    );
    // Compact JSON has no spaces, so fields after a login must survive.
    assert_eq!(
        redact_secret_like_segments(r#"{"url":"postgres://u:p@db.local","contact":"a@b.local"}"#),
        r#"{"url":"[REDACTED]db.local","contact":"a@b.local"}"#
    );
}
