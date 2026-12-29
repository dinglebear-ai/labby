//! Webhook triggers: who can make a run with one, that one event makes one
//! run, and that a conversation goes on in its own session.

use std::task::Poll;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit as _, Mac as _};

use super::*;
use crate::host::automations::{AutomationRecord, RunRecord};
use crate::host::state::{Conversation, Core};
use crate::host::{OpenedWebhook, Receipt, SignedWebhook, Webhooks as _};
use crate::store::TagSealer;

fn store() -> SqliteSessionStore {
    let store = SqliteSessionStore::memory().unwrap();
    store.with_sealer(Arc::new(TagSealer))
}

async fn hooks() -> Rig {
    rig_on(store(), Limits::default()).await
}

/// A webhook for messages of the user `me`, one conversation for each `chat`.
fn hooked(text: &str) -> Value {
    let mut definition = definition(text);
    definition["triggers"] = json!([{"kind": "event", "id": "w", "type": "webhook",
        "title": "Webhook", "events": [{"id": "received", "title": "Received"}],
        "config": {"signature": "standard", "only": {"/from": ["me"]},
            "conversation": ["/chat"], "eventId": "/id"}}]);
    definition
}

fn event(id: &str, chat: &str) -> Value {
    json!({"id": id, "chat": chat, "from": "me", "text": format!("event {id}")})
}

impl Rig {
    async fn open(&self, owner: &str) -> Result<OpenedWebhook> {
        self.host.open(&OwnerId::new(owner), A, "w").await
    }

    /// `event` as who has the key sends it.
    async fn deliver(&self, to: &OpenedWebhook, event: &Value) -> Receipt {
        let (at, body) = (Timestamp::now().as_second().to_string(), event.to_string());
        let key = to.key.expose().strip_prefix("whsec_").unwrap();
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&STANDARD.decode(key).unwrap()).unwrap();
        mac.update(format!("m.{at}.{body}").as_bytes());
        let signature = format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()));
        let signed = SignedWebhook {
            id: Some("m"),
            timestamp: Some(&at),
            signature: Some(&signature),
        };
        self.host
            .receive(&to.address, signed, body.as_bytes())
            .await
    }
}

fn runs(count: usize, status: &'static str) -> impl Fn(&Value) -> bool {
    move |entry| {
        let runs = entry["runs"].as_array().unwrap();
        runs.len() == count && runs[0]["lifecycle"]["status"] == status
    }
}

/// What was said in the first chat of a session.
async fn said(client: &mut Client, session: &Value) -> Vec<String> {
    let state = client.call("subscribe", json!({"channel": session})).await;
    let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
    let chat = client.call("subscribe", json!({"channel": chat})).await;
    let turns = &chat["result"]["snapshot"]["state"]["turns"];
    let turns = turns.as_array().unwrap().iter();
    turns
        .map(|turn| turn["message"]["text"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn an_event_makes_one_run_and_its_conversation_goes_on() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("Answer it.")).await;
    let to = rig.open("alice").await.unwrap();
    assert_eq!(rig.host.knows(&to.address).await, Ok(()));

    assert_eq!(rig.deliver(&to, &event("1", "x")).await, Receipt::Accepted);
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let first = entry["runs"][0].clone();
    assert_eq!(first["origin"]["triggerId"], "w");
    assert_eq!(
        first["origin"]["event"],
        json!({"type": "webhook", "id": "1"})
    );
    // Sent again, also at once and after its run is over.
    assert_eq!(rig.deliver(&to, &event("1", "x")).await, Receipt::Accepted);

    assert_eq!(rig.deliver(&to, &event("2", "x")).await, Receipt::Accepted);
    let entry = rig.entry("alice", runs(2, "completed")).await;
    assert_eq!(entry["runs"][0]["primarySession"], first["primarySession"]);
    let said = said(&mut alice, &first["primarySession"]).await;
    assert_eq!(said.len(), 2);
    assert!(said[0].starts_with("Answer it."));
    assert!(said[0].contains("event 1") && said[1].contains("event 2"));

    assert_eq!(rig.deliver(&to, &event("3", "y")).await, Receipt::Accepted);
    let entry = rig.entry("alice", runs(3, "completed")).await;
    assert_ne!(entry["runs"][0]["primarySession"], first["primarySession"]);
    assert_eq!(rig.starts(), 2);
}

#[tokio::test]
async fn events_of_a_conversation_go_one_at_a_time_in_order() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("hold")).await;
    let to = rig.open("alice").await.unwrap();
    for id in ["1", "2", "3"] {
        assert_eq!(rig.deliver(&to, &event(id, "x")).await, Receipt::Accepted);
    }
    for at in [2, 1, 0] {
        let entry = rig
            .entry("alice", |entry| {
                entry["runs"][at]["lifecycle"]["status"] == "running"
            })
            .await;
        for later in 0..at {
            assert_eq!(entry["runs"][later]["lifecycle"]["status"], "pending");
        }
        rig.host.tick_automations(Timestamp::now()).await;
        let made = entry["runs"][at]["resource"].as_str().unwrap().to_owned();
        alice.call("subscribe", json!({"channel": made})).await;
        let cancel = json!({"type": "automationRun/cancelRequested"});
        alice.dispatch(&made, 10 - at as i64, cancel).await;
        rig.entry("alice", |entry| {
            entry["runs"][at]["lifecycle"]["status"] == "cancelled"
        })
        .await;
        rig.host.tick_automations(Timestamp::now()).await;
    }
    let entry = rig.entry("alice", |_| true).await;
    let said = said(&mut alice, &entry["runs"][0]["primarySession"]).await;
    let order: Vec<bool> = (1..=3)
        .map(|id| said[id - 1].contains(&format!("event {id}")))
        .collect();
    assert_eq!(order, [true, true, true], "{said:?}");
    assert_eq!(rig.starts(), 1);
}

