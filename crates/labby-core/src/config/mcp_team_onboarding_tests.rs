use super::*;

const CONFIG: &str = r#"
[auth]
mode = "oauth"
provider = "mcp_team"
public_url = "https://labby.example.invalid"
admin_email = "owner@example.invalid"
mcp_team_upstream = "team-worker"
mcp_team_issuer_url = "https://worker.example.invalid"

[[upstream]]
name = "team-worker"
url = "https://worker.example.invalid/mcp/team"
oauth = { mode = "authorization_code_pkce", registration = { strategy = "dynamic" } }
"#;

#[test]
fn onboarding_is_optional_and_accepts_only_explicit_member_policy() {
    let config: LabConfig = toml::from_str(CONFIG).unwrap();
    assert!(config.auth.unwrap().mcp_team_onboarding.is_none());
    let root = tempfile::tempdir().unwrap();
    let env = || {
        vec![
            (
                "LABBY_HOME".into(),
                root.path().to_string_lossy().into_owned(),
            ),
            ("LABBY_TOKEN_ENCRYPTION_KEY".into(), "00".repeat(32)),
        ]
    };
    let source = |policy: &str| format!("{CONFIG}\n[auth.mcp_team_onboarding]\n{policy}\n");
    let valid: LabConfig =
        toml::from_str(&source("team_id = \"selected\"\nrole = \"member\"")).unwrap();
    assert!(resolve_auth_for_config_with_env(&valid, env()).is_ok());
    for role in ["admin", "owner", "Member", " member"] {
        let config: LabConfig = toml::from_str(&source(&format!(
            "team_id = \"selected\"\nrole = \"{role}\""
        )))
        .unwrap();
        assert!(resolve_auth_for_config_with_env(&config, env()).is_err());
    }
    for policy in [
        "team_id = \"selected\"",
        "role = \"member\"",
        "team_id = \"selected\"\nrole = \"member\"\nexternal_role = \"admin\"",
    ] {
        assert!(toml::from_str::<LabConfig>(&source(policy)).is_err());
    }
    let mut wrong_provider = valid;
    let auth = wrong_provider.auth.as_mut().unwrap();
    auth.provider = Some("oidc".into());
    auth.oidc_issuer_url = Some("https://login.example.invalid".into());
    auth.oidc_client_id = Some("public-labby".into());
    assert!(resolve_auth_for_config_with_env(&wrong_provider, env()).is_err());
}
