use super::*;

#[test]
fn typed_and_handshake_failures_count_and_others_do_not() {
    let typed = oauth_required(OauthError::NeedsReauth("gone".into()));
    assert!(typed.to_string().starts_with("oauth_required: "));
    assert!(connect_needs_sign_in(&typed));
    assert!(matches!(
        sign_in_connect_error(&typed),
        Some(CapabilityCallError::SignInRequired { .. })
    ));
    assert!(connect_needs_sign_in(&anyhow::anyhow!(
        "Send message error: Auth required, when send discover request"
    )));
    for text in ["connection refused", "401 rows read", "unauthorized"] {
        assert!(!connect_needs_sign_in(&anyhow::anyhow!(text)), "{text}");
    }
}

/// The server's own words about authentication are its answer.
#[test]
fn an_mcp_error_never_counts() {
    let error =
        rmcp::ServiceError::McpError(rmcp::ErrorData::internal_error("Auth required", None));
    assert!(!request_needs_sign_in(&error));
}

#[test]
fn known_tools_are_kept_per_person() {
    let known = KnownSubjectTools::default();
    let tool: rmcp::model::Tool =
        serde_json::from_value(serde_json::json!({"name": "add", "inputSchema": {}})).unwrap();
    known.remember(&("notes".into(), "ana".into()), &[tool]);
    assert!(known.offered("notes", "ana", "add"));
    assert!(!known.offered("notes", "ben", "add"));
    assert!(!known.offered("notes", "ana", "drop"));
}
