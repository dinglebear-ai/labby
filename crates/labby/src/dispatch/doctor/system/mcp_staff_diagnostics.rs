use super::*;

#[test]
fn mcp_staff_login_doctor_reports_configuration_not_verification() {
    let dir = tempfile::tempdir().unwrap();
    let config = labby_auth::config::AuthConfigBuilder::new()
        .env_prefix("LABBY")
        .default_data_dir(dir.path())
        .build_from_sources(
            [
                ("LABBY_AUTH_MODE", "oauth"),
                ("LABBY_AUTH_PROVIDER", "mcp_staff"),
                ("LABBY_PUBLIC_URL", "https://lab.example.invalid"),
                ("LABBY_AUTH_ADMIN_EMAIL", "owner@example.invalid"),
                ("LABBY_MCP_STAFF_UPSTREAM", "staff-worker"),
                ("LABBY_MCP_STAFF_URL", "https://worker.example.invalid/mcp"),
                (
                    "LABBY_MCP_STAFF_ISSUER_URL",
                    "https://worker.example.invalid",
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
    let findings = run_auth_checks_with_config(Some(&config));
    for check in ["auth:mcp-staff-upstream", "auth:mcp-staff-issuer"] {
        let finding = findings
            .iter()
            .find(|finding| finding.check == check)
            .unwrap();
        assert!(matches!(finding.severity, Severity::Ok));
        assert!(finding.message.contains("configuration only"));
        assert!(!finding.message.contains("worker.example.invalid"));
    }
    assert!(
        findings
            .iter()
            .all(|finding| finding.check != "auth:linear-workspace-id")
    );
}
