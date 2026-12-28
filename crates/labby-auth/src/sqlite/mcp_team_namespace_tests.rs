use super::*;

#[tokio::test]
async fn mcp_team_namespace_cannot_change_under_one_issuer_even_without_live_signins() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SqliteStore::open_with_key(tmp.path().join("auth.db"), None)
        .await
        .unwrap();
    let issuer = "https://team.example.test";
    store
        .activate_inbound_provider_checked("mcp_team", issuer, "resource-a", None, 1)
        .await
        .unwrap();
    let before = store.inbound_provider_state().await.unwrap();
    store.end_all_sign_ins().await.unwrap();
    assert!(
        store
            .activate_inbound_provider_checked("mcp_team", issuer, "resource-b", None, 2)
            .await
            .is_err()
    );
    assert!(
        store
            .activate_inbound_provider_checked("oidc", issuer, "other-provider", None, 3)
            .await
            .is_err()
    );
    assert_eq!(store.inbound_provider_state().await.unwrap(), before);
    store
        .activate_inbound_provider_checked(
            "mcp_team",
            "https://team-other.example.test",
            "resource-c",
            None,
            4,
        )
        .await
        .unwrap();
}