#[tokio::test]
async fn a_person_in_the_session_is_not_interrupted() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let session = entry["runs"][0]["primarySession"].clone();
    let state = alice.call("subscribe", json!({"channel": session})).await;
    let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
    let chat = chat.as_str().unwrap().to_owned();
    alice.call("subscribe", json!({"channel": chat})).await;
    let turn = json!({"type": "chat/turnStarted", "turnId": "mine", "startedAt": "2026-01-01T00:00:00Z",
        "message": {"text": "hold", "origin": {"kind": "user"}}});
    alice.dispatch(&chat, 2, turn).await;
    alice.wait(|m| action_of(m, "chat/turnStarted")).await;

    rig.deliver(&to, &event("2", "x")).await;
    rig.host.tick_automations(Timestamp::now()).await;
    rig.entry("alice", runs(2, "pending")).await;
    let stop = json!({"type": "chat/turnCancelled", "turnId": "mine", "duration": 1});
    alice.dispatch(&chat, 3, stop).await;
    alice.wait(|m| action_of(m, "chat/turnCancelled")).await;
    rig.host.tick_automations(Timestamp::now()).await;
    let entry = rig.entry("alice", runs(2, "completed")).await;
    assert_eq!(entry["runs"][0]["primarySession"], session);
}

#[tokio::test]
async fn a_restart_loses_no_event_and_no_conversation() {
    let limits = Limits {
        max_running_sessions: 1,
        ..Limits::default()
    };
    let rig = rig_on(store(), limits).await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let session = entry["runs"][0]["primarySession"].clone();
    // The only place is taken, so this one waits.
    rig.deliver(&to, &event("2", "y")).await;
    rig.entry("alice", runs(2, "pending")).await;

    let later = rig_over(rig.store.clone(), rig.sessions.clone(), Limits::default()).await;
    let entry = later.entry("alice", runs(2, "completed")).await;
    let mut alice = later.client("alice").await;
    let said = said(&mut alice, &entry["runs"][0]["primarySession"]).await;
    assert!(said[0].contains("event 2"), "{said:?}");
    assert_eq!(
        later.deliver(&to, &event("1", "x")).await,
        Receipt::Accepted
    );
    assert_eq!(
        later.deliver(&to, &event("3", "x")).await,
        Receipt::Accepted
    );
    let entry = later.entry("alice", runs(3, "completed")).await;
    assert_eq!(entry["runs"][0]["primarySession"], session);
}

#[tokio::test]
async fn a_conversation_put_away_starts_anew() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let first = entry["runs"][0]["primarySession"].clone();
    alice
        .call("disposeSession", json!({"channel": first}))
        .await;
    rig.deliver(&to, &event("2", "x")).await;
    let entry = rig.entry("alice", runs(2, "completed")).await;
    let second = entry["runs"][0]["primarySession"].clone();
    assert_ne!(second, first);
    alice.call("subscribe", json!({"channel": second})).await;
    let archive = json!({"type": "session/isArchivedChanged", "isArchived": true});
    alice.dispatch(second.as_str().unwrap(), 2, archive).await;
    alice
        .wait(|m| action_of(m, "session/isArchivedChanged"))
        .await;
    rig.deliver(&to, &event("3", "x")).await;
    let entry = rig.entry("alice", runs(3, "completed")).await;
    assert_ne!(entry["runs"][0]["primarySession"], second);
}

#[tokio::test]
async fn only_the_owner_opens_a_webhook_and_only_its_newest_key_counts() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    assert!(rig.open("alice").await.is_err());
    create(&mut alice, 1, A, hooked("go")).await;
    let not_found = rig.open("bob").await.unwrap_err();
    assert_eq!(not_found.kind(), "not_found");
    let other = rig.host.open(&OwnerId::new("alice"), A, "t").await;
    assert_eq!(other.unwrap_err().kind(), "not_found");
    let old = rig.open("alice").await.unwrap();
    let no = Admission::No("no administrator".into());
    rig.gate.0.lock().unwrap().insert("alice", no);
    assert_eq!(rig.open("alice").await.unwrap_err().kind(), "conflict");
    let sent = rig.deliver(&old, &event("0", "x")).await;
    assert_eq!(sent, Receipt::Unavailable);
    rig.gate.0.lock().unwrap().clear();

    let new = rig.open("alice").await.unwrap();
    assert_eq!(old.address, new.address);
    assert_eq!(rig.deliver(&old, &event("1", "x")).await, Receipt::Forged);
    assert_eq!(rig.deliver(&new, &event("1", "x")).await, Receipt::Accepted);
    let nowhere = OpenedWebhook {
        address: "nowhere".into(),
        key: new.key.clone(),
    };
    assert_eq!(rig.host.knows("nowhere").await, Err(Receipt::Unknown));
    assert_eq!(
        rig.deliver(&nowhere, &event("1", "x")).await,
        Receipt::Unknown
    );
    let mut stranger = event("2", "x");
    stranger["from"] = json!("you");
    assert_eq!(rig.deliver(&new, &stranger).await, Receipt::Ignored);

    let remove = json!({"type": "automation/removed", "resource": A});
    alice.dispatch(CATALOGUE, 2, remove).await;
    alice.wait(|m| action_of(m, "automation/removed")).await;
    assert_eq!(rig.host.knows(&new.address).await, Err(Receipt::Unknown));
    assert_eq!(rig.deliver(&new, &event("3", "x")).await, Receipt::Unknown);
    // Nor does one made anew under its name take the old sender's events.
    create(&mut alice, 3, A, hooked("go")).await;
    assert_eq!(rig.deliver(&new, &event("4", "x")).await, Receipt::Unknown);
}

#[tokio::test]
async fn events_stop_at_the_limits_of_their_automation() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    let mut few = hooked("go");
    few["triggers"][0]["config"]["mostPerHour"] = json!(2);
    create(&mut alice, 1, A, few.clone()).await;
    let to = rig.open("alice").await.unwrap();
    for id in ["1", "2"] {
        assert_eq!(rig.deliver(&to, &event(id, id)).await, Receipt::Accepted);
    }
    assert_eq!(rig.deliver(&to, &event("3", "3")).await, Receipt::Busy);
    // One that has its run is not told to come again.
    assert_eq!(rig.deliver(&to, &event("1", "1")).await, Receipt::Accepted);

    few["triggers"][0]["config"]["mostPerHour"] = json!(10);
    let changes = json!({"triggers": few["triggers"],
        "disableConditions": [{"kind": "afterRuns", "max": 1}]});
    update(&mut alice, 2, changes).await;
    assert_eq!(rig.deliver(&to, &event("4", "4")).await, Receipt::Accepted);
    assert_eq!(rig.deliver(&to, &event("5", "5")).await, Receipt::Ignored);
    let off = rig.entry("alice", |entry| entry["runCount"] == 1).await;
    assert_eq!(off["definition"]["enabled"], false);
}

