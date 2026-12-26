//! What goes on by itself once the thing that failed works again.

use std::sync::atomic::Ordering;

use super::*;

const SESSION: &str = "ahp-session:/s1";

async fn ready(limits: Limits) -> (TestHost, Store, Provider, Client) {
    let (host, store, provider, _) = host(limits);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, SESSION).await;
    (host, store, provider, alice)
}

/// Wait up to ten seconds, which a second try after one second fits in.
async fn soon(done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(done(), "not in time");
}

/// Without a new change of the session, which can be days away.
#[tokio::test]
async fn what_a_full_disk_did_not_take_is_saved_later() {
    let (_host, store, _provider, alice) = ready(Limits::default()).await;
    store.2.store(true, Ordering::SeqCst);
    let title = json!({"type": "session/titleChanged", "title": "Mine"});
    alice.dispatch(SESSION, 1, title).await;
    let archive = json!({"type": "session/isArchivedChanged", "isArchived": true});
    alice.dispatch(SESSION, 2, archive).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let id = SessionId::new("s1");
    assert_eq!(store.0.lock().unwrap()[&id].title, None);
    store.2.store(false, Ordering::SeqCst);
    soon(|| store.0.lock().unwrap()[&id].title.as_deref() == Some("Mine")).await;
    let archived = || {
        store
            .1
            .lock()
            .unwrap()
            .get(&id)
            .is_some_and(|kept| kept.archived)
    };
    soon(archived).await;
}

/// It would be back after a restart.
#[tokio::test]
async fn a_removed_session_leaves_the_index_once_it_can_be_written() {
    let (_host, store, _provider, mut alice) = ready(Limits::default()).await;
    store.3.store(true, Ordering::SeqCst);
    alice
        .call("disposeSession", json!({"channel": SESSION}))
        .await;
    // Longer than a few quick tries take.
    tokio::time::sleep(Duration::from_secs(4)).await;
    store.3.store(false, Ordering::SeqCst);
    soon(|| store.0.lock().unwrap().is_empty()).await;
}

/// It would otherwise only see its connection end, and do the same again.
#[tokio::test]
async fn a_client_that_does_not_read_learns_why_it_was_dropped() {
    let log = crate::test_log::TestLog::start();
    let limits = Limits {
        outbound_queue: 8,
        ..Limits::default()
    };
    let (_host, _store, _provider, mut alice) = ready(limits).await;
    for seq in 1..=20 {
        let title = json!({"type": "session/titleChanged", "title": format!("T{seq}")});
        alice.dispatch(SESSION, seq, title).await;
    }
    while alice.conn.outbound.recv().await.is_some() {}
    let why = alice.conn.dropped.get().unwrap();
    assert_eq!(why, "this client fell too far behind; connect again");
    log.line(&["WARN", "dropping an AHP client", "client=\"c1\""]);
}

/// Its agent can hang, and the person has already given up on it.
#[tokio::test(start_paused = true)]
async fn a_session_removed_while_its_agent_starts_frees_the_slot() {
    let limits = Limits {
        max_running_sessions: 1,
        ..Limits::default()
    };
    let (host, store, provider, _) = host(limits);
    let mut alice = Client::new(&host, "alice");
    alice.patience = Duration::from_secs(60);
    alice.initialize("c1").await;
    let gate = provider.hold_starts();
    let params = |uri: &str| json!({"channel": uri, "provider": "claude", "workingDirectories": ["file:///tmp/work"]});
    alice.call("createSession", params(SESSION)).await;
    soon(|| {
        provider
            .calls()
            .iter()
            .any(|call| call.starts_with("start s1"))
    })
    .await;
    // Who waits for the agent hears that it may still have the session.
    let dispose = json!({"channel": SESSION, "_meta": {"acp": {"wait": true}}});
    let disposed = alice.call("disposeSession", dispose).await;
    let why = disposed["error"]["message"].as_str().unwrap();
    assert!(why.contains("over 30 seconds"), "{disposed}");
    soon(|| provider.calls().contains(&"close s1".to_owned())).await;
    // The start that hangs has no permit, so only the next one can take it.
    gate.add_permits(1);
    ready_session(&mut alice, "ahp-session:/s2").await;
    assert_eq!(store.0.lock().unwrap().len(), 1);
}

