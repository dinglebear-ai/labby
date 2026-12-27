use super::{redact_log_line, strip_terminal_escapes};

#[test]
fn log_line_redaction_removes_assigned_credentials_anywhere() {
    for line in [
        "Authorization: Bearer s3cr3t-token-value",
        "< authorization: Bearer s3cr3t",
        "Authorization: Digest username=\"u\", response=\"s3cr3t\"",
        "proxy-authorization: Basic s3cr3t",
        "INFO connecting password=s3cr3t to db",
        "INFO msg: token=s3cr3t",
        "INFO password = s3cr3t",
        "level=info api_key=s3cr3t,region=us",
        "PASSWORD=s3c;r3t,s3cr3t",
        r#"{"url":"https://x.test","clientSecret":"s3cr3t with spaces"}"#,
        r#"{\"access_token\":\"s3cr3t\"}"#,
        r#"truncated {"refreshToken": "s3cr3t"#,
        r#"escaped {\"token\":\"s3cr3t"#,
        r#"{"password":"quote\"s3cr3t"}"#,
        "{'Authorization': 'Bearer s3cr3t', 'accept': '*/*'}",
        "headers: {:x_api_key=>\"s3cr3t\"}",
        "spawn server --api-key s3cr3t --verbose",
        "spawn server --token=s3cr3t",
        "GET /v1?access_token=s3cr3t HTTP/1.1",
        "Cookie: sid=s3cr3t; theme=s3cr3t",
        "Set-Cookie: sid=s3cr3t; Path=/",
        "redis://:s3cr3t@cache:6379/0",
        "postgres://app:s3cr3t@db/app",
        "GITHUB_TOKEN=s3cr3t",
        "é password=s3cr3té",
    ] {
        let redacted = redact_log_line(line);
        assert!(!redacted.contains("s3cr3t"), "{line} -> {redacted}");
        assert_eq!(
            redact_log_line(&redacted),
            redacted,
            "a second pass changes nothing"
        );
    }
}

#[test]
fn log_line_redaction_keeps_ordinary_diagnostics() {
    for line in [
        "",
        "   at Object.<anonymous> (/srv/app/index.js:10:15)",
        "Error: Method not found",
        "listening on http://127.0.0.1:8080/mcp (pid=42)",
        "max_tokens=4096 sort_key=name AWS_ACCESS_KEY_ID=visible",
        "Missing environment variable GITHUB_TOKEN",
        "the token was rejected; the password is wrong",
        "ssh -i /home/labby/.ssh/key user@host: exit=255",
    ] {
        assert_eq!(redact_log_line(line), line);
    }
    assert_eq!(
        redact_log_line("host=db user=app password=x port=5432"),
        "host=db user=app password=[redacted] port=5432"
    );
    for line in [
        "Authorization: Bearer abcdefghij status=401",
        "Authorization: [redacted] status=401",
    ] {
        assert_eq!(
            redact_log_line(line),
            "Authorization: [redacted] status=401"
        );
    }
}

#[test]
fn log_line_redaction_is_bounded_on_adversarial_input() {
    let started = std::time::Instant::now();
    for unit in ["a:", "a=", "\"a\":\"", "\\\"", "a ", "--a "] {
        drop(redact_log_line(&unit.repeat(2048)));
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}

#[test]
fn colored_fields_are_redacted_once_their_escapes_are_removed() {
    for (line, plain) in [
        ("plain", "plain"),
        (
            "\u{1b}[3mtoken\u{1b}[0m\u{1b}[2m=\u{1b}[0ms3cr3t",
            "token=s3cr3t",
        ),
        (
            "password:\u{1b}[38;5;3m s3cr3t\u{1b}[0m",
            "password: s3cr3t",
        ),
        (
            "\u{1b}]0;title\u{7}api_key\u{1b}[m=s3cr3t",
            "api_key=s3cr3t",
        ),
        ("cut short \u{1b}[3", "cut short \u{1b}[3"),
    ] {
        let stripped = strip_terminal_escapes(line);
        assert_eq!(stripped, plain);
        assert!(!redact_log_line(&stripped).contains("s3cr3t"), "{line:?}");
    }
}

#[test]
fn short_terminal_escapes_do_not_hide_a_name_from_its_value() {
    // What `tput sgr0` prints for xterm-256color: a character set choice, then a reset.
    let stripped = strip_terminal_escapes("\u{1b}[31mAPI_TOKEN\u{1b}(B\u{1b}[m=unique-value");
    assert_eq!(stripped, "API_TOKEN=unique-value");
    assert!(!redact_log_line(&stripped).contains("unique-value"));
    let stripped = strip_terminal_escapes("API_TOKEN\u{1b}[m\u{f}=unique-value");
    assert_eq!(stripped, "API_TOKEN=unique-value");
    let key = "\u{1b}-----BEGIN PRIVATE KEY-----";
    assert!(strip_terminal_escapes(key).ends_with("-----BEGIN PRIVATE KEY-----"));
    assert!(strip_terminal_escapes("\u{1b}token=unique-value").ends_with("token=unique-value"));
    assert_eq!(strip_terminal_escapes("a\u{1b}7b\u{1b}=c\u{1b}Md"), "abcd");
}
