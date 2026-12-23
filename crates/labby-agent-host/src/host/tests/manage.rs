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
    provider_saw(&provider, "title acp-slow Three default").await;
    // One at a time, so the agent cannot end up with an older one.
    let titles: Vec<String> = provider
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("title"))
        .collect();
    assert_eq!(titles.last().unwrap(), "title acp-slow Three default");
    assert!(titles.len() <= 3, "{titles:?}");
}