#[tokio::test]
async fn an_event_that_could_not_be_stored_is_asked_for_again() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.store.refuse_runs(true).await;
    let refused = rig.deliver(&to, &event("1", "x")).await;
    assert_eq!(refused, Receipt::Unavailable);
    assert_eq!(rig.entries("alice").await[0]["runs"], json!([]));
    rig.store.refuse_runs(false).await;
    assert_eq!(rig.deliver(&to, &event("1", "x")).await, Receipt::Accepted);
    rig.entry("alice", runs(1, "completed")).await;
}

#[tokio::test]
async fn the_log_names_no_key_and_nothing_a_sender_wrote() {
    let log = Log::default();
    let writer = log.clone();
    let lines = tracing_subscriber::fmt().json();
    let _reading = tracing::subscriber::set_default(
        lines
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "chat-of-mine")).await;
    let mut stranger = event("2", "chat-of-mine");
    stranger["from"] = json!("you");
    rig.deliver(&to, &stranger).await;
    rig.entry("alice", runs(1, "completed")).await;
    assert_eq!(log.of("webhook.open").len(), 1);
    assert_eq!(log.of("webhook.receive")[0]["outcome"], "ignored");
    let all = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    for hidden in [to.key.expose(), &to.address, "chat-of-mine", "event 1"] {
        assert!(!all.contains(hidden), "{hidden}: {all}");
    }
}

#[tokio::test]
async fn a_client_can_list_and_check_the_trigger() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    let list = json!({"channel": "ahp-root://"});
    let answer = alice.call("listAutomationTriggerDefinitions", list).await;
    let item = &answer["result"]["items"][0];
    assert_eq!(item["type"], "webhook");
    assert_eq!(item["events"][0]["id"], "received");
    assert_eq!(
        item["configSchema"]["required"],
        json!(["signature", "only"])
    );
    for (seq, (at, value, why)) in [
        ("type", json!("mail"), "no trigger type"),
        ("events", json!([]), "one event"),
        ("config", json!({"signature": "standard"}), "`only`"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut bad = hooked("go");
        bad["triggers"][0][at] = value;
        let action =
            json!({"type": "automation/createRequested", "resource": A, "definition": bad});
        let seq = i64::try_from(seq).unwrap() + 1;
        alice.dispatch(CATALOGUE, seq, action).await;
        let refused = refusal(&mut alice, seq).await;
        assert!(refused.contains(why), "{refused}");
    }
}

#[tokio::test]
async fn sessions_of_a_webhook_only_read_unless_the_owner_says_otherwise() {
    let rig = hooks().await;
    let tokens = Arc::new(Tokens::default());
    rig.host.set_mcp_tokens(tokens.clone());
    let issued = || {
        let calls = tokens.calls.lock().unwrap();
        let issued = calls.iter().filter(|call| call.starts_with("issue"));
        issued.cloned().collect::<Vec<_>>()
    };
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("Answer it.")).await;
    let to = rig.open("alice").await.unwrap();
    assert_eq!(rig.deliver(&to, &event("1", "x")).await, Receipt::Accepted);
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let first = entry["runs"][0]["primarySession"].clone();
    assert!(issued()[0].ends_with(" to read"), "{:?}", issued());
    let calls = rig.provider.calls();
    assert!(
        calls.iter().any(|call| {
            call.starts_with("told ")
                && call.contains("mcp__labby__codemode_read")
                && call.contains("codemode.search")
        }),
        "{calls:?}"
    );

    // Nor does a client bring it tools.
    let me = alice.call("subscribe", json!({"channel": first})).await;
    assert!(me.get("error").is_none(), "{me}");
    let tools = json!([{"name": "look", "inputSchema": {"type": "object"}}]);
    let lends = json!({"type": "session/activeClientSet",
        "activeClient": {"clientId": "c1", "tools": tools.clone()}});
    alice.dispatch(first.as_str().unwrap(), 9, lends).await;
    let why = refusal(&mut alice, 9).await;
    assert!(why.contains("only reads"), "{why}");
    let copy = json!({"channel": "ahp-session:/lent", "provider": "claude",
        "activeClient": {"clientId": "c1", "tools": tools},
        "_meta": {"acp": {"fork": {"session": first}}}});
    let answer = alice.call("createSession", copy).await;
    let why = answer["error"]["message"].as_str().unwrap_or_default();
    assert!(why.contains("only reads"), "{answer}");

    // What it says holds for new events, which leave the session that reads.
    let mut triggers = hooked("Answer it.")["triggers"].clone();
    triggers[0]["config"]["readOnly"] = json!(false);
    update(&mut alice, 2, json!({"triggers": triggers})).await;
    assert_eq!(rig.deliver(&to, &event("2", "x")).await, Receipt::Accepted);
    let entry = rig.entry("alice", runs(2, "completed")).await;
    assert_ne!(entry["runs"][0]["primarySession"], first);
    assert!(!issued()[1].ends_with(" to read"), "{:?}", issued());

    // Nor does a chat write that tells what one that reads was told.
    let writes = entry["runs"][0]["primarySession"].clone();
    let state = alice.call("subscribe", json!({"channel": first})).await;
    let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
    let state = alice.call("subscribe", json!({"channel": chat})).await;
    let told = state["result"]["snapshot"]["state"]["turns"][0]["id"].clone();
    let copy = json!({"channel": first, "chat": "ahp-chat:/copy",
        "source": {"kind": "fork", "chat": chat, "turnId": told}});
    let answer = alice.call("createChat", copy).await;
    assert!(answer.get("error").is_none(), "{answer}");
    let to_other = json!({"channel": "ahp-chat:/copy",
        "destination": {"kind": "session", "session": writes}});
    let answer = alice.call("moveChat", to_other).await;
    assert_eq!(answer["result"]["session"], writes, "{answer}");
    alice
        .call("subscribe", json!({"channel": "ahp-chat:/copy"}))
        .await;
    alice.dispatch("ahp-chat:/copy", 3, turn("c1")).await;
    alice
        .wait(|m| action_of(m, "chat/turnComplete") && m["params"]["action"]["turnId"] == "c1")
        .await;
    let aside = json!({"channel": writes, "chat": "ahp-chat:/aside",
        "source": {"kind": "sideChat", "chat": "ahp-chat:/copy", "turnId": "c1"}});
    let answer = alice.call("createChat", aside).await;
    assert!(answer.get("error").is_none(), "{answer}");
    for _ in 0..200 {
        if issued().len() == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let issued = issued();
    assert_eq!(issued.len(), 4, "{issued:?}");
    assert!(
        issued[2..].iter().all(|call| call.ends_with(" to read")),
        "{issued:?}"
    );

    // Codex cannot be kept to reading.
    let codex = |read_only: bool| {
        let mut definition = hooked("Answer it.");
        definition["session"]["provider"] = json!("codex");
        definition["triggers"][0]["config"]["readOnly"] = json!(read_only);
        definition
    };
    let b = "ahp-automation:/b";
    let refused = json!({"type": "automation/createRequested",
        "resource": b, "definition": codex(true)});
    alice.dispatch(CATALOGUE, 4, refused).await;
    let why = refusal(&mut alice, 4).await;
    assert!(why.contains("cannot be kept to reading"), "{why}");
    create(&mut alice, 5, b, codex(false)).await;
    assert_eq!(rig.entries("alice").await.len(), 2);
}

