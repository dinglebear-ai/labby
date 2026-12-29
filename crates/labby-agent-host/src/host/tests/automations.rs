//! Automations over the protocol: who sees them, that one occurrence or one
//! request makes one run, and that a run always ends.

use jiff::Timestamp;

use super::*;
use crate::host::{Admission, OwnerGate};
use crate::store::SqliteSessionStore;

mod webhooks;

const CATALOGUE: &str = "ahp-automations://";
const A: &str = "ahp-automation:/a";

/// Answers `Yes`, but for the owners named here.
#[derive(Default, Clone)]
pub(super) struct Gate(
    pub(super) Arc<Mutex<HashMap<&'static str, Admission>>>,
    /// The tools it called: whose, which and with what.
    Arc<Mutex<Vec<(String, String, Value)>>>,
    /// Each answer takes one of these, once there are any.
    Arc<Mutex<Option<Arc<tokio::sync::Semaphore>>>>,
);

impl OwnerGate for Gate {
    fn admits<'a>(
        &'a self,
        owner: &'a OwnerId,
    ) -> std::pin::Pin<Box<dyn Future<Output = Admission> + Send + 'a>> {
        let answer = self.0.lock().unwrap().get(owner.as_str()).cloned();
        Box::pin(async {
            let held = self.2.lock().unwrap().clone();
            if let Some(held) = held {
                held.acquire().await.unwrap().forget();
            }
            answer.unwrap_or(Admission::Yes)
        })
    }

    fn call<'a>(
        &'a self,
        owner: &'a OwnerId,
        tool: &'a str,
        arguments: serde_json::Map<String, Value>,
    ) -> std::pin::Pin<Box<dyn Future<Output = std::result::Result<(), String>> + Send + 'a>> {
        let call = (owner.to_string(), tool.to_owned(), Value::Object(arguments));
        self.1.lock().unwrap().push(call);
        Box::pin(async { Err("it is a test".to_owned()) })
    }
}

struct Rig {
    host: TestHost,
    provider: Provider,
    gate: Gate,
    store: SqliteSessionStore,
    sessions: Store,
}

async fn rig_on(store: SqliteSessionStore, limits: Limits) -> Rig {
    rig_over(store, Store::default(), limits).await
}

/// On a session index that may hold sessions already.
async fn rig_over(store: SqliteSessionStore, sessions: Store, limits: Limits) -> Rig {
    let provider = Provider::default();
    let (index, agents) = (sessions.clone(), provider.clone());
    let host = Host::new(limits, index, agents, Accounts, Recorder::default());
    let gate = Gate::default();
    host.start_automations(store.clone(), Arc::new(gate.clone()))
        .await
        .unwrap();
    Rig {
        host,
        provider,
        gate,
        store,
        sessions,
    }
}

async fn rig() -> Rig {
    rig_on(SqliteSessionStore::memory().unwrap(), Limits::default()).await
}

impl Rig {
    async fn client(&self, owner: &str) -> Client {
        let mut client = Client::new(&self.host, owner);
        client.initialize("c1").await;
        client
            .call("subscribe", json!({"channel": CATALOGUE}))
            .await;
        client
    }

    async fn entries(&self, owner: &str) -> Vec<Value> {
        let mut client = Client::new(&self.host, owner);
        client.initialize("reader").await;
        let answer = client
            .call("subscribe", json!({"channel": CATALOGUE}))
            .await;
        let entries = &answer["result"]["snapshot"]["state"]["entries"];
        entries.as_array().unwrap().clone()
    }