/// One that only takes a moment is closed as always.
#[tokio::test(start_paused = true)]
async fn a_session_removed_while_its_agent_starts_is_closed_once_it_has() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.patience = Duration::from_secs(60);
    alice.initialize("c1").await;
    let gate = provider.hold_starts();
    let params = json!({"channel": SESSION, "provider": "claude", "workingDirectories": ["file:///tmp/work"]});
    alice.call("createSession", params).await;
    soon(|| {
        provider
            .calls()
            .iter()
            .any(|call| call.starts_with("start s1"))
    })
    .await;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        gate.add_permits(1);
    });
    let began = tokio::time::Instant::now();
    let dispose = json!({"channel": SESSION, "_meta": {"acp": {"wait": true}}});
    let disposed = alice.call("disposeSession", dispose).await;
    assert!(disposed.get("error").is_none(), "{disposed}");
    assert!(began.elapsed() >= Duration::from_secs(20));
    assert!(provider.calls().contains(&"close s1".to_owned()));
    soon(|| store.0.lock().unwrap().is_empty()).await;
}

/// Whichever comes first, its agent's session or the time to give up: the agent
/// keeps no session, and the slot is free once, for one other.
#[tokio::test(start_paused = true)]
async fn a_start_that_ends_as_it_is_given_up_gives_its_slot_back_once() {
    for after in [0, 34_999, 35_000, 35_001] {
        let limits = Limits {
            max_running_sessions: 1,
            ..Limits::default()
        };
        let (host, store, provider, _) = host(limits);
        let mut alice = Client::new(&host, "alice");
        alice.patience = Duration::from_secs(60);
        alice.initialize("c1").await;
        let gate = provider.hold_starts();
        let params = |uri: &str| json!({"channel": uri, "provider": "claude", "workingDirectories": ["file:///tmp/work"]});
        alice.call("createSession", params(SESSION)).await;
        soon(|| {
            let calls = provider.calls();
            calls.iter().any(|call| call.starts_with("start s1"))
        })
        .await;
        let disposed = alice
            .call("disposeSession", json!({"channel": SESSION}))
            .await;
        assert!(disposed.get("error").is_none(), "{disposed}");
        tokio::time::sleep(Duration::from_millis(after)).await;
        gate.add_permits(5);
        soon(|| provider.calls().contains(&"close s1".to_owned())).await;
        soon(|| store.0.lock().unwrap().is_empty()).await;
        // Its id is free too, and what gave the first one up leaves this alone.
        ready_session(&mut alice, SESSION).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        let chat = alice.call("subscribe", json!({"channel": SESSION})).await;
        let state = &chat["result"]["snapshot"]["state"];
        assert_eq!(state["lifecycle"], "ready", "{after}");
        let second = "ahp-session:/s2";
        alice.call("createSession", params(second)).await;
        let chat = alice.call("subscribe", json!({"channel": second})).await;
        let state = &chat["result"]["snapshot"]["state"];
        let why = match state["lifecycle"].as_str() {
            Some("failed") => state.to_string(),
            _ => alice
                .wait(|m| action_of(m, "session/creationFailed"))
                .await
                .to_string(),
        };
        assert!(why.contains("1 agents are running, the limit"), "{why}");
    }
}

/// One that nobody removed has the whole time that its agent has to open it.
#[tokio::test(start_paused = true)]
async fn a_session_that_stays_may_take_longer_to_start() {
    let (host, _store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.patience = Duration::from_secs(300);
    alice.initialize("c1").await;
    let gate = provider.hold_starts();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(200)).await;
        gate.add_permits(1);
    });
    let began = tokio::time::Instant::now();
    ready_session(&mut alice, SESSION).await;
    assert!(began.elapsed() >= Duration::from_secs(200));
}
