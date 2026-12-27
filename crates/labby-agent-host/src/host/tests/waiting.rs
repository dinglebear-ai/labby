//! How many messages can wait in a chat.

use super::*;

const SESSION: &str = "ahp-session:/s1";

fn waits(id: &str, kind: &str, text: &str) -> Value {
    json!({"type": "chat/pendingMessageSet", "kind": kind, "id": id,
        "message": {"text": text, "origin": {"kind": "user"}}})
}

/// Why the host did not take the action, or null.
async fn act(client: &mut Client, chat: &str, seq: i64, action: Value) -> Value {
    client.dispatch(chat, seq, action).await;
    let echo = client
        .wait(|m| m["method"] == "action" && m["params"]["origin"]["clientSeq"] == seq)
        .await;
    echo["params"]["rejectionReason"].clone()
}

fn waiting(host: &TestHost, chat: &str) -> Vec<(String, usize)> {
    let state = host.dispatcher().chat_state(chat).unwrap();
    let queued = state.queued_messages.into_iter().flatten();
    queued.map(|m| (m.id, m.message.text.len())).collect()
}

/// A chat whose agent is at work, so that what is sent waits.
async fn busy() -> (TestHost, Store, Provider, Client, String) {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, SESSION).await;
    alice.call("subscribe", json!({"channel": chat})).await;
    let mut hold = turn("t1");
    hold["message"]["text"] = json!("hold");
    assert_eq!(act(&mut alice, &chat, 1, hold).await, Value::Null);
    (host, store, provider, alice, chat)
}

#[tokio::test]
async fn a_chat_takes_a_thousand_waiting_messages() {
    let (host, _, _, mut alice, chat) = busy().await;
    for n in 0..1000 {
        let kind = if n % 2 == 0 { "queued" } else { "steering" };
        let set = waits(&format!("q{n}"), kind, "x");
        assert_eq!(act(&mut alice, &chat, 10 + n, set).await, Value::Null);
    }
    for (seq, kind) in [(2000, "queued"), (2001, "steering")] {
        let reason = act(&mut alice, &chat, seq, waits("more", kind, "x")).await;
        let reason = reason.as_str().unwrap_or_default();
        assert!(reason.contains("the limit is 1000"), "{reason}");
    }
    assert_eq!(waiting(&host, &chat).len(), 1000);
    // One that waits can be changed, also into the other kind.
    let longer = waits("q0", "steering", "longer");
    assert_eq!(act(&mut alice, &chat, 2002, longer).await, Value::Null);
    let now = waiting(&host, &chat);
    assert_eq!((now.len(), &now[0]), (1000, &("q0".to_owned(), 6)));
    let gone = json!({"type": "chat/pendingMessageRemoved", "kind": "queued", "id": "q2"});
    assert_eq!(act(&mut alice, &chat, 2003, gone).await, Value::Null);
    let more = waits("more", "queued", "x");
    assert_eq!(act(&mut alice, &chat, 2004, more).await, Value::Null);
}

/// More than a chat takes now can have been written down by an earlier Labby.
#[tokio::test]
async fn a_restart_brings_back_more_messages_than_a_chat_takes() {
    let (host, store, provider, mut alice, chat) = busy().await;
    let set = waits("q", "queued", "x");
    assert_eq!(act(&mut alice, &chat, 2, set).await, Value::Null);
    let id = SessionId::new("s1");
    let kept = |extras: &SessionExtras| extras.waiting.pending.len() == 1;
    keeps_extras(&store, "s1", kept).await;
    drop((alice, host));
    let large = "x".repeat(5 << 20);
    {
        let mut extras = store.1.lock().unwrap();
        let pending = &mut extras.get_mut(&id).unwrap().waiting.pending;
        let one = pending.pop().unwrap();
        for n in 0..1002 {
            let mut one = one.clone();
            one.id = format!("q{n}");
            if n < 2 {
                one.message.text.clone_from(&large);
            }
            pending.push(one);
        }
    }
    let recorder = Recorder::default();
    let host = Host::new(Limits::default(), store, provider, Accounts, recorder);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c2").await;
    alice.call("subscribe", json!({"channel": SESSION})).await;
    alice.call("subscribe", json!({"channel": chat})).await;
    assert_eq!(waiting(&host, &chat).len(), 1002);
    let reason = act(&mut alice, &chat, 1, waits("more", "queued", "x")).await;
    assert!(reason.to_string().contains("the limit is"), "{reason}");
    assert_eq!(waiting(&host, &chat).len(), 1002);
    // One can be made shorter, though the rest is still too much. That lets
    // the first go out.
    let shorter = waits("q1", "queued", &large[1..1 << 20]);
    assert_eq!(act(&mut alice, &chat, 2, shorter).await, Value::Null);
    for _ in 0..1000 {
        if waiting(&host, &chat).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let state = host.dispatcher().chat_state(&chat).unwrap();
    let sent = state
        .turns
        .iter()
        .filter(|turn| turn.message.text != "hold");
    assert_eq!(sent.count(), 1002);
}