    /// The only automation of `owner`, once `done` holds of it.
    async fn entry(&self, owner: &str, done: impl Fn(&Value) -> bool) -> Value {
        let mut tries = 0;
        loop {
            let entries = self.entries(owner).await;
            if let [entry] = &entries[..]
                && done(entry)
            {
                return entry.clone();
            }
            tries += 1;
            assert!(tries < 200, "never came: {entries:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn starts(&self) -> usize {
        let calls = self.provider.calls();
        calls
            .iter()
            .filter(|call| call.starts_with("start "))
            .count()
    }
}

/// Once every four years, so no test meets a real occurrence.
fn definition(text: &str) -> Value {
    json!({
        "title": "Leap day",
        "message": {"text": text, "origin": {"kind": "automation"}},
        "session": {"provider": "claude", "workingDirectories": ["file:///tmp/work"]},
        "enabled": true,
        "triggers": [{"kind": "schedule", "id": "t",
            "schedule": {"expression": "0 0 29 2 *", "timeZone": "UTC"}}],
    })
}

async fn create(client: &mut Client, seq: i64, resource: &str, definition: Value) {
    let action = json!({"type": "automation/createRequested",
        "resource": resource, "definition": definition});
    client.dispatch(CATALOGUE, seq, action).await;
    client
        .wait(|m| {
            action_of(m, "automation/set")
                && m["params"]["action"]["automation"]["resource"] == resource
        })
        .await;
}

async fn update(client: &mut Client, seq: i64, changes: Value) {
    let action = json!({"type": "automation/updateRequested", "resource": A, "changes": changes});
    client.dispatch(CATALOGUE, seq, action).await;
    client
        .wait(|m| m["params"]["origin"]["clientSeq"] == seq)
        .await;
}

async fn run(client: &mut Client, request: &str) -> Value {
    let params = json!({"channel": CATALOGUE, "automation": A, "requestId": request});
    client.call("runAutomation", params).await
}

/// The reason the client's action `seq` was refused.
async fn refusal(client: &mut Client, seq: i64) -> String {
    let answer = client
        .wait(|m| m["params"]["origin"]["clientSeq"] == seq)
        .await;
    let reason = answer["params"]["rejectionReason"].as_str();
    assert!(reason.is_some(), "accepted: {answer}");
    reason.unwrap().to_owned()
}

fn next_of(entry: &Value) -> Timestamp {
    entry["nextRunAt"].as_str().unwrap().parse().unwrap()
}

fn last_is(kind: &'static str) -> impl Fn(&Value) -> bool {
    move |entry| entry["runs"][0]["lifecycle"]["status"] == kind
}

#[tokio::test]
async fn an_owner_sees_and_runs_only_its_own() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    let mut bob = rig.client("bob").await;
    create(&mut alice, 1, A, definition("go")).await;
    assert_eq!(rig.entries("bob").await, Vec::<Value>::new());
    assert_eq!(run(&mut bob, "r").await["error"]["code"], -32008);
    let fetch = json!({"channel": CATALOGUE, "automation": A});
    let answer = bob.call("fetchAutomationRuns", fetch).await;
    assert_eq!(answer["error"]["code"], -32008);
    // Neither does the same URI say that it is taken.
    create(&mut bob, 1, A, definition("bob's")).await;
    let remove = json!({"type": "automation/removed", "resource": A});
    bob.dispatch(CATALOGUE, 2, remove).await;
    bob.wait(|m| action_of(m, "automation/removed")).await;
    let kept = rig.entry("alice", |_| true).await;
    assert_eq!(kept["definition"]["message"]["text"], "go");
    // Nor does the same request id give the other's run.
    let theirs = run(&mut alice, "same").await["result"]["resource"].clone();
    rig.entry("alice", last_is("completed")).await;
    create(&mut bob, 4, A, definition("bob's")).await;
    let own = run(&mut bob, "same").await["result"]["resource"].clone();
    assert!(own.is_string());
    assert_ne!(own, theirs);
    rig.entry("bob", last_is("completed")).await;

    let hold = json!({"message": {"text": "hold", "origin": {"kind": "automation"}}});
    update(&mut alice, 2, hold).await;
    let made = run(&mut alice, "r").await["result"]["resource"].clone();
    rig.entry("alice", last_is("running")).await;
    let answer = bob.call("subscribe", json!({"channel": made})).await;
    assert!(answer.get("error").is_some(), "{answer}");
    let cancel = json!({"type": "automationRun/cancelRequested"});
    bob.dispatch(made.as_str().unwrap(), 5, cancel).await;
    bob.call("ping", json!({"channel": "ahp-root://"})).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    rig.entry("alice", last_is("running")).await;
    let leaked = |m: &Value| {
        let text = m.to_string();
        text.contains("\"hold\"")
            || text.contains("\"go\"")
            || text.contains("Leap day") && !text.contains("bob's")
    };
    assert!(!bob.seen.iter().any(leaked), "{:#?}", bob.seen);
}

#[tokio::test]
async fn a_scheduled_run_starts_once_and_ends_with_its_turn() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("go")).await;
    let entry = rig.entry("alice", |_| true).await;
    let at = next_of(&entry);
    let now = at + jiff::SignedDuration::from_millis(200);
    // Two looks at once, as after a clock change.
    tokio::join!(
        rig.host.tick_automations(now),
        rig.host.tick_automations(now)
    );
    let entry = rig.entry("alice", last_is("completed")).await;
    rig.host.tick_automations(now).await;
    assert_eq!(rig.starts(), 1);
    let runs = entry["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["origin"]["kind"], "trigger");
    assert_eq!(runs[0]["origin"]["triggerId"], "t");
    assert_eq!(runs[0]["origin"]["scheduledFor"], at.to_string());
    assert_eq!(runs[0]["sessionCount"], 1);
    assert!(next_of(&entry) > at);

    // The session says what it was made for, and its chat has the message.
    let session = runs[0]["primarySession"].clone();
    let state = alice.call("subscribe", json!({"channel": session})).await;
    let state = &state["result"]["snapshot"]["state"];
    assert_eq!(state["origin"]["kind"], "automation");
    assert_eq!(state["origin"]["automation"], A);
    assert_eq!(state["origin"]["run"], runs[0]["resource"]);
    let chat = alice
        .call("subscribe", json!({"channel": state["defaultChat"]}))
        .await;
    let turn = &chat["result"]["snapshot"]["state"]["turns"][0];
    assert_eq!(turn["message"]["origin"]["kind"], "automation");
    let listed = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(listed["result"]["items"][0]["origin"]["kind"], "automation");
}

