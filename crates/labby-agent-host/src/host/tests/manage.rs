//! A client's fork, delete and rename stay within its own sessions, and the
//! last title it gave is the one its agent keeps.

use super::*;

#[tokio::test]
async fn another_owner_can_neither_fork_nor_delete_a_session() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;
    let before = provider.calls();
    let fork = json!({"channel": "ahp-session:/s2",
        "_meta": {"acp": {"fork": {"session": "ahp-session:/s1"}}}});
    let delete = json!({"channel": "ahp-session:/s1", "_meta": {"acp": {"delete": true}}});
    for (method, params) in [("createSession", fork), ("disposeSession", delete)] {
        let answer = bob.call(method, params).await;
        assert_eq!(answer["error"]["code"], -32001, "{answer}");
    }
    assert_eq!(provider.calls(), before);
    assert_eq!(store.0.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_last_title_is_the_one_the_agent_keeps() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/slow").await;
    for (seq, title) in [(1, "One"), (2, "Two"), (3, "Three")] {
        let rename = json!({"type": "session/titleChanged", "title": title});
        alice.dispatch("ahp-session:/slow", seq, rename).await;
    }
    provider_saw(&provider, "stored acp-slow Three").await;
    // One at a time, so the agent cannot end up with an older one.
    let mut calls = provider.calls();
    calls.retain(|call| call.starts_with("title") || call.starts_with("stored"));
    for pair in calls.chunks(2) {
        let title = pair[0].strip_prefix("title acp-slow ").unwrap();
        let title = title.strip_suffix(" default").unwrap();
        assert_eq!(pair[1], format!("stored acp-slow {title}"), "{calls:?}");
    }
    assert_eq!(calls.last().unwrap(), "stored acp-slow Three");
    assert!(calls.len() <= 6, "{calls:?}");
}

/// The same sessions on a host that has just started.
fn restarted(store: &Store, provider: &Provider) -> TestHost {
    Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        Accounts,
        Recorder::default(),
    )
}

/// Whether the agent takes titles is not known before it runs, and a new title
/// is no reason to run it.
#[tokio::test]
async fn a_title_waits_for_an_agent_that_has_not_run_yet() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    let host = restarted(&store, &provider);
    let unknown = &provider.1.offers_unknown;
    unknown.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c2").await;
    let snapshot = alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let chat = &snapshot["result"]["snapshot"]["state"]["defaultChat"];
    let chat = chat.as_str().unwrap().to_owned();
    let before = provider.calls();
    let rename = json!({"type": "session/titleChanged", "title": "New"});
    alice.dispatch("ahp-session:/s1", 1, rename).await;
    alice
        .wait(|m| action_of(m, "session/titleChanged") && m["params"]["origin"].is_object())
        .await;
    // What the agent says of old does not count until it has been told.
    let dispatcher = host.dispatcher();
    let title = || dispatcher.session_state("ahp-session:/s1").unwrap().title;
    dispatcher.agent_titled("ahp-session:/s1", "Old", false);
    assert_eq!(title(), "New");
    alice.dispatch(&chat, 2, turn("t1")).await;
    provider_saw(&provider, "stored acp-s1 New").await;
    dispatcher.agent_titled("ahp-session:/s1", "Old", false);
    assert_eq!(title(), "New");
    let mut calls = provider.calls().split_off(before.len());
    calls.retain(|call| !call.starts_with("extras"));
    assert_eq!(
        calls,
        [
            "start s1 /tmp/work Some(\"acp-s1\") default",
            "title acp-s1 New default",
            "stored acp-s1 New",
        ]
    );
}

/// A session that never ran since this host started, or ended, still has its
/// history with the agent.
#[tokio::test]
async fn a_stopped_session_is_renamed_and_deleted_without_starting_it() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    let host = restarted(&store, &provider);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c2").await;
    let before = provider.calls();
    alice
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let rename = json!({"type": "session/titleChanged", "title": "New"});
    alice.dispatch("ahp-session:/s1", 1, rename).await;
    provider_saw(&provider, "stored acp-s1 New").await;
    let delete = json!({"channel": "ahp-session:/s1", "_meta": {"acp": {"delete": true}}});
    let answer = alice.call("disposeSession", delete).await;
    assert!(answer.get("error").is_none(), "{answer}");
    provider_saw(&provider, "forget s1").await;
    let calls = provider.calls()[before.len()..].join("\n");
    assert!(calls.contains("delete acp-s1"), "{calls}");
    assert!(!calls.contains("start s1"), "{calls}");
    assert!(store.0.lock().unwrap().is_empty());
}

