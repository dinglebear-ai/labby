//! What the index names, and what the next start brings, when a session goes on
//! in another one of its agent.

use super::*;

const SESSION: &str = "ahp-session:/modes";

/// A session with one turn, which its agent can fork before.
async fn cuttable() -> (TestHost, Store, Provider, Client, String) {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, SESSION).await;
    alice.call("subscribe", json!({"channel": chat})).await;
    alice.dispatch(&chat, 1, turn("t1")).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    (host, store, provider, alice, chat)
}

fn forks_before_the_first(host: &TestHost) {
    let cursor = json!({"cursorId": "c1", "capabilities": {"fork": {}}});
    let dispatcher = host.dispatcher();
    dispatcher.set_cuts(SESSION, [(None, cursor)].into());
}

fn cut() -> Value {
    json!({"type": "chat/truncated"})
}

fn agent_session(store: &Store) -> Option<String> {
    let rows = store.0.lock().unwrap();
    rows[&SessionId::new("modes")].provider_session_id.clone()
}

async fn until(what: impl Fn() -> bool) {
    for _ in 0..300 {
        if what() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(what(), "not in time");
}

/// A session that was never prompted may not be there to load again, so none is
/// made before the next message.
#[tokio::test]
async fn a_chat_cut_whole_starts_anew_with_the_next_message() {
    for restart in [false, true] {
        let (_host, store, provider, mut alice, mut chat) = cuttable().await;
        let again;
        let rename = json!({"type": "session/titleChanged", "title": "Mine"});
        alice.dispatch(SESSION, 2, rename).await;
        provider_saw(&provider, "stored acp-modes Mine").await;
        alice.dispatch(&chat, 3, cut()).await;
        until(|| agent_session(&store).is_none()).await;
        let before = provider.calls().len();
        if restart {
            let (limits, store, provider) = (Limits::default(), store.clone(), provider.clone());
            again = Host::new(limits, store, provider, Accounts, Recorder::default());
            alice = Client::new(&again, "alice");
            alice.initialize("c1").await;
            let answer = alice.call("subscribe", json!({"channel": SESSION})).await;
            let state = &answer["result"]["snapshot"]["state"];
            state["defaultChat"].as_str().unwrap().clone_into(&mut chat);
        }
        alice.dispatch(&chat, 4, turn("t2")).await;
        until(|| agent_session(&store).is_some()).await;
        let title = || {
            let calls = provider.calls();
            calls[before..]
                .iter()
                .any(|call| call == "stored acp-modes Mine")
        };
        until(title).await;
        let calls = provider.calls()[before..].join("\n");
        assert!(calls.contains("start modes /tmp/work None"), "{calls}");
    }
}

#[tokio::test]
async fn a_cut_the_index_does_not_take_is_undone() {
    let (_host, store, provider, alice, chat) = cuttable().await;
    store.2.store(true, std::sync::atomic::Ordering::SeqCst);
    alice.dispatch(&chat, 2, cut()).await;
    provider_saw(&provider, "close modes").await;
    store.2.store(false, std::sync::atomic::Ordering::SeqCst);
    alice.dispatch(&chat, 3, turn("t2")).await;
    let resumed = |call: &String| call.starts_with("start modes /tmp/work Some(\"acp-modes\")");
    until(|| provider.calls().iter().any(resumed)).await;
    assert_eq!(agent_session(&store).as_deref(), Some("acp-modes"));
}

/// The chat has its whole history again then, so a restarted host must not open
/// the copy without it.
#[tokio::test]
async fn the_index_does_not_keep_a_copy_whose_agent_exited() {
    for exits in [false, true] {
        let (host, store, provider, alice, chat) = cuttable().await;
        forks_before_the_first(&host);
        let (events, receiver) = mpsc::channel(8);
        let _pump = host.run_provider_events(receiver);
        let gate = provider.hold_starts();
        alice.dispatch(&chat, 2, cut()).await;
        provider_saw(&provider, "fork modes of acp-modes, instructed false").await;
        if exits {
            let (session_id, reason) = (SessionId::new("modes"), "killed".into());
            let exited = ProviderEvent::Exited { session_id, reason };
            events.send(exited).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        gate.add_permits(1);
        let closes = || {
            provider
                .calls()
                .iter()
                .filter(|call| *call == "close modes")
                .count()
        };
        let named = if exits { "acp-modes" } else { "acp-modes-copy" };
        until(|| closes() == 1 + usize::from(exits)).await;
        until(|| agent_session(&store).as_deref() == Some(named)).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(agent_session(&store).as_deref(), Some(named));
    }
}

/// The delete would not reach the session that the cut goes on in.
#[tokio::test]
async fn a_session_that_is_being_deleted_is_not_cut() {
    let (host, _, provider, mut alice, chat) = cuttable().await;
    forks_before_the_first(&host);
    let gate = provider.hold_starts();
    let delete = json!({"channel": SESSION, "_meta": {"acp": {"delete": true}}});
    alice
        .send(json!({"jsonrpc": "2.0", "id": 99, "method": "disposeSession", "params": delete.clone()}))
        .await;
    provider_saw(&provider, "delete acp-modes").await;
    // A second delete waits for no agent, and leaves the first one's mark.
    let again = alice.call("disposeSession", delete).await;
    assert_eq!(
        again["error"]["code"],
        ahp_types::errors::ahp_error_codes::CONFLICT,
        "{again}"
    );
    alice.dispatch(&chat, 2, cut()).await;
    let answer = alice.wait(|m| action_of(m, "chat/truncated")).await;
    assert!(answer["params"]["rejectionReason"].is_string(), "{answer}");
    gate.add_permits(1);
    provider_saw(&provider, "forget modes").await;
    assert!(!provider.calls().iter().any(|call| call.starts_with("fork")));
}

/// After a restart only the agent may have the older messages.
#[tokio::test]
async fn a_chat_that_lacks_its_history_is_not_cut_whole() {
    let (_host, store, provider, _alice, _) = cuttable().await;
    let (limits, rows) = (Limits::default(), store.clone());
    let host = Host::new(limits, rows, provider, Accounts, Recorder::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let answer = alice.call("subscribe", json!({"channel": SESSION})).await;
    let state = &answer["result"]["snapshot"]["state"];
    let chat = state["defaultChat"].as_str().unwrap().to_owned();
    alice.dispatch(&chat, 1, turn("t2")).await;
    let turns = || host.dispatcher().chat_state(&chat).unwrap().turns.len();
    until(|| turns() == 1).await;
    alice.call("subscribe", json!({"channel": chat})).await;
    alice.dispatch(&chat, 2, cut()).await;
    let refused = |m: &Value| m["params"]["rejectionReason"].is_string();
    let answer = alice.wait(refused).await;
    let why = answer["params"]["rejectionReason"].as_str().unwrap();
    assert!(why.contains("whole history"), "{answer}");
    host.dispatcher().shows_all(SESSION);
    alice.dispatch(&chat, 3, cut()).await;
    until(|| agent_session(&store).is_none()).await;
}

/// A setting waits for the message that starts the new session.
#[tokio::test]
async fn a_setting_alone_starts_no_new_session() {
    let (host, store, provider, alice, chat) = cuttable().await;
    alice.dispatch(&chat, 2, cut()).await;
    until(|| agent_session(&store).is_none()).await;
    let before = provider.calls().len();
    let change = json!({"type": "session/configChanged", "config": {"mode": "code"}});
    alice.dispatch(SESSION, 3, change).await;
    until(|| {
        host.dispatcher()
            .kept_settings(SESSION)
            .contains_key("mode")
    })
    .await;
    assert_eq!(provider.calls().len(), before);
}

/// Adds the agent session `id` to Labby as a chat from outside it.
async fn import(host: &TestHost, provider: &Provider, owner: &str, id: &str) -> bool {
    *provider.1.stored.lock().unwrap() = vec![crate::provider::StoredChat {
        status: Default::default(),
        id: id.to_owned(),
        folder: "/tmp/work".into(),
        title: None,
        updated_at: None,
        archived: false,
    }];
    let (owner, account) = (OwnerId::new(owner), AccountId::new("machine-1"));
    let ids = vec![id.to_owned()];
    let import = host.import_chats(&owner, ProviderKind::Claude, &account, ids);
    import.await.unwrap()[0].skipped.is_none()
}

/// How many sessions go on in the agent session `id`.
fn sessions_in(store: &Store, id: &str) -> usize {
    let rows = store.0.lock().unwrap();
    let id = Some(id);
    rows.values()
        .filter(|row| row.provider_session_id.as_deref() == id)
        .count()
}

/// The agent has a copy before Labby's index does. If an import takes it just
/// then, the session stays where it was.
#[tokio::test]
async fn a_copy_that_an_import_took_is_not_in_two_sessions() {
    let (host, store, provider, alice, chat) = cuttable().await;
    forks_before_the_first(&host);
    let gate = provider.hold_starts();
    alice.dispatch(&chat, 2, cut()).await;
    provider_saw(&provider, "fork modes of acp-modes, instructed false").await;
    assert!(import(&host, &provider, "alice", "acp-modes-copy").await);
    gate.add_permits(1);
    let closes = || {
        provider
            .calls()
            .iter()
            .filter(|c| *c == "close modes")
            .count()
    };
    until(|| closes() == 2).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(sessions_in(&store, "acp-modes-copy"), 1);
    assert_eq!(agent_session(&store).as_deref(), Some("acp-modes"));
}

/// Nor is the session that one starts anew in.
#[tokio::test]
async fn a_session_that_starts_anew_does_not_share_what_an_import_took() {
    let (host, store, provider, mut alice, chat) = cuttable().await;
    alice.dispatch(&chat, 2, cut()).await;
    until(|| agent_session(&store).is_none()).await;
    assert!(import(&host, &provider, "alice", "acp-modes").await);
    alice.dispatch(&chat, 3, turn("t2")).await;
    alice.wait(|m| action_of(m, "chat/error")).await;
    assert_eq!(sessions_in(&store, "acp-modes"), 1);
}

/// The version a session leaves behind is not another person's to take.
#[tokio::test]
async fn a_version_left_behind_stays_its_owners() {
    let (host, store, provider, alice, chat) = cuttable().await;
    alice.dispatch(&chat, 2, cut()).await;
    until(|| agent_session(&store).is_none()).await;
    assert!(!import(&host, &provider, "carol", "acp-modes").await);
    assert!(import(&host, &provider, "alice", "acp-modes").await);
}

/// Nor is a copy that the agent is still making, whose id Labby has yet to
/// hear. It has the messages of the chat it was copied from.
#[tokio::test]
async fn a_copy_under_way_is_not_another_persons_to_take() {
    let (host, store, provider, alice, chat) = cuttable().await;
    forks_before_the_first(&host);
    let gate = provider.hold_starts();
    alice.dispatch(&chat, 2, cut()).await;
    provider_saw(&provider, "fork modes of acp-modes, instructed false").await;
    assert!(!import(&host, &provider, "carol", "acp-modes-copy").await);
    let listed = async |at: jiff::Timestamp| {
        provider.1.stored.lock().unwrap()[0].updated_at = Some(at);
        let (carol, account) = (OwnerId::new("carol"), AccountId::new("machine-1"));
        let page = host.list_chats(&carol, ProviderKind::Claude, &account, None, 10);
        page.await.unwrap().chats.len()
    };
    let now = jiff::Timestamp::now();
    assert_eq!(listed(now).await, 0);
    // One from before is not that copy.
    assert_eq!(listed(now - jiff::SignedDuration::from_hours(1)).await, 1);
    gate.add_permits(1);
    until(|| agent_session(&store).as_deref() == Some("acp-modes-copy")).await;
    assert!(!import(&host, &provider, "carol", "acp-modes-copy").await);
    // The wait is over for other chats.
    until(|| host.dispatcher().lock().unnamed.is_empty()).await;
    assert!(import(&host, &provider, "carol", "hers").await);
}

/// Nor is one whose start failed after the agent had made it.
#[tokio::test]
async fn a_copy_that_failed_to_start_is_not_another_persons_to_take() {
    let (host, _, provider, alice, chat) = cuttable().await;
    forks_before_the_first(&host);
    provider.fail_next_start();
    alice.dispatch(&chat, 2, cut()).await;
    provider_saw(&provider, "fork modes of acp-modes, instructed false").await;
    let failed = || {
        let dispatcher = host.dispatcher();
        let core = dispatcher.lock();
        core.unnamed.iter().find_map(|one| one.until)
    };
    until(|| failed().is_some()).await;
    let at = failed().unwrap();
    let hour = jiff::SignedDuration::from_hours(1);
    // Whether Carol finds a chat last used then in the list, and can add it.
    let gets = async |id: &str, used| {
        *provider.1.stored.lock().unwrap() = vec![crate::provider::StoredChat {
            status: Default::default(),
            id: id.to_owned(),
            folder: "/tmp/work".into(),
            title: None,
            updated_at: Some(used),
            archived: false,
        }];
        let (carol, account) = (OwnerId::new("carol"), AccountId::new("machine-1"));
        let page = host.list_chats(&carol, ProviderKind::Claude, &account, None, 10);
        let listed = page.await.unwrap().chats.len();
        let ids = vec![id.to_owned()];
        let import = host.import_chats(&carol, ProviderKind::Claude, &account, ids);
        (listed, import.await.unwrap()[0].skipped)
    };
    let busy = Some(crate::host::Skipped::Busy);
    assert_eq!(gets("acp-modes-copy", at).await, (0, busy));
    // Its agent can still write to it as it stops.
    let soon = at + jiff::SignedDuration::from_secs(5);
    assert_eq!(gets("acp-modes-copy", soon).await, (0, busy));
    assert_eq!(gets("before", at - hour).await, (1, None));
    assert_eq!(gets("after", at + hour).await, (1, None));
}
