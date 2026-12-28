use super::*;

#[test]
fn mcp_team_funnel_resolves_only_named_interactive_upstream() {
    let resource = url::Url::parse("https://node.example.invalid:8443/mcp").unwrap();
    let home = tempfile::tempdir().unwrap();
    let config: crate::config::LabConfig = toml::from_str(
        r#"
[auth]
mode = "oauth"
provider = "mcp_team"
admin_email = "owner@example.invalid"
mcp_team_upstream = "team"
mcp_team_issuer_url = "https://worker.example.invalid"

[[upstream]]
name = "team"
url = "https://worker.example.invalid/mcp/team"
oauth = { mode = "authorization_code_pkce", registration = { strategy = "dynamic" } }
"#,
    )
    .unwrap();
    let env = || {
        vec![
            (
                "LABBY_HOME".into(),
                home.path().to_string_lossy().into_owned(),
            ),
            ("LABBY_TOKEN_ENCRYPTION_KEY".into(), "00".repeat(32)),
            (
                "LABBY_MCP_TEAM_URL".into(),
                "https://untrusted.example.invalid/mcp".into(),
            ),
        ]
    };
    let resolved = resolve_self_hosted_auth_config_with_env(&config, &resource, env()).unwrap();
    let staff = resolved.mcp_team.unwrap();
    assert_eq!(staff.mcp.upstream, "team");
    assert_eq!(
        staff.mcp.url.as_str(),
        "https://worker.example.invalid/mcp/team"
    );
    assert_eq!(
        resolved.public_url.unwrap().as_str(),
        "https://node.example.invalid:8443/"
    );
    assert_eq!(resolved.resource_path, "/mcp");

    let mut missing = config.clone();
    missing.upstream.clear();
    assert!(resolve_self_hosted_auth_config_with_env(&missing, &resource, env()).is_err());

    let mut mismatched = env();
    mismatched.push((
        "LABBY_PUBLIC_URL".into(),
        "https://wrong.example.invalid".into(),
    ));
    assert!(resolve_self_hosted_auth_config_with_env(&config, &resource, mismatched).is_err());

    // Selecting the provider through an environment override uses the same
    // full-config resolver, even if the file still names another provider.
    let mut override_config = config;
    override_config.auth.as_mut().unwrap().provider = Some("google".into());
    let mut override_env = env();
    override_env.push(("LABBY_AUTH_PROVIDER".into(), "mcp_team".into()));
    let resolved =
        resolve_self_hosted_auth_config_with_env(&override_config, &resource, override_env)
            .unwrap();
    assert_eq!(
        resolved.mcp_team.unwrap().mcp.url.as_str(),
        "https://worker.example.invalid/mcp/team"
    );
}