/// The agent has deleted it, so it goes here too, whoever is still there.
#[tokio::test]
async fn a_delete_goes_on_when_its_client_has_left() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    let gate = provider.hold_starts();
    let delete = json!({"channel": "ahp-session:/s1", "_meta": {"acp": {"delete": true}}});
    alice
        .send(json!({"jsonrpc": "2.0", "id": 99, "method": "disposeSession", "params": delete}))
        .await;
    provider_saw(&provider, "delete acp-s1").await;
    // Closed on both sides: the host is done with it.
    drop(alice.conn.inbound);
    while alice.conn.outbound.recv().await.is_some() {}
    gate.add_permits(1);
    provider_saw(&provider, "forget s1").await;
    assert!(host.dispatcher().session_state("ahp-session:/s1").is_none());
    assert!(store.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_fork_takes_over_what_its_session_was_given() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let created = alice
        .call(
            "createSession",
            json!({"channel": "ahp-session:/s1", "provider": "claude",
                "workingDirectories": ["file:///tmp/work"],
                "_meta": {"acp": {
                    "mcpServers": [{"name": "browser", "command": "x", "args": [], "env": []}],
                    "systemPrompt": {"mode": "append", "content": [{"type": "text", "text": "Be brief."}]},
                    "agentOptions": {"settings": {"fastMode": true}},
                }}}),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    alice.wait(|m| m["method"] == "root/sessionAdded").await;
    let dispatcher = host.dispatcher();
    let ready = |uri: &str| {
        let state = dispatcher.session_state(uri).unwrap();
        state.lifecycle == ahp_types::state::SessionLifecycle::Ready
    };
    for _ in 0..200 {
        if ready("ahp-session:/s1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let fork = json!({"channel": "ahp-session:/s2",
        "_meta": {"acp": {"fork": {"session": "ahp-session:/s1"}}}});
    let answer = alice.call("createSession", fork).await;
    assert!(answer.get("error").is_none(), "{answer}");
    provider_saw(&provider, "extras s2 1 servers, prompt true").await;
    provider_saw(&provider, r#"options s2 {"settings":{"fastMode":true}}"#).await;
    let copy = "fork s2 of acp-s1, instructed false";
    provider_saw(&provider, copy).await;
}

/// Nothing proves that a new Claude account is the old one, so the refusal
/// promises nothing and says what is left to do.
#[tokio::test]
async fn deleting_a_chat_of_a_removed_account_says_what_is_left_to_do() {
    #[derive(Clone, Default)]
    struct Removed(Arc<std::sync::atomic::AtomicBool>);
    impl AccountResolver for Removed {
        async fn resolve(
            &self,
            owner: &OwnerId,
            provider: ProviderKind,
            requested: Option<&AccountId>,
        ) -> Result<AccountLaunch> {
            if self.0.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(crate::AgentHostError::NotFound("account".into()));
            }
            Accounts.resolve(owner, provider, requested).await
        }
    }
    let (store, provider, removed) = (Store::default(), Provider::default(), Removed::default());
    let host = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        removed.clone(),
        Recorder::default(),
    );
    let mut alice = Client {
        conn: host.connect(OwnerId::new("alice")),
        next_id: 0,
        seen: Vec::new(),
        patience: Duration::from_secs(5),
    };
    alice.initialize("c1").await;
    let params = json!({"channel": "ahp-session:/s1", "provider": "claude",
        "workingDirectories": ["file:///tmp/work"], "config": {"account": "work"}});
    alice.call("createSession", params).await;
    assert!(wait_ready(&mut alice, "ahp-session:/s1").await);
    removed.0.store(true, std::sync::atomic::Ordering::SeqCst);
    let delete = json!({"channel": "ahp-session:/s1", "_meta": {"acp": {"delete": true}}});
    let refused = alice.call("disposeSession", delete).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains("its claude account was removed"), "{why}");
    assert!(why.contains("without _meta.acp.delete"), "{why}");
    assert!(!why.contains("--machine-login"), "{why}");
    assert_eq!(store.0.lock().unwrap().len(), 1);
    // As it says, it can still go from here.
    let here = json!({"channel": "ahp-session:/s1"});
    let gone = alice.call("disposeSession", here).await;
    assert!(gone.get("error").is_none(), "{gone}");
    provider_saw(&provider, "forget s1").await;
}
