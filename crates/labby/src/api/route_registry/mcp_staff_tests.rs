use super::*;

#[test]
fn mcp_staff_login_has_one_exclusive_callback() {
    let routes =
        oauth_protocol_descriptors_for_provider(labby_auth::config::InboundProviderKind::McpStaff);
    let callbacks: Vec<_> = routes
        .iter()
        .filter(|route| route.handler == "auth_callback")
        .collect();
    assert_eq!(callbacks.len(), 1);
    assert_eq!(callbacks[0].path, "/auth/mcp-staff/callback");
    assert!(routes.iter().any(|route| route.path == "/token"));
    assert!(routes.iter().any(|route| route.path == "/native/callback"));
}
