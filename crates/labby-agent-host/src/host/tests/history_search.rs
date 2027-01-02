use super::*;

#[tokio::test]
async fn local_search_by_default_and_scoped_to_owner_workspace() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let (host, store, _, _) = host(Limits::default());
    let now = jiff::Timestamp::now();
    for (id, who, work) in [
        ("own", "alice", "/fixture"),
        ("other-workspace", "alice", "/other"),
        ("other-owner", "bob", "/fixture"),
    ] {
        store.0.lock().unwrap().insert(
            SessionId::new(id),
            SessionRecord {
                id: SessionId::new(id),
                owner: OwnerId::new(who),
                provider: ProviderKind::Codex,
                account: Some(AccountId::new("work")),
                provider_session_id: Some("fixture-id".into()),
                working_directories: vec![work.into()],
                title: Some("Untitled".into()),
                created_at: now,
                updated_at: now,
                read_only: false,
            },
        );
    }
    let mut alice = Client::new(&host, "alice");
    alice.initialize("a").await;
    let info = alice
        .call(
            "_labby/historySearchInfo",
            json!({ "channel":"ahp-root://"}),
        )
        .await;
    assert_eq!(info["result"]["available"], true);
    assert!(info["result"]["endpoint"].is_null());
    let local = alice.call("_labby/historySearch", json!({"channel":"ahp-root://","workspace":"/fixture","query":"topic","localOnly":true})).await;
    assert_eq!(local["result"]["eligible"], 1);
    // No actual network request can happen: test account resolver has no
    // searchable home. This tests the real RPC, not a UI simulation.
    host.set_history_search("http://127.0.0.1:9");
    let mut bob = Client::new(&host, "bob");
    bob.initialize("b").await;
    let denied = alice
        .call(
            "_labby/historySearch",
            json!({"channel":"ahp-root://","workspace":"/fixture","query":"topic"}),
        )
        .await;
    assert!(denied.get("error").is_some());
    for client in [&mut alice, &mut bob] {
        let response = client
            .call(
                "_labby/historySearch",
                json!({
                    "channel":"ahp-root://","workspace":"/fixture","query":"topic",
                    "consentEndpoint":"http://127.0.0.1:9/embed"
                }),
            )
            .await;
        assert_eq!(response["result"]["eligible"], 1);
        assert_eq!(response["result"]["searched"], 0);
        assert_eq!(response["result"]["items"], json!([]));
    }
}