#[tokio::test]
async fn a_request_sent_again_gets_the_same_run() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    let mut off = definition("go");
    off["enabled"] = json!(false);
    create(&mut alice, 1, A, off).await;
    let first = run(&mut alice, "r1").await;
    let again = run(&mut alice, "r1").await;
    assert_eq!(first["result"], again["result"]);
    assert_eq!(
        rig.entry("alice", last_is("completed")).await["runs"][0]["origin"]["kind"],
        "manual"
    );
    // Also by a Labby that was started since.
    let later = rig_on(rig.store.clone(), Limits::default()).await;
    let mut alice = later.client("alice").await;
    assert_eq!(run(&mut alice, "r1").await["result"], first["result"]);
    assert_eq!(later.starts(), 0);
    let other = run(&mut alice, "r2").await;
    assert_ne!(other["result"], first["result"]);
    assert_eq!(run(&mut alice, "").await["error"]["code"], -32602);
}

#[tokio::test]
async fn a_restart_fails_what_ran_and_starts_only_what_waited() {
    let limits = Limits {
        max_running_sessions: 2,
        ..Limits::default()
    };
    let rig = rig_on(SqliteSessionStore::memory().unwrap(), limits).await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("hold")).await;
    let at = next_of(&rig.entry("alice", |_| true).await);
    rig.host.tick_automations(at).await;
    rig.entry("alice", last_is("running")).await;
    // A person's session has the other place, so this run waits.
    ready_session(&mut alice, "ahp-session:/s1").await;
    run(&mut alice, "r1").await;
    rig.entry("alice", last_is("pending")).await;
    assert_eq!(rig.starts(), 2);

    let later = rig_on(rig.store.clone(), Limits::default()).await;
    let entry = later.entry("alice", last_is("running")).await;
    let old = &entry["runs"][1]["lifecycle"];
    assert_eq!(old["status"], "failed");
    assert_eq!(old["error"]["errorType"], "hostRestarted");
    later.host.tick_automations(at).await;
    assert_eq!(later.starts(), 1);
}

#[tokio::test]
async fn a_second_occurrence_waits_for_the_first_run() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("hold")).await;
    let first = next_of(&rig.entry("alice", |_| true).await);
    rig.host.tick_automations(first).await;
    let entry = rig.entry("alice", last_is("running")).await;
    let second = next_of(&entry);
    rig.host.tick_automations(second).await;
    assert_eq!(rig.starts(), 1);

    let made = entry["runs"][0]["resource"].as_str().unwrap().to_owned();
    alice.call("subscribe", json!({"channel": made})).await;
    let cancel = json!({"type": "automationRun/cancelRequested"});
    alice.dispatch(&made, 2, cancel.clone()).await;
    alice
        .wait(|m| {
            action_of(m, "automationRun/lifecycleChanged")
                && m["params"]["action"]["lifecycle"]["status"] == "cancelled"
        })
        .await;
    alice.dispatch(&made, 3, cancel).await;
    assert!(refusal(&mut alice, 3).await.contains("already over"));
    let late = second + jiff::SignedDuration::from_hours(1);
    rig.host.tick_automations(late).await;
    let entry = rig.entry("alice", last_is("running")).await;
    assert_eq!(entry["runs"][0]["origin"]["catchUp"], true);
    assert_eq!(rig.starts(), 2);
}

#[tokio::test]
async fn triggers_leave_room_for_people_and_every_run_waits_its_turn() {
    let limits = Limits {
        max_running_sessions: 4,
        ..Limits::default()
    };
    let rig = rig_on(SqliteSessionStore::memory().unwrap(), limits).await;
    let mut alice = rig.client("alice").await;
    for n in 0..6 {
        let resource = format!("ahp-automation:/a{n}");
        create(&mut alice, n + 1, &resource, definition("hold")).await;
    }
    let at = next_of(&rig.entries("alice").await[0]);
    for _ in 0..3 {
        rig.host.tick_automations(at).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.starts(), 2);
    let entries = rig.entries("alice").await;
    let waiting = entries.iter().filter(|entry| last_is("pending")(entry));
    assert_eq!(waiting.count(), 4);
    ready_session(&mut alice, "ahp-session:/s1").await;

    // More requests than could ever run at once are refused, not piled up.
    let params = |n: i32| json!({"channel": CATALOGUE, "automation": "ahp-automation:/a0", "requestId": n.to_string()});
    for n in 0..4 {
        let answer = alice.call("runAutomation", params(n)).await;
        assert!(answer.get("error").is_none(), "{answer}");
    }
    let answer = alice.call("runAutomation", params(4)).await;
    assert_eq!(answer["error"]["code"], -32011, "{answer}");
}

#[tokio::test]
async fn frequent_runs_stay_below_the_creation_limit() {
    let limits = Limits {
        storm_max_creations: 4,
        ..Limits::default()
    };
    let rig = rig_on(SqliteSessionStore::memory().unwrap(), limits).await;
    let mut alice = rig.client("alice").await;
    for n in 0..5 {
        let resource = format!("ahp-automation:/a{n}");
        create(&mut alice, n + 1, &resource, definition("go")).await;
    }
    let at = next_of(&rig.entries("alice").await[0]);
    rig.host.tick_automations(at).await;
    rig.host.tick_automations(at).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.starts(), 2);
    // A person can still start one.
    ready_session(&mut alice, "ahp-session:/s1").await;
}

