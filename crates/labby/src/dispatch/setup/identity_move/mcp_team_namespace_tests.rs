use super::*;
use labby_auth::config::InboundProviderKind;
use serde_json::json;

#[tokio::test]
async fn mcp_team_identity_move_refuses_a_same_issuer_resource_change() {
    let directory = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(directory.path()).unwrap();
    let auth = AuthConfig {
        mode: AuthMode::OAuth,
        public_url: Some("https://labby.example.test".parse().unwrap()),
        inbound_provider: Some(InboundProviderKind::McpTeam),
        mcp_team: Some(
            serde_json::from_value(json!({
                "mcp":{"upstream":"team-fixture","url":"https://team.example.test/mcp/new"},
                "issuer_url":"https://team.example.test"
            }))
            .unwrap(),
        ),
        sqlite_path: paths.root().join("auth.db"),
        key_path: paths.root().join("auth-jwt.pem"),
        ..AuthConfig::default()
    };
    let sign_ins = SqliteStore::open(auth.sqlite_path.clone()).await.unwrap();
    sign_ins
        .activate_inbound_provider_checked(
            "mcp_team",
            "https://team.example.test",
            "old-resource",
            None,
            1,
        )
        .await
        .unwrap();
    let original = sign_ins.inbound_provider_state().await.unwrap();
    for confirm in [false, true] {
        let refusal = move_identities(
            &paths,
            &auth,
            MoveOptions {
                confirm,
                ..MoveOptions::default()
            },
        )
        .await
        .unwrap_err();
        assert!(refusal.to_string().contains("same issuer"));
    }
    assert_eq!(sign_ins.inbound_provider_state().await.unwrap(), original);
}
