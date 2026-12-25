//! What the index names, and what the next start brings, when a session goes on
//! in another one of its agent.

use super::*;

const SESSION: &str = "ahp-session:/s1";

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
    rows[&SessionId::new("s1")].provider_session_id.clone()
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
        provider_saw(&provider, "stored acp-s1 Mine").await;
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
                .any(|call| call == "stored acp-s1 Mine")
        };
        until(title).await;
        let calls = provider.calls()[before..].join("\n");
        assert!(calls.contains("start s1 /tmp/work None"), "{calls}");
    }
}

#[tokio::test]
async fn a_cut_the_index_does_not_take_is_undone() {
    let (_host, store, provider, alice, chat) = cuttable().await;
    store.2.store(true, std::sync::atomic::Ordering::SeqCst);
    alice.dispatch(&chat, 2, cut()).await;
    provider_saw(&provider, "close s1").await;
    store.2.store(false, std::sync::atomic::Ordering::SeqCst);
    alice.dispatch(&chat, 3, turn("t2")).await;
    let resumed = |call: &String| call.starts_with("start s1 /tmp/work Some(\"acp-s1\")");
    until(|| provider.calls().iter().any(resumed)).await;
    assert_eq!(agent_session(&store).as_deref(), Some("acp-s1"));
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
        provider_saw(&provider, "fork s1 of acp-s1, instructed false").await;
        if exits {
            let (session_id, reason) = (SessionId::new("s1"), "killed".into());
            let exited = ProviderEvent::Exited { session_id, reason };
            events.send(exited).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        gate.add_permits(1);
        let closes = || {
            provider
                .calls()
                .iter()
                .filter(|call| *call == "close s1")
                .count()
        };
        let named = if exits { "acp-s1" } else { "acp-s1-copy" };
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
        .send(json!({"jsonrpc": "2.0", "id": 99, "method": "disposeSession", "params": delete}))
        .await;
    provider_saw(&provider, "delete acp-s1").await;
    alice.dispatch(&chat, 2, cut()).await;
    let answer = alice.wait(|m| action_of(m, "chat/truncated")).await;
    assert!(answer["params"]["rejectionReason"].is_string(), "{answer}");
    gate.add_permits(1);
    provider_saw(&provider, "forget s1").await;
    assert!(!provider.calls().iter().any(|call| call.starts_with("fork")));
}