#[tokio::test]
async fn an_owner_who_may_no_longer_start_agents_gets_no_runs() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("go")).await;
    let at = next_of(&rig.entry("alice", |_| true).await);
    let answer = |answer| drop(rig.gate.0.lock().unwrap().insert("alice", answer));
    // A lookup that fails is no reason to lose the run.
    answer(Admission::Unknown("locked".into()));
    rig.host.tick_automations(at).await;
    rig.entry("alice", last_is("pending")).await;
    answer(Admission::No("no longer an administrator".into()));
    rig.host.tick_automations(at).await;
    let entry = rig.entry("alice", last_is("failed")).await;
    let error = &entry["runs"][0]["lifecycle"]["error"];
    assert_eq!(error["errorType"], "ownerNotAllowed");
    run(&mut alice, "r1").await;
    rig.entry("alice", |entry| {
        last_is("failed")(entry) && entry["runs"][0]["origin"]["kind"] == "manual"
    })
    .await;
    assert_eq!(rig.starts(), 0);
    let title = json!({"type": "automation/updateRequested", "resource": A,
        "changes": {"title": "New"}});
    alice.dispatch(CATALOGUE, 2, title).await;
    assert!(refusal(&mut alice, 2).await.contains("administrator"));
}

#[tokio::test]
async fn a_run_ends_however_its_session_does() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("fail")).await;
    run(&mut alice, "r1").await;
    let entry = rig.entry("alice", last_is("failed")).await;
    let error = &entry["runs"][0]["lifecycle"]["error"];
    assert_eq!(error["message"], "out of credit");

    // The agent cannot start.
    rig.sessions
        .2
        .store(true, std::sync::atomic::Ordering::SeqCst);
    run(&mut alice, "r2").await;
    let two = |entry: &Value| entry["runs"].as_array().unwrap().len() == 2;
    rig.entry("alice", |e| two(e) && last_is("failed")(e)).await;
    rig.sessions
        .2
        .store(false, std::sync::atomic::Ordering::SeqCst);

    // Someone deletes the session.
    let held = json!({"message": {"text": "hold", "origin": {"kind": "automation"}}});
    update(&mut alice, 2, held).await;
    run(&mut alice, "r3").await;
    let entry = rig.entry("alice", last_is("running")).await;
    let session = entry["runs"][0]["primarySession"].clone();
    alice
        .call("disposeSession", json!({"channel": session}))
        .await;
    rig.entry("alice", last_is("cancelled")).await;

    // A run is stopped while its agent still starts.
    let gate = rig.provider.hold_starts();
    let made = run(&mut alice, "r4").await["result"]["resource"].clone();
    rig.entry("alice", last_is("running")).await;
    let cancel = json!({"type": "automationRun/cancelRequested"});
    alice.dispatch(made.as_str().unwrap(), 3, cancel).await;
    let entry = rig.entry("alice", last_is("cancelled")).await;
    gate.add_permits(10);
    let session = entry["runs"][0]["primarySession"].clone();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let state = alice.call("subscribe", json!({"channel": session})).await;
    let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
    let chat = alice.call("subscribe", json!({"channel": chat})).await;
    let chat = &chat["result"]["snapshot"]["state"];
    assert_eq!(chat["turns"], json!([]));
    assert!(chat.get("activeTurn").is_none(), "{chat}");
}

#[tokio::test]
async fn removing_an_automation_stops_its_run() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("hold")).await;
    let made = run(&mut alice, "r1").await["result"]["resource"].clone();
    let entry = rig.entry("alice", last_is("running")).await;
    let session = entry["runs"][0]["primarySession"].clone();
    let state = alice.call("subscribe", json!({"channel": session})).await;
    let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
    alice.call("subscribe", json!({"channel": chat})).await;
    alice.call("subscribe", json!({"channel": made})).await;
    let remove = json!({"type": "automation/removed", "resource": A});
    alice.dispatch(CATALOGUE, 2, remove).await;
    alice.wait(|m| action_of(m, "chat/turnCancelled")).await;
    alice.wait(|m| action_of(m, "automation/removed")).await;
    assert_eq!(rig.entries("alice").await, Vec::<Value>::new());
    let answer = alice.call("subscribe", json!({"channel": made})).await;
    assert!(answer.get("error").is_some());
    let later = rig_on(rig.store.clone(), Limits::default()).await;
    assert_eq!(later.entries("alice").await, Vec::<Value>::new());
}