/// The calls made once there are `count`, and none came right after.
async fn made(rig: &Rig, count: usize) -> Vec<(String, String, Value)> {
    for _ in 0..200 {
        if rig.gate.1.lock().unwrap().len() >= count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    rig.gate.1.lock().unwrap().clone()
}

/// The first chat of a session, which `client` then follows, and its open turn.
async fn turn_of(client: &mut Client, session: &Value) -> (String, Value) {
    let state = client.call("subscribe", json!({"channel": session})).await;
    let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
    let chat = chat.as_str().unwrap().to_owned();
    for _ in 0..200 {
        let state = client.call("subscribe", json!({"channel": chat})).await;
        let turn = &state["result"]["snapshot"]["state"]["activeTurn"]["id"];
        if turn.is_string() {
            return (chat, turn.clone());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    unreachable!("no turn began");
}

/// Neither an event nor an answer can choose the tool or whom it reaches.
#[tokio::test]
async fn labby_makes_the_calls_the_owner_wrote_once_for_each_event() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    let said = r#"{"$event": "/evil"} {"$answer": true} "chat": "D-evil""#;
    let mut definition = hooked(&format!("say {said}"));
    let calls = json!({
        "received": {"tool": "roam::reaction_add",
            "arguments": {"chat": {"$event": "/chat"}, "name": "eyes"}},
        "answered": {"tool": "roam::chat_post", "arguments": {"chat": "D-alice",
            "blocks": [{"text": {"$answer": true}, "about": {"$event": "/id"}}]}},
    });
    definition["triggers"][0]["config"]["calls"] = calls;
    create(&mut alice, 1, A, definition).await;
    let to = rig.open("alice").await.unwrap();
    let mut evil = event("1", "x");
    evil["calls"] = json!({"received": {"tool": "roam::chat_delete"}});
    evil["tool"] = json!("roam::chat_delete");
    evil["evil"] = json!("D-evil");
    assert_eq!(rig.deliver(&to, &evil).await, Receipt::Accepted);
    rig.entry("alice", runs(1, "completed")).await;
    // It failed, and is made once all the same, also when the event is sent again.
    assert_eq!(rig.deliver(&to, &evil).await, Receipt::Accepted);
    let (alice_, post) = ("alice".to_owned(), "roam::chat_post".to_owned());
    assert_eq!(
        made(&rig, 2).await,
        [
            (
                alice_.clone(),
                "roam::reaction_add".to_owned(),
                json!({"chat": "x", "name": "eyes"})
            ),
            (
                alice_,
                post,
                json!({"chat": "D-alice", "blocks": [{"text": said, "about": "1"}]})
            ),
        ]
    );

    // A field that is an object, or long, is no id.
    for chat in [
        json!({"$answer": true}),
        json!("x".repeat(201)),
        json!(null),
    ] {
        let mut event = event("2", "x");
        event["chat"] = chat;
        let receipt = rig.deliver(&to, &event).await;
        assert!(matches!(receipt, Receipt::Unreadable(_)), "{receipt:?}");
    }
    assert_eq!(made(&rig, 2).await.len(), 2);
}

/// What the owner changes holds for events that came before and still wait.
#[tokio::test]
async fn events_that_wait_follow_what_the_owner_changes() {
    let with = |at: &str, value: Value| {
        let mut triggers = hooked("say it")["triggers"].clone();
        triggers[0]["config"][at] = value;
        json!({"triggers": triggers})
    };
    let calls = json!({"answered": {"tool": "roam::chat_post",
        "arguments": {"to": "new", "text": {"$answer": true}}}});
    let limit = json!([{"kind": "afterRuns", "max": 1}]);
    for (changes, why) in [
        (json!({"enabled": false}), "turned off"),
        (json!({"triggers": definition("go")["triggers"]}), "removed"),
        (with("only", json!({"/from": ["you"]})), "`only`"),
        (with("calls", calls), ""),
        (with("readOnly", json!(true)), ""),
        // Its own limit is met by this very run.
        (json!({"disableConditions": limit}), ""),
    ] {
        let full = Limits {
            max_running_sessions: 0,
            ..Limits::default()
        };
        let rig = rig_on(store(), full).await;
        let mut alice = rig.client("alice").await;
        let mut definition = hooked("say it");
        definition["triggers"] = with("readOnly", json!(false))["triggers"].clone();
        let limited = changes.get("disableConditions").is_some();
        if limited {
            definition["disableConditions"] = limit.clone();
        }
        create(&mut alice, 1, A, definition).await;
        let to = rig.open("alice").await.unwrap();
        assert_eq!(rig.deliver(&to, &event("1", "x")).await, Receipt::Accepted);
        rig.entry("alice", runs(1, "pending")).await;
        if !limited {
            update(&mut alice, 2, changes.clone()).await;
        }
        let later = rig_over(rig.store.clone(), rig.sessions.clone(), Limits::default()).await;
        let status = if why.is_empty() {
            "completed"
        } else {
            "failed"
        };
        let entry = later.entry("alice", runs(1, status)).await;
        assert_eq!(later.starts(), usize::from(why.is_empty()), "{entry}");
        let error = &entry["runs"][0]["lifecycle"]["error"];
        if !why.is_empty() {
            assert_eq!(error["errorType"], "webhookChanged", "{entry}");
            let said = error["message"].as_str().unwrap();
            assert!(said.contains(why), "{said}");
        }
        let reads: Vec<bool> = {
            let sessions = later.sessions.0.lock().unwrap();
            sessions.values().map(|session| session.read_only).collect()
        };
        let limited_to_reading = changes["triggers"][0]["config"]["readOnly"] == true;
        // Without the setting it only reads too.
        let asked = changes["triggers"][0]["config"]["calls"].is_object();
        let expected = why.is_empty().then_some(limited_to_reading || asked);
        assert_eq!(reads, Vec::from_iter(expected), "{changes}");
        if asked {
            let call = json!({"to": "new", "text": "it"});
            let post = ("alice".to_owned(), "roam::chat_post".to_owned(), call);
            assert_eq!(made(&later, 1).await, [post]);
        }
    }
}

/// An answer goes out only when nobody else wrote to the agent, and the webhook
/// still says so.
#[tokio::test]
async fn an_answer_that_may_not_be_for_the_sender_is_not_sent() {
    let steer = json!({"type": "chat/pendingMessageSet", "kind": "steering", "id": "s",
        "message": {"text": "is it secret?", "origin": {"kind": "user"}}});
    for (what, sent) in [
        ("nothing", 1),
        ("steer", 0),
        ("steer early", 0),
        ("answer", 0),
        ("off", 0),
        ("calls", 0),
        ("rename", 1),
    ] {
        let rig = hooks().await;
        let mut alice = rig.client("alice").await;
        let mut definition = hooked("hold");
        let calls = json!({"answered": {"tool": "roam::chat_post",
            "arguments": {"text": {"$answer": true}}}});
        definition["triggers"][0]["config"]["calls"] = calls;
        create(&mut alice, 1, A, definition).await;
        let to = rig.open("alice").await.unwrap();
        let starts = rig.provider.hold_starts();
        rig.deliver(&to, &event("1", "x")).await;
        let entry = rig.entry("alice", runs(1, "running")).await;
        let session = entry["runs"][0]["primarySession"].clone();
        if what == "steer early" {
            let state = alice.call("subscribe", json!({"channel": session})).await;
            let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
            alice.call("subscribe", json!({"channel": chat})).await;
            alice
                .dispatch(chat.as_str().unwrap(), 2, steer.clone())
                .await;
            alice.wait(|m| action_of(m, "chat/pendingMessageSet")).await;
        }
        starts.add_permits(1);
        let (chat, turn) = turn_of(&mut alice, &session).await;
        match what {
            "steer" => {
                alice.dispatch(&chat, 2, steer.clone()).await;
                alice.wait(|m| action_of(m, "chat/pendingMessageSet")).await;
            }
            "answer" => {
                let asks = json!({"type": "chat/inputRequested",
                    "request": {"id": "q", "message": "Which?"}});
                let asks = serde_json::from_value(asks).unwrap();
                rig.host.dispatcher().dispatch(&chat, asks).unwrap();
                let answer = json!({"type": "chat/inputCompleted", "requestId": "q",
                    "response": "decline"});
                alice.dispatch(&chat, 2, answer).await;
                alice.wait(|m| action_of(m, "chat/inputCompleted")).await;
            }
            "off" => update(&mut alice, 2, json!({"enabled": false})).await,
            "calls" => {
                let triggers = hooked("hold")["triggers"].clone();
                update(&mut alice, 2, json!({"triggers": triggers})).await;
            }
            "rename" => update(&mut alice, 2, json!({"title": "Renamed"})).await,
            _ => {}
        }
        for action in [
            json!({"type": "chat/responsePart", "turnId": turn,
                "part": {"kind": "markdown", "id": "p", "content": "yes"}}),
            json!({"type": "chat/turnComplete", "turnId": turn, "duration": 1}),
        ] {
            let action = serde_json::from_value(action).unwrap();
            rig.host.dispatcher().dispatch(&chat, action).unwrap();
        }
        rig.entry("alice", runs(1, "completed")).await;
        assert_eq!(made(&rig, sent).await.len(), sent, "{what}");
    }
}

/// The run's message can come to wait behind a turn that a person just began.
#[tokio::test]
async fn a_turn_that_a_person_stops_lets_the_run_behind_it_go_on() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let session = entry["runs"][0]["primarySession"]
        .as_str()
        .unwrap()
        .to_owned();
    let state = alice.call("subscribe", json!({"channel": session})).await;
    let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
    let chat = chat.as_str().unwrap().to_owned();
    alice.call("subscribe", json!({"channel": chat})).await;
    let turn = json!({"type": "chat/turnStarted", "turnId": "mine", "startedAt": "2026-01-01T00:00:00Z",
        "message": {"text": "hold", "origin": {"kind": "user"}}});
    alice.dispatch(&chat, 2, turn).await;
    alice.wait(|m| action_of(m, "chat/turnStarted")).await;
    let message = json!({"text": "the event", "origin": {"kind": "automation"}});
    let message = serde_json::from_value(message).unwrap();
    let run = ended_run("w", Timestamp::now());
    rig.host
        .dispatcher()
        .lock()
        .continue_run_session(&run, &session, &message);
    let stop = json!({"type": "chat/turnCancelled", "turnId": "mine", "duration": 1});
    alice.dispatch(&chat, 3, stop).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    let said = said(&mut alice, &json!(session)).await;
    assert_eq!(said[1..], ["hold", "the event"]);
}

/// What a person queued and then held back by stopping a turn neither stops the
/// next event nor goes out with it.
#[tokio::test]
async fn an_event_goes_past_what_a_person_left_waiting() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    let mut definition = hooked("say it");
    let calls = json!({"answered": {"tool": "roam::chat_post",
        "arguments": {"text": {"$answer": true}}}});
    definition["triggers"][0]["config"]["calls"] = calls;
    create(&mut alice, 1, A, definition).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let session = entry["runs"][0]["primarySession"].clone();
    let state = alice.call("subscribe", json!({"channel": session})).await;
    let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
    let chat = chat.as_str().unwrap().to_owned();
    alice.call("subscribe", json!({"channel": chat})).await;
    let person = |text: &str| json!({"text": text, "origin": {"kind": "user"}});
    let turn = json!({"type": "chat/turnStarted", "turnId": "mine",
        "startedAt": "2026-01-01T00:00:00Z", "message": person("hold")});
    alice.dispatch(&chat, 2, turn).await;
    for (seq, id, kind) in [(3, "q1", "queued"), (4, "s1", "steering")] {
        let waits = json!({"type": "chat/pendingMessageSet", "kind": kind, "id": id,
            "message": person("later")});
        alice.dispatch(&chat, seq, waits).await;
    }
    let stop = json!({"type": "chat/turnCancelled", "turnId": "mine", "duration": 1});
    alice.dispatch(&chat, 5, stop).await;
    alice.wait(|m| action_of(m, "chat/turnCancelled")).await;

    rig.deliver(&to, &event("2", "x")).await;
    rig.entry("alice", runs(2, "completed")).await;
    let said = said(&mut alice, &session).await;
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(!said.iter().any(|text| text == "later"), "{said:?}");
    let state = alice.call("subscribe", json!({"channel": chat})).await;
    let left = &state["result"]["snapshot"]["state"]["queuedMessages"];
    assert_eq!(left.as_array().unwrap().len(), 2, "{state}");
    // The agent did not get that along with it, so its answer is for the sender.
    assert_eq!(made(&rig, 2).await.len(), 2);
}

