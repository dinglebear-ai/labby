use super::*;

#[test]
fn required_string_reports_absent_or_wrong_type() {
    let missing = require_str(&serde_json::json!({}), "title").unwrap_err();
    assert_eq!(missing.kind(), "missing_param");
    assert_eq!(missing.user_message(), "missing required parameter `title`");

    for value in [
        serde_json::json!(null),
        serde_json::json!(12),
        serde_json::json!(false),
        serde_json::json!([]),
        serde_json::json!({}),
    ] {
        let params = serde_json::json!({"title": value});
        let invalid = require_str(&params, "title").unwrap_err();
        assert_eq!(invalid.kind(), "invalid_param");
        assert_eq!(invalid.user_message(), "parameter `title` must be a string");
    }
    for value in ["example", ""] {
        let params = serde_json::json!({"title": value});
        assert_eq!(require_str(&params, "title").unwrap(), value);
    }
}