#[tokio::test]
async fn what_the_host_will_not_do_is_refused() {
    let rig = rig().await;
    let mut alice = Client::new(&rig.host, "alice");
    let init = alice.initialize("c1").await;
    assert_eq!(
        init["result"]["automations"],
        json!({"create": {}, "schedules": {}, "runCancellation": {}, "runHistoryLimit": 100})
    );
    create_refused(
        &mut alice,
        1,
        "ahp-session:/a",
        definition("go"),
        "ahp-automation",
    )
    .await;
    let mut unknown = definition("go");
    unknown["session"]["provider"] = json!("nobody");
    create_refused(&mut alice, 2, A, unknown, "nobody").await;
    let mut remote = definition("go");
    remote["session"]["workingDirectories"] = json!(["https://example.com/x"]);
    create_refused(&mut alice, 3, A, remote, "file: URIs").await;
    rig.host
        .dispatcher()
        .lock()
        .takes_directories(ProviderKind::Codex, false);
    let mut two = definition("go");
    two["session"]["provider"] = json!("codex");
    two["session"]["workingDirectories"] = json!(["file:///a", "file:///b"]);
    create_refused(&mut alice, 4, A, two, "one working directory").await;

    alice.call("subscribe", json!({"channel": CATALOGUE})).await;
    create(&mut alice, 5, A, definition("go")).await;
    create_refused(&mut alice, 6, A, definition("again"), "already exists").await;
    let set = json!({"type": "automation/set", "automation": rig.entry("alice", |_| true).await});
    alice.dispatch(CATALOGUE, 7, set).await;
    assert!(
        refusal(&mut alice, 7)
            .await
            .contains("not client-dispatchable")
    );
    let missing = json!({"type": "automation/updateRequested",
        "resource": "ahp-automation:/none", "changes": {}});
    alice.dispatch(CATALOGUE, 8, missing).await;
    assert!(refusal(&mut alice, 8).await.contains("no such automation"));
    // Removing what is not there is not an error.
    let remove = json!({"type": "automation/removed", "resource": "ahp-automation:/none"});
    alice.dispatch(CATALOGUE, 9, remove).await;
    let answer = alice
        .wait(|m| m["params"]["origin"]["clientSeq"] == 9)
        .await;
    assert!(answer["params"].get("rejectionReason").is_none());

    let list = json!({"channel": "ahp-root://"});
    let answer = alice.call("listAutomationTriggerDefinitions", list).await;
    assert_eq!(answer["result"]["items"][0]["type"], "webhook");
    let elsewhere = json!({"channel": "ahp-root://", "automation": A, "requestId": "r"});
    let answer = alice.call("runAutomation", elsewhere).await;
    assert_eq!(answer["error"]["code"], -32602);
}

#[tokio::test]
async fn an_automation_whose_account_is_not_an_id_is_refused() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    let mut odd = definition("go");
    odd["session"]["config"] = json!({"account": {"id": "work"}});
    create_refused(&mut alice, 1, A, odd, "config.account").await;
    create(&mut alice, 2, A, definition("go")).await;
    let session = json!({"provider": "claude", "config": {"account": 5}});
    let change = json!({"type": "automation/updateRequested", "resource": A,
        "changes": {"session": session}});
    alice.dispatch(CATALOGUE, 3, change).await;
    let refused = refusal(&mut alice, 3).await;
    assert!(refused.contains("config.account"), "{refused}");
}

async fn create_refused(client: &mut Client, seq: i64, uri: &str, what: Value, why: &str) {
    let action = json!({"type": "automation/createRequested", "resource": uri, "definition": what});
    client.dispatch(CATALOGUE, seq, action).await;
    let refused = refusal(client, seq).await;
    assert!(refused.contains(why), "{refused}");
}

#[tokio::test]
async fn without_a_store_nothing_is_offered() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    let init = alice.initialize("c1").await;
    assert!(init["result"].get("automations").is_none());
    let answer = alice.call("subscribe", json!({"channel": CATALOGUE})).await;
    assert!(answer.get("error").is_some());
    let answer = run(&mut alice, "r").await;
    assert_eq!(answer["error"]["code"], -32601, "{answer}");
}

#[tokio::test]
async fn old_runs_page_and_are_forgotten_past_the_limit() {
    let limits = Limits {
        storm_max_creations: 1000,
        idle_timeout: Duration::ZERO,
        max_running_sessions: 1000,
        ..Limits::default()
    };
    let rig = rig_on(SqliteSessionStore::memory().unwrap(), limits).await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("go")).await;
    let first = run(&mut alice, "0").await["result"].clone();
    for n in 1..103 {
        run(&mut alice, &n.to_string()).await;
    }
    let ended = |entry: &Value| {
        let runs = entry["runs"].as_array().unwrap();
        runs.iter()
            .all(|run| run["lifecycle"]["status"] == "completed")
    };
    let mut entry = rig.entry("alice", ended).await;
    let mut shown = 25;
    while let Some(cursor) = entry["runsNextCursor"].as_str() {
        assert_eq!(entry["runs"].as_array().unwrap().len(), shown);
        let fetch = json!({"channel": CATALOGUE, "automation": A, "cursor": cursor});
        for _ in 0..2 {
            let answer = alice.call("fetchAutomationRuns", fetch.clone()).await;
            assert_eq!(answer["result"], json!({}));
        }
        entry = rig.entry("alice", |_| true).await;
        shown += 25;
    }
    assert_eq!(entry["runs"].as_array().unwrap().len(), 100);
    for cursor in ["x", "26", "025", "+25", "100"] {
        let bad = json!({"channel": CATALOGUE, "automation": A, "cursor": cursor});
        let answer = alice.call("fetchAutomationRuns", bad).await;
        assert_eq!(answer["error"]["code"], -32602, "{cursor}: {answer}");
    }
    // The request of one that is gone still does not start another.
    assert_eq!(run(&mut alice, "0").await["result"], first);
    let (_, runs) = rig.store.load_automations().await.unwrap();
    assert_eq!(runs.len(), 100);
}

