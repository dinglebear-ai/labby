use super::*;

#[test]
fn login_diagnostic_linear_mcp_config_check_does_not_claim_verification() {
    let dir = tempfile::tempdir().unwrap();
    let config = labby_auth::config::AuthConfigBuilder::new()
        .env_prefix("LABBY")
        .default_data_dir(dir.path())
        .build_from_sources(
            [
                ("LABBY_AUTH_MODE", "oauth"),
                ("LABBY_AUTH_PROVIDER", "linear"),
                ("LABBY_PUBLIC_URL", "https://lab.example.invalid"),
                ("LABBY_AUTH_ADMIN_EMAIL", "owner@example.invalid"),
                (
                    "LABBY_LINEAR_WORKSPACE_ID",
                    "00000000-0000-0000-0000-000000000001",
                ),
                ("LABBY_LINEAR_MCP_UPSTREAM", "tracker"),
                (
                    "LABBY_LINEAR_MCP_URL",
                    "https://tracker.example.invalid/mcp",
                ),
                (
                    "LABBY_TOKEN_ENCRYPTION_KEY",
                    "0000000000000000000000000000000000000000000000000000000000000000",
                ),
            ]
            .into_iter()
            .map(|(key, value)| (key.into(), value.into())),
        )
        .unwrap();
    let finding = run_auth_checks_with_config(Some(&config))
        .into_iter()
        .find(|finding| finding.check == "auth:linear-client-id")
        .unwrap();
    assert!(matches!(finding.severity, Severity::Ok));
    assert!(finding.message.contains("configuration only"));
    assert!(finding.message.contains("get_user(me)"));
    assert!(finding.message.contains("separate operation"));
}