/// What waits when Labby stops starts after it, and is not lost with it.
#[tokio::test]
async fn an_event_that_waits_does_not_start_while_labby_stops() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("hold")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    rig.entry("alice", runs(1, "running")).await;
    rig.deliver(&to, &event("2", "x")).await;
    drop(rig.host.dispatcher().end_sessions());
    let over = |entry: &Value| entry["runs"][1]["lifecycle"]["status"] == "failed";
    rig.entry("alice", over).await;
    for _ in 0..3 {
        rig.host.tick_automations(Timestamp::now()).await;
    }
    let entry = rig.entry("alice", over).await;
    assert_eq!(entry["runs"][0]["lifecycle"]["status"], "pending");
    assert_eq!(rig.starts(), 1);
}

/// While its session is being deleted, an event waits for the session after it.
#[tokio::test]
async fn an_event_does_not_join_a_session_that_is_going() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let session = entry["runs"][0]["primarySession"].as_str().unwrap();
    let deleting = |on| rig.host.dispatcher().lock().set_deleting(session, on);
    deleting(true);
    rig.deliver(&to, &event("2", "x")).await;
    rig.host.tick_automations(Timestamp::now()).await;
    rig.entry("alice", runs(2, "pending")).await;
    // The agent refused to delete it.
    deleting(false);
    rig.host.tick_automations(Timestamp::now()).await;
    let entry = rig.entry("alice", runs(2, "completed")).await;
    assert_eq!(entry["runs"][0]["primarySession"], session);

    // Nor when that begins while its owner is looked up: once as it comes, and
    // once as it starts.
    let lookups = Arc::new(tokio::sync::Semaphore::new(1));
    *rig.gate.2.lock().unwrap() = Some(lookups.clone());
    rig.deliver(&to, &event("3", "x")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    deleting(true);
    lookups.add_permits(100);
    rig.host.tick_automations(Timestamp::now()).await;
    rig.entry("alice", runs(3, "pending")).await;
    deleting(false);
    rig.host.tick_automations(Timestamp::now()).await;
    rig.entry("alice", runs(3, "completed")).await;
    let said = said(&mut alice, &json!(session)).await;
    assert_eq!(said.len(), 3, "{said:?}");
}