#[tokio::test]
async fn a_client_that_comes_back_hears_its_own_changes_only() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    let mut bob = rig.client("bob").await;
    create(&mut alice, 1, A, definition("go")).await;
    let seen = alice.seen.iter().rev();
    let seen = seen.filter_map(|m| m["params"]["serverSeq"].as_i64()).max();
    drop(alice);
    tokio::time::sleep(Duration::from_millis(50)).await;
    create(&mut bob, 1, "ahp-automation:/b", definition("bob's")).await;
    let mut other = Client::new(&rig.host, "alice");
    other.initialize("c2").await;
    update(&mut other, 1, json!({"title": "New"})).await;
    let mut back = Client::new(&rig.host, "alice");
    let answer = back
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c1",
                "lastSeenServerSeq": seen, "subscriptions": [CATALOGUE]}),
        )
        .await;
    let text = answer["result"].to_string();
    assert!(text.contains("New"), "{answer}");
    assert!(!text.contains("bob's"), "{answer}");
}

#[tokio::test]
async fn automations_come_and_go_through_a_window() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    let limits = json!({"receive": {"windowBytes": 1 << 20, "maxFrameBytes": 128 << 10}});
    let params = json!({"channel": CATALOGUE, "flowControl": limits});
    let answer = alice.call("subscribe", params).await;
    assert!(answer["result"]["flowControl"].is_object(), "{answer}");
    alice.wait(|m| m["method"] == "channel/snapshot").await;

    let asked = json!({
        "jsonrpc": "2.0",
        "method": "dispatchAction",
        "params": {"channel": CATALOGUE, "clientSeq": 1, "action":
            {"type": "automation/createRequested", "resource": A, "definition": definition("go")}},
    })
    .to_string();
    let (first, rest) = asked.split_at(asked.len() / 2);
    for params in [
        json!({"channel": CATALOGUE, "data": first}),
        json!({"channel": CATALOGUE, "data": rest, "final": true}),
    ] {
        let frame = json!({"jsonrpc": "2.0", "method": "channel/frame", "params": params});
        alice.send(frame).await;
    }
    let set = alice.wait(|m| action_of(m, "automation/set")).await;
    assert_eq!(set["params"]["action"]["automation"]["resource"], A);
    let applied = set["params"]["serverSeq"].clone();
    drop(alice);

    let mut bob = rig.client("bob").await;
    create(&mut bob, 1, "ahp-automation:/b", definition("bob's")).await;
    let mut other = Client::new(&rig.host, "alice");
    other.initialize("c2").await;
    update(&mut other, 1, json!({"title": "New"})).await;

    let mut back = Client::new(&rig.host, "alice");
    let answer = back
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": 0,
                "subscriptions": [CATALOGUE],
                "windows": {"items": [{"channel": CATALOGUE, "flowControl": limits,
                    "lastAppliedServerSeq": applied}]}}),
        )
        .await;
    let kept = &answer["result"]["windows"]["items"][0];
    assert_eq!(kept["recovery"], "replay", "{answer}");
    let set = back.wait(|m| action_of(m, "automation/set")).await;
    let automation = &set["params"]["action"]["automation"];
    assert_eq!(automation["resource"], A, "another owner's: {set}");
    assert_eq!(automation["definition"]["title"], "New", "{set}");
}

#[tokio::test]
async fn a_run_does_not_start_without_the_settings_it_asks_for() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    let mut careful = definition("go");
    // The recorder's agent takes no settings.
    careful["session"]["config"] = json!({"mode": "plan"});
    create(&mut alice, 1, A, careful).await;
    run(&mut alice, "r").await;
    let entry = rig.entry("alice", last_is("failed")).await;
    let error = entry["runs"][0]["lifecycle"]["error"]["message"].clone();
    assert!(error.as_str().unwrap().contains("mode"), "{error}");
    // Nothing of it stays: neither the agent nor the session.
    let gone = async || {
        let sessions = rig.sessions.0.lock().unwrap().is_empty();
        sessions && rig.provider.calls().iter().any(|c| c.starts_with("close"))
    };
    for _ in 0..100 {
        if gone().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(gone().await, "{:?}", rig.provider.calls());
    let listed = alice
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(listed["result"]["items"], json!([]));
}

#[tokio::test]
async fn a_run_that_cannot_be_stored_is_not_said_to_be_over() {
    let limits = Limits {
        max_running_sessions: 1,
        ..Limits::default()
    };
    let rig = rig_on(SqliteSessionStore::memory().unwrap(), limits).await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("go")).await;
    ready_session(&mut alice, "ahp-session:/s1").await;
    let made = run(&mut alice, "r").await["result"]["resource"].clone();
    let made = made.as_str().unwrap();
    rig.entry("alice", last_is("pending")).await;
    let cancel = json!({"type": "automationRun/cancelRequested"});
    rig.store.refuse_run_changes(true).await;
    alice.dispatch(made, 2, cancel.clone()).await;
    let refused = refusal(&mut alice, 2).await;
    assert!(refused.contains("could not be stopped"), "{refused}");
    rig.entry("alice", last_is("pending")).await;
    // With room, its start is not stored either, so it does not start.
    alice
        .call("disposeSession", json!({"channel": "ahp-session:/s1"}))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    rig.host.tick_automations(Timestamp::now()).await;
    rig.entry("alice", last_is("pending")).await;
    assert_eq!(rig.starts(), 1);
    rig.store.refuse_run_changes(false).await;
    rig.host.tick_automations(Timestamp::now()).await;
    rig.entry("alice", last_is("completed")).await;
}

