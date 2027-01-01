use super::*;

#[test]
fn an_event_without_an_upstream_part_is_labbys_own() {
    assert_eq!(event_source("ci/build"), "ci");
    assert_eq!(event_source("ci/a/b"), "ci");
    assert_eq!(event_source("labby.notification.created"), NATIVE_NAMESPACE);
}

#[tokio::test]
async fn a_wait_ends_when_its_upstream_stops_being_shared() {
    let dir = tempfile::tempdir().unwrap();
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        crate::gateway::runtime::GatewayRuntimeHandle::default(),
    );
    let mut config = crate::upstream::pool::testsupport::named_test_upstream_config("ci");
    config.share_with_members = true;
    manager.replace_config_for_tests(vec![config.clone()]).await;
    let member = ToolScope::default().omit_admin_namespaces();
    tokio::time::pause();
    let wait = while_allowed(&manager, &member, "ci", async {
        tokio::time::sleep(SCOPE_RECHECK * 3).await;
        Ok(json!("still shared"))
    });
    assert_eq!(wait.await.unwrap(), "still shared");

    config.share_with_members = false;
    let ended = while_allowed(&manager, &member, "ci", async {
        manager.replace_config_for_tests(vec![config]).await;
        std::future::pending().await
    });
    assert_eq!(ended.await.unwrap_err().kind(), "forbidden");
}