/// Labby can stop between the start of a run and that of its agent.
#[tokio::test]
async fn an_event_no_agent_was_asked_starts_again_after_a_restart() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("hold")).await;
    let to = rig.open("alice").await.unwrap();
    let starts = rig.provider.hold_starts();
    rig.deliver(&to, &event("1", "x")).await;
    rig.entry("alice", runs(1, "running")).await;
    let later = || rig_over(rig.store.clone(), rig.sessions.clone(), Limits::default());

    let second = later().await;
    let entry = second.entry("alice", runs(1, "running")).await;
    let mut client = second.client("alice").await;
    turn_of(&mut client, &entry["runs"][0]["primarySession"]).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    // That one was asked, and may have done something.
    let third = later().await;
    let entry = third.entry("alice", runs(1, "failed")).await;
    let error = &entry["runs"][0]["lifecycle"]["error"];
    assert_eq!(error["errorType"], "hostRestarted");
    assert_eq!(third.starts(), 0);
    drop(starts);
}

/// A turn can wait in Labby for what its agent does first.
#[tokio::test]
async fn an_event_whose_prompt_waits_starts_again_after_a_restart() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("wait")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "running")).await;
    turn_of(&mut alice, &entry["runs"][0]["primarySession"]).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let later = rig_over(rig.store.clone(), rig.sessions.clone(), Limits::default()).await;
    later.entry("alice", runs(1, "running")).await;
    assert_eq!(later.starts(), 1);
}

/// The turn of a conversation that goes on begins before its agent runs again.
#[tokio::test]
async fn an_event_waits_for_the_agent_of_its_conversation_also_over_a_restart() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let session = entry["runs"][0]["primarySession"].clone();
    let later = || rig_over(rig.store.clone(), rig.sessions.clone(), Limits::default());

    let second = later().await;
    let starts = second.provider.hold_starts();
    second.deliver(&to, &event("2", "x")).await;
    second.entry("alice", runs(2, "running")).await;
    let mut client = second.client("alice").await;
    turn_of(&mut client, &session).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let third = later().await;
    let entry = third.entry("alice", runs(2, "completed")).await;
    assert_eq!(entry["runs"][0]["primarySession"], session);
    let mut client = third.client("alice").await;
    let said = said(&mut client, &session).await;
    assert!(said.last().unwrap().contains("event 2"), "{said:?}");
    drop(starts);
}

/// A sender that hangs up at any moment leaves no event without its run.
#[tokio::test]
async fn a_sender_that_hangs_up_loses_nothing() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    let event = event("1", "x");
    {
        let mut sender = std::pin::pin!(rig.deliver(&to, &event));
        let gone = std::future::poll_fn(|cx| Poll::Ready(sender.as_mut().poll(cx))).await;
        assert!(gone.is_pending());
    }
    rig.entry("alice", runs(1, "completed")).await;
}

#[tokio::test]
async fn a_webhook_that_was_removed_does_not_come_back_with_its_key() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    update(&mut alice, 2, json!({"title": "Renamed"})).await;
    assert_eq!(rig.host.knows(&to.address).await, Ok(()));
    let schedule = definition("go")["triggers"].clone();
    update(&mut alice, 3, json!({"triggers": schedule})).await;
    let triggers = hooked("go")["triggers"].clone();
    update(&mut alice, 4, json!({"triggers": triggers})).await;
    assert_eq!(rig.host.knows(&to.address).await, Err(Receipt::Unknown));
    assert_eq!(rig.deliver(&to, &event("1", "x")).await, Receipt::Unknown);
}