#[tokio::test]
async fn a_run_ends_with_the_chat_it_was_to_start_in() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("hold")).await;
    let gate = rig.provider.hold_starts();
    run(&mut alice, "r").await;
    let entry = rig.entry("alice", last_is("running")).await;
    let session = entry["runs"][0]["primarySession"].clone();
    let state = alice.call("subscribe", json!({"channel": session})).await;
    let chat = state["result"]["snapshot"]["state"]["defaultChat"].clone();
    alice.call("disposeChat", json!({"channel": chat})).await;
    rig.entry("alice", last_is("cancelled")).await;
    gate.add_permits(10);
}

/// The log, for the test that reads it.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    /// The fields of each line of `action`.
    fn of(&self, action: &str) -> Vec<Value> {
        let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        text.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["fields"].clone())
            .filter(|fields| fields["action"] == action)
            .collect()
    }
}

#[tokio::test]
async fn the_log_follows_a_run_and_holds_nothing_that_was_said() {
    let log = Log::default();
    let writer = log.clone();
    let lines = tracing_subscriber::fmt().json();
    let _reading = tracing::subscriber::set_default(
        lines
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    // The message fails its turn, with the agent's own words.
    create(&mut alice, 1, A, definition("fail")).await;
    run(&mut alice, "r1").await;
    let entry = rig.entry("alice", last_is("failed")).await;
    let id = |uri: &Value| uri.as_str().unwrap().rsplit('/').next().unwrap().to_owned();
    let run_id = id(&entry["runs"][0]["resource"]);
    let session = id(&entry["runs"][0]["primarySession"]);
    for action in ["automation.queue", "automation.start", "automation.end"] {
        let lines = log.of(action);
        assert_eq!(lines.len(), 1, "{action}: {lines:?}");
        assert_eq!(lines[0]["automation"], "a");
        assert_eq!(lines[0]["run"], run_id);
        if action != "automation.queue" {
            assert_eq!(lines[0]["session"], session);
        }
    }
    assert_eq!(log.of("automation.end")[0]["error_type"], "providerError");

    // Why an owner cannot be checked is said once, and why one is refused.
    let unsure = Admission::Unknown("the store is away".into());
    rig.gate.0.lock().unwrap().insert("alice", unsure);
    run(&mut alice, "r2").await;
    for _ in 0..3 {
        rig.host.tick_automations(Timestamp::now()).await;
    }
    let waits = log.of("automation.wait");
    assert_eq!(waits.len(), 1, "{waits:?}");
    assert!(
        waits[0]["next"]
            .as_str()
            .unwrap()
            .contains("the store is away")
    );
    let refused = Admission::No("sign in again".into());
    rig.gate.0.lock().unwrap().insert("alice", refused);
    rig.host.tick_automations(Timestamp::now()).await;
    let ends = log.of("automation.end");
    assert_eq!(ends[1]["error_type"], "ownerNotAllowed");
    assert_eq!(ends[1]["why"], "sign in again");

    let all = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(!all.contains("out of credit"), "{all}");
    assert!(!all.contains("\"fail\""), "{all}");
}

#[tokio::test]
async fn a_skipped_occurrence_says_why() {
    let log = Log::default();
    let writer = log.clone();
    let lines = tracing_subscriber::fmt().json();
    let _reading =
        tracing::subscriber::set_default(lines.with_writer(move || writer.clone()).finish());
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    let mut skips = definition("hold");
    skips["triggers"][0]["misfirePolicy"] = json!("skip");
    create(&mut alice, 1, A, skips).await;
    let entry = rig.entry("alice", |_| true).await;
    rig.host.tick_automations(next_of(&entry)).await;
    let entry = rig.entry("alice", last_is("running")).await;
    rig.host.tick_automations(next_of(&entry)).await;
    let skipped = log.of("automation.skip");
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!(skipped[0]["automation"], "a");
    assert_eq!(skipped[0]["trigger"], "t");
    let why = skipped[0]["why"].as_str().unwrap();
    assert!(why.contains("the scheduled run before it is not over"));
}

/// Someone can go on beside a run in its session. Only the run's own chat
/// decides how it ends.
#[tokio::test]
async fn another_chat_in_its_session_does_not_end_a_run() {
    async fn state(client: &mut Client, uri: &Value, done: impl Fn(&Value) -> bool) -> Value {
        let mut state = Value::Null;
        for _ in 0..400 {
            let answer = client.call("subscribe", json!({"channel": uri})).await;
            state = answer["result"]["snapshot"]["state"].clone();
            if done(&state) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(done(&state), "{state}");
        state
    }
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("hold")).await;
    run(&mut alice, "r").await;
    let entry = rig.entry("alice", last_is("running")).await;
    let session = entry["runs"][0]["primarySession"].clone();
    let shown = state(&mut alice, &session, |state| state["lifecycle"] == "ready").await;
    let beside = json!("ahp-chat:/beside");
    let message = json!({"text": "hi", "origin": {"kind": "user"}});
    let params = json!({"channel": session, "chat": beside, "initialMessage": message});
    let answer = alice.call("createChat", params).await;
    assert!(answer.get("error").is_none(), "{answer}");
    let answered = |state: &Value| state["turns"].as_array().is_some_and(|t| t.len() == 1);
    state(&mut alice, &beside, answered).await;
    alice.call("disposeChat", json!({"channel": beside})).await;
    rig.entry("alice", last_is("running")).await;

    let own = json!({"channel": shown["defaultChat"]});
    alice.call("disposeChat", own).await;
    rig.entry("alice", last_is("cancelled")).await;
    state(&mut alice, &session, |state| state["chats"] == json!([])).await;
}

#[tokio::test]
async fn a_run_a_person_asked_for_does_not_hold_up_the_schedule() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("hold")).await;
    run(&mut alice, "r").await;
    let entry = rig.entry("alice", last_is("running")).await;
    rig.host.tick_automations(next_of(&entry)).await;
    let both = |entry: &Value| {
        let runs = entry["runs"].as_array().unwrap();
        let running = |run: &&Value| run["lifecycle"]["status"] == "running";
        runs.iter().filter(running).count() == 2
    };
    rig.entry("alice", both).await;
}

