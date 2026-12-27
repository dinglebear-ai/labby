//! A session's archive state reaches its agent however the agent stopped, and
//! what keeps an agent from being stopped at all.

use super::*;

fn archive(archived: bool) -> Value {
    json!({"type": "session/isArchivedChanged", "isArchived": archived})
}

fn quick() -> Limits {
    Limits {
        idle_timeout: Duration::ZERO,
        reap_interval: Duration::from_millis(20),
        ..Limits::default()
    }
}

fn count(provider: &Provider, call: &str) -> usize {
    provider.calls().iter().filter(|seen| *seen == call).count()
}

/// Wait for the provider to have seen `call` `times` times, and no more.
async fn saw_times(provider: &Provider, call: &str, times: usize) {
    for _ in 0..200 {
        if count(provider, call) >= times {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(count(provider, call), times, "{:?}", provider.calls());
}

async fn unwatch(client: &Client, uri: &str) {
    client
        .send(json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": uri}}))
        .await;
}

const ARCHIVED: &str = "archive acp-s1 true default";

#[tokio::test]
async fn an_agent_that_exits_is_told_of_the_archive_it_missed() {
    let (host, _, provider, _) = host(Limits::default());
    let (events, receiver) = mpsc::channel(4);
    drop(host.run_provider_events(receiver));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    alice.dispatch("ahp-session:/s1", 1, archive(true)).await;
    alice
        .wait(|m| action_of(m, "session/isArchivedChanged"))
        .await;
    assert_eq!(count(&provider, ARCHIVED), 0);
    events
        .send(ProviderEvent::Exited {
            session_id: SessionId::new("s1"),
            reason: "gone".into(),
        })
        .await
        .unwrap();
    saw_times(&provider, ARCHIVED, 1).await;
}

#[tokio::test]
async fn a_restarted_host_tells_the_agent_what_the_last_one_could_not() {
    let (first, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&first, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    alice.dispatch("ahp-session:/s1", 1, archive(true)).await;
    for _ in 0..200 {
        let kept = store.get_extras(&SessionId::new("s1")).await.unwrap();
        if kept.archived {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(count(&provider, ARCHIVED), 0, "it still runs");
    let restart = || {
        Host::new(
            Limits::default(),
            store.clone(),
            provider.clone(),
            Accounts,
            Recorder::default(),
        )
    };
    let second = restart();
    let mut again = Client::new(&second, "alice");
    again.initialize("c2").await;
    again
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    saw_times(&provider, ARCHIVED, 1).await;

    // Known by the agent now, so a third host has nothing to say; and one
    // unarchived stays so.
    again.dispatch("ahp-session:/s1", 1, archive(false)).await;
    saw_times(&provider, "archive acp-s1 false default", 1).await;
    let third = restart();
    let mut last = Client::new(&third, "alice");
    last.initialize("c3").await;
    let snapshot = last
        .call("subscribe", json!({"channel": "ahp-session:/s1"}))
        .await;
    let status = snapshot["result"]["snapshot"]["state"]["status"].as_u64();
    assert_eq!(status.map(|status| status & 64), Some(0), "{snapshot}");
    saw_times(&provider, ARCHIVED, 1).await;
    saw_times(&provider, "archive acp-s1 false default", 1).await;
}

#[tokio::test]
async fn a_refused_archive_is_tried_again_when_a_client_asks_again() {
    let (host, _, provider, _) = host(quick());
    let _reaper = host.run_reaper();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    provider.fail_next_resume("acp-s1");
    alice.dispatch("ahp-session:/s1", 1, archive(true)).await;
    alice
        .wait(|m| action_of(m, "session/isArchivedChanged"))
        .await;
    unwatch(&alice, "ahp-session:/s1").await;
    saw_times(&provider, ARCHIVED, 1).await;
    alice.dispatch("ahp-session:/s1", 2, archive(true)).await;
    saw_times(&provider, ARCHIVED, 2).await;
    // Done, so asking once more does nothing.
    alice.dispatch("ahp-session:/s1", 3, archive(true)).await;
    saw_times(&provider, ARCHIVED, 2).await;
}

#[tokio::test]
async fn an_archived_session_whose_agent_fails_to_start_goes_back_into_the_archive() {
    let (host, _, provider, _) = host(quick());
    let _reaper = host.run_reaper();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    alice.dispatch("ahp-session:/s1", 1, archive(true)).await;
    alice
        .wait(|m| action_of(m, "session/isArchivedChanged"))
        .await;
    unwatch(&alice, "ahp-session:/s1").await;
    saw_times(&provider, ARCHIVED, 1).await;
    // The start takes it out of the agent's archive before it fails.
    provider.fail_next_resume("acp-s1");
    alice.call("subscribe", json!({"channel": chat})).await;
    alice.dispatch(&chat, 2, turn("t1")).await;
    // The message took it out for good, unless a client archives it again.
    alice.dispatch("ahp-session:/s1", 3, archive(true)).await;
    alice.wait(|m| action_of(m, "chat/error")).await;
    saw_times(&provider, ARCHIVED, 2).await;
}

#[tokio::test]
async fn background_work_keeps_an_unwatched_agent_running() {
    let (host, _, provider, _) = host(quick());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let work = |action: Value| {
        host.dispatcher()
            .dispatch(&chat, serde_json::from_value(action).unwrap())
            .unwrap();
    };
    work(json!({"type": "chat/backgroundWorkSet", "work": {
        "kind": "subagent", "id": "sub-1", "label": "Slow", "startedAt": "2026-12-22T00:00:00Z",
    }}));
    unwatch(&alice, "ahp-session:/s1").await;
    // Answered after it, so nobody watches now.
    alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    let _reaper = host.run_reaper();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(count(&provider, "close s1"), 0);
    work(json!({"type": "chat/backgroundWorkRemoved", "id": "sub-1"}));
    saw_times(&provider, "close s1", 1).await;
}

#[tokio::test]
async fn another_owner_gets_no_completions() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c2").await;
    for channel in ["ahp-session:/s1", chat.as_str()] {
        let ask = json!({"channel": channel, "kind": "userMessage", "text": "/w", "offset": 2});
        let own = alice.call("completions", ask.clone()).await;
        assert!(own["result"]["items"].is_array(), "{own}");
        let others = bob.call("completions", ask).await;
        assert_eq!(others["error"]["code"], -32008, "{others}");
    }
}

#[tokio::test]
async fn a_change_of_mind_during_the_archive_call_still_reaches_the_agent() {
    let (host, _, provider, _) = host(quick());
    let _reaper = host.run_reaper();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/slow").await;
    unwatch(&alice, "ahp-session:/slow").await;
    saw_times(&provider, "close slow", 1).await;
    tokio::time::sleep(Duration::from_millis(350)).await;
    alice.dispatch("ahp-session:/slow", 1, archive(true)).await;
    for _ in 0..200 {
        if count(&provider, "archive acp-slow true default") == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    alice.dispatch("ahp-session:/slow", 2, archive(false)).await;
    saw_times(&provider, "archive acp-slow false default", 1).await;
}

#[tokio::test]
async fn an_idle_stop_archives_with_the_agent_that_still_runs() {
    let (host, _, provider, _) = host(quick());
    let _reaper = host.run_reaper();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/live").await;
    alice.dispatch("ahp-session:/live", 1, archive(true)).await;
    alice
        .wait(|m| action_of(m, "session/isArchivedChanged"))
        .await;
    unwatch(&alice, "ahp-session:/live").await;
    saw_times(&provider, "archived live live", 1).await;
    // It knows, so it is not started again to be told.
    assert_eq!(count(&provider, "archive acp-live true default"), 0);
}

/// Closing the agent would lose the request to go back.
#[tokio::test]
async fn a_session_on_its_way_back_keeps_its_agent() {
    let (host, _, provider, _) = host(quick());
    let _reaper = host.run_reaper();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let dispatcher = host.dispatcher();
    let cursor = json!({"cursorId": "c1", "capabilities": {"rewind": {}}});
    dispatcher.set_cuts("ahp-session:/s1", [(None, cursor)].into());
    let cut = json!({"type": "chat/truncated"});
    alice.call("subscribe", json!({"channel": chat})).await;
    alice.dispatch(&chat, 1, cut).await;
    unwatch(&alice, &chat).await;
    unwatch(&alice, "ahp-session:/s1").await;
    saw_times(&provider, "close s1", 0).await;
    dispatcher.rewind_over("ahp-session:/s1");
    saw_times(&provider, "close s1", 1).await;
}

/// AHP leaves it open. A chat that someone goes on with is no longer put away.
#[tokio::test]
async fn a_clients_message_takes_a_session_out_of_the_archive() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let dispatcher = host.dispatcher();
    let archived = || {
        dispatcher.lock().sessions["ahp-session:/s1"]
            .extras
            .archived
    };
    alice.dispatch("ahp-session:/s1", 1, archive(true)).await;
    alice
        .wait(|m| action_of(m, "session/isArchivedChanged"))
        .await;
    assert!(archived());
    alice.dispatch(&chat, 2, turn("t1")).await;
    alice
        .wait(|m| {
            action_of(m, "session/isArchivedChanged")
                && m["params"]["action"]["isArchived"] == false
        })
        .await;
    assert!(!archived());

    // Work that the agent starts by itself does not.
    alice.dispatch("ahp-session:/s1", 3, archive(true)).await;
    alice
        .wait(|m| m["params"]["origin"]["clientSeq"] == 3)
        .await;
    if let Some(open) = dispatcher.chat_state(&chat).unwrap().active_turn {
        let done = json!({"type": "chat/turnComplete", "turnId": open.id, "duration": 1});
        dispatcher
            .dispatch(&chat, serde_json::from_value(done).unwrap())
            .unwrap();
    }
    dispatcher
        .dispatch(&chat, serde_json::from_value(turn("own")).unwrap())
        .unwrap();
    assert!(archived());
}

/// The same through the default chat, which stands for its session.
#[tokio::test]
async fn archiving_the_default_chat_is_kept_and_told_to_the_agent() {
    let (host, store, provider, _) = host(quick());
    let _reaper = host.run_reaper();
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, "ahp-session:/s1").await;
    let archive = json!({"type": "chat/isArchivedChanged", "isArchived": true});
    alice.dispatch(&chat, 1, archive).await;
    unwatch(&alice, "ahp-session:/s1").await;
    saw_times(&provider, ARCHIVED, 1).await;
    let kept = store.get_extras(&SessionId::new("s1")).await.unwrap();
    assert!(kept.archived);
}
