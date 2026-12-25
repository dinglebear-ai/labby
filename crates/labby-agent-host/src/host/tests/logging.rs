//! What an operator finds in the log, and a client in an answer, when
//! something fails.

use std::sync::atomic::Ordering;

use super::*;
use crate::test_log::TestLog;

const SESSION: &str = "ahp-session:/s1";

/// Wait until one line of the log has all of `parts`.
async fn logged(log: &TestLog, parts: &[&str]) -> String {
    let has = |line: &str| parts.iter().all(|part| line.contains(part));
    for _ in 0..400 {
        if log.text().lines().any(has) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    log.line(parts)
}

/// Another Labby on the same index, as after a restart.
fn restarted(store: &Store, provider: &Provider) -> TestHost {
    let (store, provider) = (store.clone(), provider.clone());
    Host::new(
        Limits::default(),
        store,
        provider,
        Accounts,
        Recorder::default(),
    )
}

/// A client that is told of no sessions takes them for deleted.
#[tokio::test]
async fn an_index_that_cannot_be_read_is_not_an_empty_list() {
    let (first, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&first, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, SESSION).await;

    let log = TestLog::start();
    let host = restarted(&store, &provider);
    store.3.store(true, Ordering::SeqCst);
    let mut alice = Client::new(&host, "alice");
    let hello = alice.initialize("c2").await;
    assert!(hello.get("error").is_none(), "{hello}");
    for (method, params) in [
        ("listSessions", json!({"channel": "ahp-root://"})),
        ("subscribe", json!({"channel": SESSION})),
        ("disposeSession", json!({"channel": SESSION})),
    ] {
        let answer = alice.call(method, params).await;
        let why = answer["error"]["message"].as_str().unwrap_or_default();
        assert!(why.contains("disk I/O error"), "{method}: {answer}");
        assert!(why.contains("sessions"), "{method}: {answer}");
    }
    assert!(log.text().contains("disk I/O error"), "{}", log.text());

    // Neither may a client be told that sessions it has open are gone.
    let mut other = Client::new(&host, "alice");
    let answer = other
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": 0,
                "subscriptions": ["ahp-root://", SESSION]}),
        )
        .await;
    let why = answer["error"]["message"].as_str().unwrap_or_default();
    assert!(why.contains("disk I/O error"), "{answer}");

    // Without a new connection, once the disk works again.
    store.3.store(false, Ordering::SeqCst);
    let listed = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(
        listed["result"]["items"][0]["resource"], SESSION,
        "{listed}"
    );
}

/// What runs already goes on without the index.
#[tokio::test]
async fn a_running_session_is_reached_while_the_index_cannot_be_read() {
    let (host, store, _provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, SESSION).await;
    store.3.store(true, Ordering::SeqCst);
    let mut other = Client::new(&host, "alice");
    other.initialize("c2").await;
    let answer = other.call("subscribe", json!({"channel": SESSION})).await;
    assert_eq!(
        answer["result"]["snapshot"]["resource"], SESSION,
        "{answer}"
    );
}

#[tokio::test]
async fn an_agents_start_failure_exit_and_removal_are_in_the_log() {
    let log = TestLog::start();
    let (host, _store, provider, _) = host(Limits::default());
    let (events, receiver) = mpsc::channel(8);
    let _pump = host.run_provider_events(receiver);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, SESSION).await;
    logged(
        &log,
        &["INFO", "agent started", "session=s1", "provider=\"claude\""],
    )
    .await;

    let exited = ProviderEvent::Exited {
        session_id: SessionId::new("s1"),
        reason: "exit status: 137".into(),
    };
    events.send(exited).await.unwrap();
    let exit = [
        "WARN",
        "agent exited",
        "session=s1",
        "provider=\"claude\"",
        "137",
    ];
    logged(&log, &exit).await;

    provider.fail_next_start();
    alice.dispatch(&chat, 1, turn("t1")).await;
    let failed = [
        "WARN",
        "agent did not start",
        "session=s1",
        "provider=\"claude\"",
        "adapter refused",
    ];
    logged(&log, &failed).await;

    let removed = alice
        .call("disposeSession", json!({"channel": SESSION}))
        .await;
    assert!(removed.get("error").is_none(), "{removed}");
    logged(&log, &["INFO", "session removed", "session=s1"]).await;
}

/// A full disk and a damaged database need different repairs.
#[tokio::test]
async fn a_store_that_fails_is_logged_with_the_session_and_the_reason() {
    let log = TestLog::start();
    let (host, store, _provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, SESSION).await;

    store.2.store(true, Ordering::SeqCst);
    let title = json!({"type": "session/titleChanged", "title": "Mine"});
    alice.dispatch(SESSION, 1, title).await;
    let unsaved = ["WARN", "session index", "session=s1", "index unwritable"];
    logged(&log, &unsaved).await;

    store.3.store(true, Ordering::SeqCst);
    alice
        .call("disposeSession", json!({"channel": SESSION}))
        .await;
    let kept = ["WARN", "attempt=1", "session=s1", "disk I/O error"];
    logged(&log, &kept).await;
}