#[tokio::test]
async fn an_owner_has_a_limited_number_of_automations() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    for n in 0..100 {
        let resource = format!("ahp-automation:/a{n}");
        create(&mut alice, n, &resource, definition("go")).await;
    }
    let one_more = definition("go");
    create_refused(&mut alice, 100, "ahp-automation:/b", one_more, "the most").await;
    // The limit is each owner's own.
    let mut bob = rig.client("bob").await;
    create(&mut bob, 1, A, definition("go")).await;
}

#[tokio::test]
async fn the_agent_of_a_run_stops_soon_unless_that_ends_its_session() {
    let rig = rig().await;
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("go")).await;
    run(&mut alice, "r").await;
    let entry = rig.entry("alice", last_is("completed")).await;
    let made = entry["runs"][0]["primarySession"].as_str().unwrap();
    ready_session(&mut alice, "ahp-session:/s1").await;
    let usual = Limits::default().idle_timeout;
    let dispatcher = rig.host.dispatcher();
    let mut core = dispatcher.lock();
    assert!(core.idle_timeout_of(made) < usual);
    assert_eq!(core.idle_timeout_of("ahp-session:/s1"), usual);
    core.set_attached(made, None, false, Instant::now());
    assert_eq!(core.idle_timeout_of(made), usual);
}

#[tokio::test]
async fn update_admission_refuses_new_automation_and_retains_accepted_pending_run() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Count(Arc<AtomicUsize>);
    impl Drop for Count {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let (host, sessions, provider, _) = host(Limits::default());
    let paused = Arc::new(AtomicBool::new(true));
    let active = Arc::new(AtomicUsize::new(0));
    let admit = {
        let paused = paused.clone();
        let active = active.clone();
        Arc::new(move || {
            if paused.load(Ordering::SeqCst) {
                return None;
            }
            active.fetch_add(1, Ordering::SeqCst);
            Some(crate::host::UpdateLease::new(Count(active.clone())))
        })
    };
    host.set_update_admission(Arc::new(|| Some(crate::host::UpdateLease::new(()))), admit);
    let store = SqliteSessionStore::memory().unwrap();
    let gate = Gate::default();
    // Loading/reconciling the durable ledger is itself admitted work. It
    // must not start under a closed gate, and a successful empty startup
    // must release its startup lease before the initial claim tests.
    let refused = host
        .start_automations(store.clone(), Arc::new(gate.clone()))
        .await;
    assert!(matches!(refused, Err(crate::AgentHostError::Conflict(_))));
    assert_eq!(active.load(Ordering::SeqCst), 0);
    paused.store(false, Ordering::SeqCst);
    host.start_automations(store.clone(), Arc::new(gate.clone()))
        .await
        .unwrap();
    assert_eq!(active.load(Ordering::SeqCst), 0);
    paused.store(true, Ordering::SeqCst);
    let rig = Rig {
        host,
        provider,
        gate,
        store,
        sessions,
    };
    let mut alice = rig.client("alice").await;
    create(&mut alice, 1, A, definition("hold")).await;
    assert!(run(&mut alice, "paused").await.get("error").is_some());
    assert_eq!(active.load(Ordering::SeqCst), 0);
    rig.gate
        .0
        .lock()
        .unwrap()
        .insert("alice", Admission::Unknown("fixture waits".into()));
    paused.store(false, Ordering::SeqCst);
    let result = run(&mut alice, "accepted").await;
    assert!(result.get("error").is_none(), "{result}");
    assert_eq!(active.load(Ordering::SeqCst), 1);
    paused.store(true, Ordering::SeqCst);
    assert_eq!(
        run(&mut alice, "accepted").await["result"],
        result["result"]
    );
    assert!(run(&mut alice, "new").await.get("error").is_some());
    assert_eq!(active.load(Ordering::SeqCst), 1);
    assert_eq!(rig.starts(), 0);
}
