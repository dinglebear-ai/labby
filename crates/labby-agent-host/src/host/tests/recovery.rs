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