/// A session whose stored settings are lost still changes nothing.
#[tokio::test]
async fn a_session_that_reads_never_comes_back_as_one_that_writes() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let session = entry["runs"][0]["primarySession"].clone();
    rig.sessions.1.lock().unwrap().clear();

    let later = rig_over(rig.store.clone(), rig.sessions.clone(), Limits::default()).await;
    let tokens = Arc::new(Tokens::default());
    later.host.set_mcp_tokens(tokens.clone());
    let mut alice = later.client("alice").await;
    alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    let state = alice.call("subscribe", json!({"channel": session})).await;
    let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
    let chat = chat.as_str().unwrap().to_owned();
    alice.call("subscribe", json!({"channel": chat})).await;
    let turn = json!({"type": "chat/turnStarted", "turnId": "mine", "startedAt": "2026-01-01T00:00:00Z",
        "message": {"text": "go", "origin": {"kind": "user"}}});
    alice.dispatch(&chat, 1, turn).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    let calls = tokens.calls.lock().unwrap().clone();
    let issued: Vec<_> = calls
        .iter()
        .filter(|call| call.starts_with("issue"))
        .collect();
    assert!(issued[0].ends_with(" to read"), "{calls:?}");
}

/// The chat stays with its agent, and what a stranger wrote with it.
#[tokio::test]
async fn a_closed_chat_that_only_read_is_not_continued_as_one_that_writes() {
    let rig = hooks().await;
    let tokens = Arc::new(Tokens::default());
    rig.host.set_mcp_tokens(tokens.clone());
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let first = entry["runs"][0]["primarySession"].clone();
    let agent = {
        let sessions = rig.sessions.0.lock().unwrap();
        let record = sessions.values().next().unwrap();
        record.provider_session_id.clone().unwrap()
    };
    let close = |channel: Value| json!({"channel": channel, "_meta": {"acp": {"wait": true}}});
    let closed = alice.call("disposeSession", close(first)).await;
    assert!(closed.get("error").is_none(), "{closed}");
    assert!(rig.sessions.0.lock().unwrap().is_empty());

    // Again and again, also after a restart.
    let later = rig_over(rig.store.clone(), rig.sessions.clone(), Limits::default()).await;
    later.host.set_mcp_tokens(tokens.clone());
    let issued = || {
        let calls = tokens.calls.lock().unwrap();
        let issued = calls.iter().filter(|call| call.starts_with("issue"));
        issued.cloned().collect::<Vec<_>>()
    };
    let mut bob = later.client("alice").await;
    for (n, client) in [(2, &mut alice), (3, &mut bob)] {
        let uri = format!("ahp-session:/on{n}");
        let resume = |id: &str| {
            json!({"channel": uri, "provider": "claude",
            "workingDirectories": ["file:///tmp/work"], "_meta": {"acp": {"sessionId": id}}})
        };
        // Nor does a client bring it tools as it is continued.
        let mut lent = resume(&agent);
        lent["activeClient"] = json!({"clientId": "c1",
            "tools": [{"name": "look", "inputSchema": {"type": "object"}}]});
        let refused = client.call("createSession", lent).await;
        let why = refused["error"]["message"].as_str().unwrap_or_default();
        assert!(why.contains("only reads"), "{refused}");
        let answer = client.call("createSession", resume(&agent)).await;
        assert!(answer.get("error").is_none(), "{answer}");
        for _ in 0..400 {
            if issued().len() == n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let issued = issued();
        assert_eq!(issued.len(), n, "{issued:?}");
        assert!(issued[n - 1].ends_with(" to read"), "{issued:?}");
        let closed = client.call("disposeSession", close(json!(uri))).await;
        assert!(closed.get("error").is_none(), "{closed}");
    }
    // Another chat writes as before.
    let own = json!({"channel": "ahp-session:/own", "provider": "claude",
        "workingDirectories": ["file:///tmp/work"], "_meta": {"acp": {"sessionId": "other"}}});
    bob.call("createSession", own).await;
    for _ in 0..400 {
        if issued().len() == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!issued()[3].ends_with(" to read"), "{:?}", issued());
}

/// Else every later event would fail as the first one did.
#[tokio::test]
async fn a_conversation_whose_agent_cannot_come_back_starts_anew() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let first = entry["runs"][0]["primarySession"].clone();
    let id = first
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned();
    let agent = rig.sessions.0.lock().unwrap()[&SessionId::new(id)].clone();

    let later = rig_over(rig.store.clone(), rig.sessions.clone(), Limits::default()).await;
    later
        .provider
        .fail_next_resume(&agent.provider_session_id.unwrap());
    later.deliver(&to, &event("2", "x")).await;
    later.entry("alice", runs(2, "failed")).await;
    later.deliver(&to, &event("3", "x")).await;
    let entry = later.entry("alice", runs(3, "completed")).await;
    assert_ne!(entry["runs"][0]["primarySession"], first);
}

/// Its session can be there though Labby cannot read that now.
#[tokio::test]
async fn an_event_waits_while_the_sessions_cannot_be_read() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let to = rig.open("alice").await.unwrap();
    rig.deliver(&to, &event("1", "x")).await;
    let entry = rig.entry("alice", runs(1, "completed")).await;
    let session = entry["runs"][0]["primarySession"].clone();

    let unreadable = |on| {
        rig.sessions
            .3
            .store(on, std::sync::atomic::Ordering::SeqCst)
    };
    unreadable(true);
    let later = rig_over(rig.store.clone(), rig.sessions.clone(), Limits::default()).await;
    later.deliver(&to, &event("2", "x")).await;
    later.host.tick_automations(Timestamp::now()).await;
    later.entry("alice", runs(2, "pending")).await;
    assert_eq!(later.starts(), 0);
    unreadable(false);
    later.host.tick_automations(Timestamp::now()).await;
    let entry = later.entry("alice", runs(2, "completed")).await;
    assert_eq!(entry["runs"][0]["primarySession"], session);
}

