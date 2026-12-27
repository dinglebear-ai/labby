use serde_json::json;

use super::render;
use crate::output::{ColorPolicy, OutputFormat, RenderEnv};

#[test]
fn a_log_event_shows_the_details_that_have_no_column() {
    let entries = json!({"entries": [{
        "level": "ERROR",
        "message": "connect failed",
        "service": "gateway",
        "kind": null,
        "fields": {
            "message": "connect failed",
            "service": "gateway",
            "upstream": "docs",
            "attempt": 3,
            "error": "connection refused\u{1b}[2J",
            "peer": {"port": 8765},
            "agent": "\u{9b}2J",
        },
    }]});
    let format = OutputFormat::from_json_flag(false, ColorPolicy::Plain, RenderEnv::stdout());
    let shown = render(&entries, format).unwrap();
    assert!(shown.contains("upstream=docs attempt=3 "), "{shown}");
    assert!(
        shown.contains(r#"error="connection refused\u001b[2J""#),
        "{shown}"
    );
    assert!(shown.contains(r#"peer={"port":8765}"#), "{shown}");
    assert!(shown.contains(r#"agent="\u009b2J""#), "{shown}");
    // Shown once, in their own columns.
    assert_eq!(shown.matches("connect failed").count(), 1, "{shown}");
    assert_eq!(shown.matches("gateway").count(), 1, "{shown}");
}

#[test]
fn an_event_without_other_details_has_an_empty_field_list() {
    let entries = json!([{"message": "started", "fields": {"message": "started"}}]);
    let format = OutputFormat::from_json_flag(false, ColorPolicy::Plain, RenderEnv::stdout());
    let shown = render(&entries, format).unwrap();
    assert!(!shown.contains("keys"), "{shown}");
    assert!(shown.trim_end().ends_with('-'), "{shown}");
}