/// An event was judged by what no longer holds, so its sender tries again.
#[tokio::test]
async fn an_event_that_crosses_a_change_of_its_webhook_is_asked_for_again() {
    let rig = hooks().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, hooked("go")).await;
    let old = rig.open("alice").await.unwrap();
    // The change has its turn, and waits in the look-up of its owner.
    let hold = || {
        let lookups = Arc::new(tokio::sync::Semaphore::new(0));
        *rig.gate.2.lock().unwrap() = Some(lookups.clone());
        lookups
    };
    let release = async |lookups: Arc<tokio::sync::Semaphore>| {
        tokio::time::sleep(Duration::from_millis(50)).await;
        lookups.add_permits(100);
    };

    let lookups = hold();
    let first = event("1", "x");
    let (new, sent, ()) = tokio::join!(
        rig.open("alice"),
        rig.deliver(&old, &first),
        release(lookups)
    );
    assert_eq!(sent, Receipt::Unavailable);
    let new = new.unwrap();

    let lookups = hold();
    let mut triggers = hooked("go")["triggers"].clone();
    triggers[0]["config"]["only"] = json!({"/from": ["you"]});
    let change = json!({"type": "automation/updateRequested", "resource": A,
        "changes": {"triggers": triggers}});
    alice.dispatch(CATALOGUE, 2, change).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (sent, ()) = tokio::join!(rig.deliver(&new, &first), release(lookups));
    assert_eq!(sent, Receipt::Unavailable);
    assert_eq!(rig.deliver(&new, &first).await, Receipt::Ignored);
    assert_eq!(rig.entries("alice").await[0]["runs"], json!([]));
}

/// A sender that is told its address is unknown may never try again.
#[tokio::test]
async fn a_key_that_cannot_be_read_does_not_make_its_webhook_unknown() {
    // This store has nothing to open keys with.
    let rig = rig().await;
    assert_eq!(rig.host.knows("any").await, Err(Receipt::Unavailable));
}

/// A run can end while its message still waits behind a person's turn, which
/// goes on.
#[tokio::test]
async fn a_run_that_ends_before_its_turn_leaves_the_turn_of_a_person() {
    for taken_back in [false, true] {
        let rig = hooks().await;
        let mut alice = rig.client("alice").await;
        create(&mut alice, 1, A, hooked("go")).await;
        let to = rig.open("alice").await.unwrap();
        rig.deliver(&to, &event("1", "x")).await;
        let entry = rig.entry("alice", runs(1, "completed")).await;
        let session = entry["runs"][0]["primarySession"].as_str().unwrap();
        let state = alice.call("subscribe", json!({"channel": session})).await;
        let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
        let chat = chat.as_str().unwrap().to_owned();
        alice.call("subscribe", json!({"channel": chat})).await;
        let turn = json!({"type": "chat/turnStarted", "turnId": "mine", "startedAt": "2026-01-01T00:00:00Z",
            "message": {"text": "hold", "origin": {"kind": "user"}}});
        alice.dispatch(&chat, 2, turn).await;
        alice.wait(|m| action_of(m, "chat/turnStarted")).await;

        let now = Timestamp::now();
        let mut run = ended_run("w", now);
        run.state.sessions = vec![session.to_owned()];
        run.state.lifecycle = serde_json::from_value(
            json!({"status": "running", "createdAt": now, "startedAt": now}),
        )
        .unwrap();
        let message = json!({"text": "the event", "origin": {"kind": "automation"}});
        let message = serde_json::from_value(message).unwrap();
        {
            let dispatcher = rig.host.dispatcher();
            let mut core = dispatcher.lock();
            core.add_run(run.clone(), None);
            core.continue_run_session(&run, session, &message);
        }
        let state = alice.call("subscribe", json!({"channel": chat})).await;
        let queued = &state["result"]["snapshot"]["state"]["queuedMessages"][0]["id"];
        assert!(queued.is_string(), "{state}");
        if taken_back {
            let gone = json!({"type": "chat/pendingMessageRemoved", "kind": "queued",
                "id": queued});
            alice.dispatch(&chat, 3, gone).await;
        } else {
            let made = &run.state.resource;
            alice.call("subscribe", json!({"channel": made})).await;
            let cancel = json!({"type": "automationRun/cancelRequested"});
            alice.dispatch(made, 3, cancel).await;
        }
        rig.entry("alice", runs(2, "cancelled")).await;
        let state = alice.call("subscribe", json!({"channel": chat})).await;
        let state = &state["result"]["snapshot"]["state"];
        assert_eq!(state["activeTurn"]["id"], "mine", "{state}");
        assert!(state["queuedMessages"][0].is_null(), "{state}");
    }
}

/// Also when the one before it waits for something else, as for room.
#[test]
fn an_event_does_not_overtake_the_one_before_it() {
    let (owner, now) = (OwnerId::new("alice"), Timestamp::now());
    let definition = serde_json::from_value(hooked("go")).unwrap();
    let record = AutomationRecord::create(owner, A.to_owned(), definition, now).unwrap();
    let mut core = Core::new(Limits::default(), Vec::new());
    core.start_automations(vec![record], Vec::new(), mpsc::unbounded_channel().0);
    let [first, second, other] = ["x", "x", "y"].map(|conversation| {
        let mut run = ended_run("w", now);
        run.state.lifecycle =
            serde_json::from_value(json!({"status": "pending", "createdAt": now})).unwrap();
        let event = json!({"id": "1", "conversation": conversation, "read_only": true,
            "body": {}});
        run.event = Some(Arc::new(serde_json::from_value(event).unwrap()));
        core.add_run(run.clone(), None);
        run
    });
    assert_eq!(core.conversation_of(&first, "x"), Conversation::New);
    assert_eq!(core.conversation_of(&second, "x"), Conversation::Busy);
    assert_eq!(core.conversation_of(&other, "y"), Conversation::New);
}

fn ended_run(trigger: &str, at: Timestamp) -> RunRecord {
    let origin = json!({"kind": "trigger", "triggerId": trigger});
    RunRecord {
        owner: OwnerId::new("alice"),
        request_id: None,
        state: serde_json::from_value(json!({
            "resource": crate::host::dispatchable::new_run_uri(), "automation": A,
            "origin": origin, "sessions": [],
            "lifecycle": {"status": "cancelled", "createdAt": at, "completedAt": at},
        }))
        .unwrap(),
        event: None,
        answered: None,
    }
}

/// The hour's runs are counted in the history, which other triggers fill too.
#[test]
fn runs_that_were_forgotten_count_as_made() {
    let (owner, now) = (OwnerId::new("alice"), Timestamp::now());
    let definition = serde_json::from_value(hooked("go")).unwrap();
    let record = AutomationRecord::create(owner.clone(), A.to_owned(), definition, now).unwrap();
    let mut core = Core::new(Limits::default(), Vec::new());
    core.start_automations(vec![record], Vec::new(), mpsc::unbounded_channel().0);
    for made in 0..100 {
        assert_eq!(core.event_runs(&owner, A, "w", now), (0, 0), "{made}");
        core.add_run(ended_run("other", now), None);
    }
    assert_eq!(core.event_runs(&owner, A, "w", now), (100, 0));
}
