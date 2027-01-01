//! A session moves to another Labby, and at no point can two agents go on
//! with it: whatever breaks off, it runs here, there or nowhere, never in both.

use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use super::*;

const AGENT: &str = "40daa2cf-304c-4639-9dc3-37de02c7e6b4";
const URI: &str = "ahp-session:/m1";

/// One machine: a host, its agent's files and a project folder.
struct Machine {
    host: TestHost,
    store: Store,
    provider: Provider,
    root: tempfile::TempDir,
}

impl Machine {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let (store, provider) = (Store::default(), Provider::default());
        Self::over(root, store, provider)
    }

    fn over(root: tempfile::TempDir, store: Store, provider: Provider) -> Self {
        *provider.1.history.lock().unwrap() = Some(root.path().join("agent"));
        std::fs::create_dir_all(root.path().join("project")).unwrap();
        let host = Host::new(
            Limits::default(),
            store.clone(),
            provider.clone(),
            Accounts,
            Recorder::default(),
        );
        host.set_session_workspaces(root.path().join("state/workspaces"));
        Self {
            host,
            store,
            provider,
            root,
        }
    }

    /// The same machine after Labby restarted.
    fn restarted(self) -> Self {
        Self::over(self.root, self.store, Provider::default())
    }

    async fn client(&self) -> Client {
        self.client_of("alice").await
    }

    async fn client_of(&self, owner: &str) -> Client {
        let mut client = Client::new(&self.host, owner);
        // Of its own: one client's second connection replaces its first.
        client.initialize(&uuid::Uuid::new_v4().to_string()).await;
        client
    }

    fn project(&self) -> PathBuf {
        self.root.path().join("project")
    }

    fn uri_of(&self) -> String {
        super::super::file_uri(&self.project())
    }

    /// Where Claude keeps the transcript of a session in the project folder.
    fn transcript(&self) -> PathBuf {
        let folder: String = std::fs::canonicalize(self.project())
            .unwrap()
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        self.root
            .path()
            .join("agent/projects")
            .join(folder)
            .join(format!("{AGENT}.jsonl"))
    }

    fn has_agent_session(&self) -> bool {
        self.transcript().exists()
    }

    fn knows(&self) -> bool {
        self.store
            .0
            .lock()
            .unwrap()
            .contains_key(&SessionId::new("m1"))
    }

    /// Have the agent's session open in a terminal, by the note given back.
    fn open_elsewhere(&self) -> PathBuf {
        let notes = self.root.path().join("agent/sessions");
        std::fs::create_dir_all(&notes).unwrap();
        let pid = std::process::id();
        let note = notes.join(format!("{pid}.json"));
        let now = jiff::Timestamp::now().as_millisecond();
        let open = json!({"pid": pid, "sessionId": AGENT, "updatedAt": now});
        std::fs::write(&note, open.to_string()).unwrap();
        note
    }

    fn starts(&self) -> usize {
        let calls = self.provider.calls();
        calls
            .iter()
            .filter(|call| call.starts_with("start m1"))
            .count()
    }

    /// A session with a history, and a client that opened it.
    async fn session(&self) -> (Client, String) {
        let file = self.transcript();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{\"type\":\"user\"}\n").unwrap();
        let side = file.with_file_name(AGENT).join("subagents");
        std::fs::create_dir_all(&side).unwrap();
        std::fs::write(side.join("agent-1.jsonl"), "").unwrap();
        let mut client = self.client().await;
        let created = client
            .call(
                "createSession",
                json!({
                    "channel": URI, "provider": "claude",
                    "workingDirectories": [self.uri_of()],
                    "_meta": {"acp": {
                        "sessionId": AGENT,
                        "mcpServers": [{"name": "x", "command": "x", "args": [], "env": []}],
                    }},
                }),
            )
            .await;
        assert!(created.get("error").is_none(), "{created}");
        let snapshot = client.call("subscribe", json!({"channel": URI})).await;
        let state = &snapshot["result"]["snapshot"]["state"];
        if state["lifecycle"] != "ready" {
            client.wait(|m| action_of(m, "session/ready")).await;
        }
        let chat = state["defaultChat"].as_str().unwrap().to_owned();
        client
            .dispatch(
                URI,
                1,
                json!({"type": "session/titleChanged", "title": "Mine"}),
            )
            .await;
        (client, chat)
    }
}

type Answer = std::result::Result<Value, String>;

async fn step(client: &mut Client, step: &str, params: Value) -> Answer {
    step_of(URI, client, step, params).await
}

async fn step_of(uri: &str, client: &mut Client, step: &str, mut params: Value) -> Answer {
    params["channel"] = json!(uri);
    if step == "finish" {
        params["agentSession"] = json!(AGENT);
    }
    let mut answer = client.call(&format!("_labby/move/{step}"), params).await;
    match answer.get("error") {
        None => Ok(answer["result"].take()),
        Some(error) => Err(error["message"].as_str().unwrap().to_owned()),
    }
}

/// Offer the session and have the other side take everything, up to `check`.
async fn copy(from: &mut Client, to: &mut Client, folder: &str) -> Value {
    let offer = step(from, "offer", json!({})).await.unwrap();
    let id = offer["manifest"]["move"].clone();
    receive(to, &offer, folder).await.unwrap();
    copy_files(from, to, &offer).await;
    json!({"move": id})
}

async fn copy_files(from: &mut Client, to: &mut Client, offer: &Value) {
    let id = offer["manifest"]["move"].clone();
    for (file, entry) in offer["manifest"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let part = step(from, "read", json!({"move": id, "file": file, "offset": 0}))
            .await
            .unwrap();
        let bytes = BASE64.decode(part["data"].as_str().unwrap()).unwrap();
        assert_eq!(bytes.len() as u64, entry["size"].as_u64().unwrap());
        let params = json!({"move": id, "file": file, "offset": 0, "data": part["data"]});
        step(to, "write", params).await.unwrap();
    }
    step(to, "check", json!({"move": id})).await.unwrap();
}

async fn receive(to: &mut Client, offer: &Value, folder: &str) -> Answer {
    let params = json!({
        "manifest": offer["manifest"], "extras": offer["extras"],
        "workingDirectories": [folder],
    });
    step(to, "receive", params).await
}

/// Until the host has dealt with what it was told.
#[track_caller]
fn until(what: impl Fn() -> bool) -> impl Future<Output = ()> {
    let caller = std::panic::Location::caller();
    async move {
        for _ in 0..300 {
            if what() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(what(), "not in time at {caller}");
    }
}

fn waiting(machine: &Machine) -> usize {
    let folder = machine.root.path().join("state/incoming");
    std::fs::read_dir(folder).map_or(0, Iterator::count)
}

#[tokio::test]
async fn a_session_goes_on_at_the_other_machine_and_can_come_back() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;

    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    assert!(den.has_agent_session() && !mac.has_agent_session());
    step(&mut here, "commit", id.clone()).await.unwrap();
    assert!(!den.has_agent_session() && !den.knows(), "given up");
    assert!(!mac.has_agent_session() && !mac.knows(), "not taken yet");
    step(&mut there, "finish", id).await.unwrap();

    there.wait(|m| m["method"] == "root/sessionAdded").await;
    assert_eq!(
        std::fs::read(mac.transcript()).unwrap(),
        b"{\"type\":\"user\"}\n"
    );
    let side = mac.transcript().with_file_name(AGENT);
    assert!(side.join("subagents/agent-1.jsonl").is_file());
    let record = mac.store.0.lock().unwrap()[&SessionId::new("m1")].clone();
    assert_eq!(record.title.as_deref(), Some("Mine"));
    assert_eq!(record.working_directories, [mac.project()]);
    assert_eq!(waiting(&mac), 0);

    // The next message goes on with the same agent session, in the folder here.
    let snapshot = there.call("subscribe", json!({"channel": URI})).await;
    let chat = snapshot["result"]["snapshot"]["state"]["defaultChat"].clone();
    there.dispatch(chat.as_str().unwrap(), 1, turn("t1")).await;
    until(|| mac.starts() == 1).await;
    let calls = mac.provider.calls();
    let start = format!(
        "start m1 {} Some(\"{AGENT}\") default",
        mac.project().display()
    );
    assert!(calls.contains(&start), "{calls:?}");
    assert!(calls.contains(&"extras m1 1 servers, prompt false".to_owned()));

    // And back, with what was said there.
    until(|| step_is_idle(&mac)).await;
    std::fs::write(mac.transcript(), "{\"type\":\"user\"}\nmore\n").unwrap();
    let id = copy(&mut there, &mut here, &den.uri_of()).await;
    step(&mut there, "commit", id.clone()).await.unwrap();
    step(&mut here, "finish", id).await.unwrap();
    assert!(den.knows() && !mac.knows() && !mac.has_agent_session());
    assert_eq!(
        std::fs::read(den.transcript()).unwrap(),
        b"{\"type\":\"user\"}\nmore\n"
    );
    let left: Vec<_> = std::fs::read_dir(den.transcript().parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("moved"))
        .collect();
    assert!(left.is_empty(), "an old copy stays: {left:?}");
}

fn step_is_idle(machine: &Machine) -> bool {
    machine.host.dispatcher().lock().at_rest(URI).is_ok()
}

#[tokio::test]
async fn a_message_sent_meanwhile_keeps_the_session_here() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, chat) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;

    here.dispatch(&chat, 2, turn("t1")).await;
    here.call("ping", json!({"channel": "ahp-root://"})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(den.starts(), 1, "nothing starts the agent while it is held");

    let why = step(&mut here, "commit", id).await.unwrap_err();
    assert!(why.contains("used meanwhile"), "{why}");
    assert!(den.has_agent_session() && den.knows());
    let side = den.transcript().with_file_name(AGENT);
    assert!(side.join("subagents/agent-1.jsonl").is_file());
    // The message then gets its answer here.
    until(|| den.starts() == 2).await;
    // Nothing that left: a new offer is a new move.
    until(|| step_is_idle(&den)).await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    assert!(offer.get("committed").is_none());
}

#[tokio::test]
async fn a_lost_connection_before_the_commit_changes_nothing() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, chat) = den.session().await;
    let mut mover = den.client().await;
    let mut there = mac.client().await;
    let offer = step(&mut mover, "offer", json!({})).await.unwrap();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    assert_eq!(waiting(&mac), 1);

    drop(there);
    until(|| waiting(&mac) == 0).await;
    let settings = &mac.store.1;
    until(|| settings.lock().unwrap().is_empty()).await;

    here.dispatch(&chat, 2, turn("t1")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(den.starts(), 1);
    drop(mover);
    until(|| den.starts() == 2).await;
    assert!(den.has_agent_session() && den.knows());
    // Not by somebody else's connection either.
    here.call("ping", json!({"channel": "ahp-root://"})).await;
}

#[tokio::test]
async fn a_move_that_broke_off_after_the_commit_can_be_finished() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    // Both connections go, and both Labbys restart.
    drop((here, there));
    let (den, mac) = (den.restarted(), mac.restarted());
    assert_eq!(waiting(&mac), 1, "the copy is kept");

    let mut here = den.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    assert_eq!(offer["committed"], id["move"]);
    step(&mut here, "commit", id.clone()).await.unwrap();
    let mut there = mac.client().await;
    step(&mut there, "finish", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    assert!(mac.knows() && mac.has_agent_session());
    assert!(!den.knows() && !den.has_agent_session());
}

#[tokio::test]
async fn a_restart_between_giving_up_the_history_and_the_row_ends_the_session_here() {
    let den = Machine::new();
    let (mut here, _) = den.session().await;
    let (store, mac) = (Store::default(), Machine::new());
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    let row = den.store.0.lock().unwrap().clone();
    step(&mut here, "commit", id.clone()).await.unwrap();
    drop(here);
    // As if the index had not been written any more.
    *store.0.lock().unwrap() = row;
    let den = Machine::over(den.root, store, Provider::default());
    let mut here = den.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    assert_eq!(offer["committed"], id["move"]);
    assert!(!den.knows());
}

#[tokio::test]
async fn a_copy_is_only_for_the_move_that_gave_the_session_up() {
    let (den, mac, tower) = (Machine::new(), Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let (mut there, mut elsewhere) = (mac.client().await, tower.client().await);
    // The first move is complete on the Mac but never committed.
    let first = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "cancel", first.clone()).await.unwrap();
    let second = copy(&mut here, &mut elsewhere, &tower.uri_of()).await;
    step(&mut here, "commit", second.clone()).await.unwrap();
    // Finishing it on the wrong machine must not start a second session.
    step(&mut there, "finish", second.clone())
        .await
        .unwrap_err();
    assert!(!mac.knows() && !mac.has_agent_session());
    step(&mut here, "commit", first).await.unwrap_err();
    step(&mut elsewhere, "finish", second).await.unwrap();
    assert!(tower.knows());
}

#[tokio::test]
async fn a_session_opened_elsewhere_on_the_way_is_not_given_up() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    den.open_elsewhere();
    let why = step(&mut here, "commit", id).await.unwrap_err();
    assert!(why.contains("another Claude Code"), "{why}");
    assert!(den.knows() && den.has_agent_session());
}

#[tokio::test]
async fn calls_approved_there_are_asked_about_here() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let mut offer = step(&mut here, "offer", json!({})).await.unwrap();
    let mut extras: SessionExtras = serde_json::from_value(offer["extras"][0].clone()).unwrap();
    extras.approve_mcp_servers = Some(vec!["labby".to_owned()]);
    offer["extras"][0] = serde_json::to_value(&extras).unwrap();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    let kept = mac.store.1.lock().unwrap()[&SessionId::new("m1")].clone();
    extras.approve_mcp_servers = None;
    assert!(kept == extras, "{kept:?}");
}

#[tokio::test]
async fn a_copy_that_was_not_checked_is_not_put_in_place() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    let id = json!({"move": offer["manifest"]["move"]});
    let why = step(&mut there, "finish", id).await.unwrap_err();
    assert!(why.contains("no such session waiting"), "{why}");
    assert!(!mac.knows() && !mac.has_agent_session());
}

#[tokio::test]
async fn a_history_that_changed_on_the_way_is_not_given_up() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    std::fs::write(den.transcript(), "{\"type\":\"xser\"}\n").unwrap();
    let why = step(&mut here, "commit", id.clone()).await.unwrap_err();
    assert!(why.contains("changed"), "{why}");
    assert!(den.has_agent_session() && den.knows());
    step(&mut there, "cancel", id.clone()).await.unwrap();
    assert_eq!(waiting(&mac), 0);
    step(&mut there, "finish", id).await.unwrap_err();
}

#[tokio::test]
async fn parts_that_do_not_fit_are_refused() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let id = offer["manifest"]["move"].clone();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    let write = |offset: u64, data: &str| json!({"move": id, "file": 0, "offset": offset, "data": BASE64.encode(data)});
    step(&mut there, "write", write(3, "x")).await.unwrap_err();
    step(&mut there, "write", write(0, "0123456789abcdefg"))
        .await
        .unwrap_err();
    // As long as it should be, and not the same.
    step(&mut there, "write", write(0, "0123456789abcdef"))
        .await
        .unwrap();
    step(&mut there, "check", json!({"move": id}))
        .await
        .unwrap_err();
    step(&mut there, "finish", json!({"move": id}))
        .await
        .unwrap_err();
    // Nor by another connection of the same person.
    let mut other = mac.client().await;
    step(&mut other, "check", json!({"move": id}))
        .await
        .unwrap_err();
    let mut other = den.client().await;
    let read = json!({"move": id, "file": 0, "offset": 0});
    step(&mut other, "read", read).await.unwrap_err();
    step(&mut other, "commit", json!({"move": id}))
        .await
        .unwrap_err();
    assert!(!mac.has_agent_session() && den.has_agent_session());
}

#[tokio::test]
async fn names_from_the_other_side_stay_in_their_folder() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let at = offer["manifest"]["files"][1]["place"].clone();
    assert_eq!(at, "beside");
    for name in [
        "../x",
        "/etc/x",
        "a/../../x",
        "a//b",
        "",
        ".",
        "a\\b",
        "a\0b",
    ] {
        let mut bad = offer.clone();
        bad["manifest"]["files"][1]["name"] = json!(name);
        receive(&mut there, &bad, &mac.uri_of())
            .await
            .expect_err(name);
    }
    for id in ["../../x", "", "40DAA2CF-304C-4639-9DC3-37DE02C7E6B4"] {
        let mut bad = offer.clone();
        bad["manifest"]["chats"][0]["agentSession"] = json!(id);
        bad["manifest"]["files"][0]["name"] = json!(format!("{id}.jsonl"));
        receive(&mut there, &bad, &mac.uri_of())
            .await
            .expect_err(id);
    }
    let mut bad = offer.clone();
    let mut original = bad["manifest"]["files"][1].clone();
    original["place"] = json!("original");
    original["name"] = json!(format!("rollout-2026-12-24T07-48-04-{FIRST}.jsonl"));
    bad["manifest"]["files"]
        .as_array_mut()
        .unwrap()
        .push(original);
    let why = receive(&mut there, &bad, &mac.uri_of()).await.unwrap_err();
    assert!(why.contains("only a Codex chat"), "{why}");
    assert_eq!(waiting(&mac), 0);
    // The same offer as it was is still welcome.
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
}

#[tokio::test]
async fn a_session_that_cannot_arrive_is_refused_before_it_leaves() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let missing = super::super::file_uri(&mac.root.path().join("nowhere"));
    let why = receive(&mut there, &offer, &missing).await.unwrap_err();
    assert!(why.contains("nowhere"), "{why}");
    // Without a name: the same path, which only the first machine has once it
    // is gone here.
    let mut gone = offer.clone();
    gone["manifest"]["chats"][0]["folders"][0] = json!({"path": missing_path(&mac), "home": null});
    let params = json!({"manifest": gone["manifest"], "extras": gone["extras"]});
    step(&mut there, "receive", params).await.unwrap_err();
    // The agent there has a session of this id.
    std::fs::create_dir_all(mac.transcript().parent().unwrap()).unwrap();
    std::fs::write(mac.transcript(), "theirs").unwrap();
    receive(&mut there, &offer, &mac.uri_of())
        .await
        .unwrap_err();
    assert_eq!(std::fs::read(mac.transcript()).unwrap(), b"theirs");
}

fn missing_path(machine: &Machine) -> PathBuf {
    machine.root.path().join("nowhere")
}

#[tokio::test]
async fn a_busy_foreign_or_open_session_stays() {
    let den = Machine::new();
    let (mut here, chat) = den.session().await;
    let mut eve = den.client_of("eve").await;
    let why = step(&mut eve, "offer", json!({})).await.unwrap_err();
    assert!(why.contains("not found"), "{why}");

    // Open in a terminal, as Claude Code notes it about itself.
    let note = den.open_elsewhere();
    let params = json!({"channel": URI});
    here.send(
        json!({"jsonrpc": "2.0", "id": 900, "method": "_labby/move/offer", "params": params}),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    let answer = here.wait(|message| message["id"] == 900).await;
    let why = answer["error"]["message"].as_str().unwrap();
    assert!(why.contains("another Claude Code"), "{why}");
    // One that ends a moment after it was closed is no other.
    let ends = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        std::fs::remove_file(note).unwrap();
    };
    let (offer, ()) = tokio::join!(step(&mut here, "offer", json!({})), ends);
    let id = json!({"move": offer.unwrap()["manifest"]["move"]});
    step(&mut here, "cancel", id).await.unwrap();

    // A turn that waits for its agent.
    let gate = den.provider.hold_starts();
    here.dispatch(&chat, 2, turn("t1")).await;
    let why = step(&mut here, "offer", json!({})).await.unwrap_err();
    assert!(why.contains("working"), "{why}");
    gate.add_permits(9);
    until(|| step_is_idle(&den)).await;
    step(&mut here, "offer", json!({})).await.unwrap();
    // Once, whoever asks.
    let mut other = den.client().await;
    step(&mut other, "offer", json!({})).await.unwrap_err();
}

#[tokio::test]
async fn somebody_else_cannot_finish_or_cancel_a_move() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    let mut eve = mac.client_of("eve").await;
    let why = step(&mut eve, "finish", id.clone()).await.unwrap_err();
    assert!(why.contains("no such session waiting"), "{why}");
    step(&mut eve, "cancel", id.clone()).await.unwrap();
    let mut eve = den.client_of("eve").await;
    step(&mut eve, "offer", json!({})).await.unwrap_err();
    step(&mut there, "finish", id).await.unwrap();
}

/// Add a chat to the session. Returns the URI of the entry that runs it.
async fn add_chat(machine: &Machine, client: &mut Client, chat: &str, more: Value) -> String {
    let mut params = json!({"channel": URI, "chat": chat});
    params
        .as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    let before = machine.host.dispatcher().lock().children(URI);
    let added = client.call("createChat", params).await;
    assert!(added.get("error").is_none(), "{added}");
    let after = machine.host.dispatcher().lock().children(URI);
    after.into_iter().find(|uri| !before.contains(uri)).unwrap()
}

fn id_of(uri: &str) -> SessionId {
    SessionId::new(super::super::dispatchable::session_id_of(uri).unwrap())
}

impl Machine {
    /// Where Claude keeps the chat that the entry at `uri` runs, in the
    /// project folder.
    fn transcript_of(&self, uri: &str) -> PathBuf {
        let name = format!("{}.jsonl", id_of(uri).as_str());
        self.transcript().with_file_name(name)
    }

    /// The chats' URIs as clients see them.
    async fn chats(&self, client: &mut Client) -> Vec<String> {
        let snapshot = client.call("subscribe", json!({"channel": URI})).await;
        let chats = snapshot["result"]["snapshot"]["state"]["chats"].clone();
        let chats = chats.as_array().unwrap().iter();
        chats
            .map(|chat| chat["resource"].as_str().unwrap().to_owned())
            .collect()
    }

    fn is_whole(&self, others: &[&str]) -> bool {
        self.has_agent_session()
            && self.knows()
            && others.iter().all(|uri| {
                self.transcript_of(uri).exists()
                    && self.store.0.lock().unwrap().contains_key(&id_of(uri))
            })
    }

    fn is_empty(&self) -> bool {
        let folder = self.transcript().parent().unwrap().to_owned();
        let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
        self.store.0.lock().unwrap().is_empty()
            && !files
                .map(|file| file.file_name().into_string().unwrap())
                .any(|name| name.ends_with(".jsonl"))
    }
}

/// A session with a second chat that has a history and a third without a
/// message.
async fn several(machine: &Machine) -> (Client, String, String) {
    let (mut client, _) = machine.session().await;
    let two = add_chat(
        machine,
        &mut client,
        "ahp-chat:/two",
        json!({"title": "Two"}),
    )
    .await;
    std::fs::write(machine.transcript_of(&two), "two\n").unwrap();
    machine.store.had_a_message(id_of(&two).as_str());
    let entry = |uri: &str, unprompted| {
        let core = machine.host.dispatcher();
        core.lock().sessions.get_mut(uri).unwrap().extras.unprompted = unprompted;
    };
    entry(&two, false);
    let three = add_chat(machine, &mut client, "ahp-chat:/three", json!({})).await;
    entry(&three, true);
    (client, two, three)
}

#[tokio::test]
async fn a_session_takes_all_its_chats_along_and_back() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, two, three) = several(&den).await;
    let mut there = mac.client().await;
    let chats = den.chats(&mut here).await;
    assert_eq!(chats.len(), 3);

    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    assert!(den.is_empty() && mac.is_empty(), "given up, not taken yet");
    step(&mut there, "finish", id).await.unwrap();
    assert!(mac.is_whole(&[&two]));
    assert_eq!(std::fs::read(mac.transcript_of(&two)).unwrap(), b"two\n");
    assert_eq!(mac.chats(&mut there).await, chats);
    let record = mac.store.0.lock().unwrap()[&id_of(&two)].clone();
    assert_eq!(record.title.as_deref(), Some("Two"));
    assert_eq!(record.working_directories, [mac.project()]);

    // Each goes on with its own agent session.
    for (at, chat) in [(1, "ahp-chat:/two"), (2, "ahp-chat:/three")] {
        there.call("subscribe", json!({"channel": chat})).await;
        there.dispatch(chat, at, turn("t1")).await;
    }
    for uri in [&two, &three] {
        let id = id_of(uri);
        let start = format!(
            "start {id} {} Some(\"{id}\") default",
            mac.project().display()
        );
        until(|| mac.provider.calls().contains(&start)).await;
    }

    until(|| mac.host.dispatcher().lock().chats_to_move(URI).is_ok()).await;
    std::fs::write(mac.transcript_of(&three), "three\n").unwrap();
    let id = copy(&mut there, &mut here, &den.uri_of()).await;
    step(&mut there, "commit", id.clone()).await.unwrap();
    step(&mut here, "finish", id).await.unwrap();
    assert!(den.is_whole(&[&two, &three]) && mac.is_empty());
    let left = std::fs::read_dir(den.transcript().parent().unwrap()).unwrap();
    let left: Vec<_> = left
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("moved"))
        .collect();
    assert!(left.is_empty(), "an old copy stays: {left:?}");
}

#[tokio::test]
async fn all_chats_stay_when_one_cannot_go() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, two, _) = several(&den).await;
    let mut there = mac.client().await;
    let why = |answer: Answer| answer.unwrap_err();

    // One that is added on the way would be left behind.
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    let mut other = den.client().await;
    let four = add_chat(&den, &mut other, "ahp-chat:/four", json!({})).await;
    let said = why(step(&mut here, "commit", id.clone()).await);
    assert!(said.contains("its chats changed"), "{said}");
    step(&mut there, "cancel", id).await.unwrap();
    assert!(den.is_whole(&[&two]) && mac.is_empty());
    assert!(
        mac.store.1.lock().unwrap().is_empty(),
        "settings stay behind"
    );
    std::fs::write(den.transcript_of(&four), "four\n").unwrap();

    // Another program goes on with the second.
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    std::fs::write(den.transcript_of(&two), "two\nmore\n").unwrap();
    let said = why(step(&mut here, "commit", id.clone()).await);
    assert!(said.contains("changed while"), "{said}");
    step(&mut there, "cancel", id).await.unwrap();
    assert!(den.is_whole(&[&two, &four]) && mac.is_empty());

    // A message to the second.
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    here.call("subscribe", json!({"channel": "ahp-chat:/two"}))
        .await;
    here.dispatch("ahp-chat:/two", 2, turn("t1")).await;
    here.call("ping", json!({"channel": "ahp-root://"})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let start = format!("start {} ", id_of(&two));
    let starts = || {
        let calls = den.provider.calls();
        calls.iter().filter(|call| call.starts_with(&start)).count()
    };
    assert_eq!(starts(), 1, "nothing starts the agent while it is held");
    let said = why(step(&mut here, "commit", id.clone()).await);
    assert!(said.contains("used meanwhile"), "{said}");
    assert!(den.is_whole(&[&two, &four]));
    until(|| starts() == 2).await;
    assert!(!den.root.path().join("state/moved/6d31.json").exists());

    // The other machine has the second already.
    step(&mut there, "cancel", id).await.unwrap();
    until(|| den.host.dispatcher().lock().chats_to_move(URI).is_ok()).await;
    std::fs::create_dir_all(mac.transcript().parent().unwrap()).unwrap();
    std::fs::write(mac.transcript_of(&two), "theirs").unwrap();
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let said = why(receive(&mut there, &offer, &mac.uri_of()).await);
    assert!(said.contains("already has the session"), "{said}");

    // A chat does not go alone.
    let said = why(step_of(&two, &mut here, "offer", json!({})).await);
    assert!(
        said.contains("not found") || said.contains("another session"),
        "{said}"
    );
}

#[tokio::test]
async fn a_history_taken_halfway_is_given_back_at_the_next_start() {
    let den = Machine::new();
    let mut held = several(&den).await;
    let (two, mac) = (held.1.clone(), Machine::new());
    let mut there = mac.client().await;
    let id = copy(&mut held.0, &mut there, &mac.uri_of()).await;
    let rows = den.store.0.lock().unwrap().clone();
    step(&mut held.0, "commit", id).await.unwrap();
    drop(held);
    // As if Labby had stopped before it had the second one and could say so.
    let note = den.root.path().join("state/moved/6d31.json");
    let mut left: Value = serde_json::from_slice(&std::fs::read(&note).unwrap()).unwrap();
    assert_eq!(left["taken"], true);
    left["taken"] = json!(false);
    std::fs::write(&note, left.to_string()).unwrap();
    let kept = format!("labby-moved-{}", id_of(&two).as_str().replace('-', ""));
    let kept = den.transcript().with_file_name(kept);
    std::fs::rename(kept, den.transcript_of(&two)).unwrap();
    let store = Store::default();
    *store.0.lock().unwrap() = rows;

    let den = Machine::over(den.root, store, Provider::default());
    assert!(den.is_whole(&[&two]) && !note.exists());
}

#[tokio::test]
async fn chats_of_someone_else_do_not_come_along() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, two, _) = several(&den).await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let change = |change: &dyn Fn(&mut Value)| {
        let mut offer = offer.clone();
        change(&mut offer);
        offer
    };
    let bad = [
        change(&|offer| offer["extras"][1]["parent"] = json!("ahp-session:/other")),
        change(&|offer| offer["extras"][0]["parent"] = json!(URI)),
        change(&|offer| offer["manifest"]["chats"][1] = offer["manifest"]["chats"][0].clone()),
        change(&|offer| offer["manifest"]["chats"][0]["session"] = json!("m2")),
        change(&|offer| drop(offer["extras"].as_array_mut().unwrap().pop())),
        change(&|offer| offer["manifest"]["chats"] = json!([])),
        change(&|offer| offer["manifest"]["files"][0]["chat"] = json!(9)),
        change(&|offer| offer["manifest"]["files"][0]["chat"] = json!(1)),
    ];
    for (at, bad) in bad.iter().enumerate() {
        let answer = receive(&mut there, bad, &mac.uri_of()).await;
        assert!(answer.is_err(), "{at}");
    }
    assert_eq!(waiting(&mac), 0);
    // Eve has a session under the second chat's id.
    let mut eve = mac.client_of("eve").await;
    let theirs = json!({
        "channel": two, "provider": "claude", "workingDirectories": [mac.uri_of()],
    });
    eve.call("createSession", theirs).await;
    let why = receive(&mut there, &offer, &mac.uri_of())
        .await
        .unwrap_err();
    assert!(why.contains("already has"), "{why}");
}

#[tokio::test]
async fn chats_in_the_folder_labby_made_keep_it() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, mut there) = (den.client().await, mac.client().await);
    let created = json!({"channel": URI, "provider": "claude"});
    here.call("createSession", created).await;
    until(|| den.starts() == 1 && step_is_idle(&den)).await;
    let two = add_chat(&den, &mut here, "ahp-chat:/two", json!({})).await;
    let own = |machine: &Machine| machine.root.path().join("state/workspaces/6d31");
    std::fs::write(own(&den).join("work"), "x").unwrap();
    // The first chat never had a message; its folder has the second's work.
    let folder: String = std::fs::canonicalize(own(&den))
        .unwrap()
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let history = den.root.path().join("agent/projects").join(folder);
    std::fs::create_dir_all(&history).unwrap();
    let name = format!("{}.jsonl", id_of(&two).as_str());
    // Nothing to move yet.
    let why = step(&mut here, "offer", json!({})).await.unwrap_err();
    assert!(why.contains("no id"), "{why}");
    std::fs::write(history.join(name), "two\n").unwrap();
    {
        let dispatcher = den.host.dispatcher();
        let mut core = dispatcher.lock();
        let first = core.sessions.get_mut(URI).unwrap().record.as_mut().unwrap();
        first.provider_session_id = Some(AGENT.to_owned());
    }
    let id = copy_own(&mut here, &mut there).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    assert!(own(&mac).join("work").is_file() && !own(&den).exists());
    let record = mac.store.0.lock().unwrap()[&id_of(&two)].clone();
    assert_eq!(record.working_directories, [own(&mac)]);
}

#[tokio::test]
async fn a_session_without_a_project_takes_its_own_folder_along() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, mut there) = (den.client().await, mac.client().await);
    let created = json!({
        "channel": URI, "provider": "claude", "_meta": {"acp": {"sessionId": AGENT}},
    });
    let created = here.call("createSession", created).await;
    assert!(created.get("error").is_none(), "{created}");
    until(|| den.starts() == 1 && step_is_idle(&den)).await;
    let own = |machine: &Machine| machine.root.path().join("state/workspaces/6d31");
    std::fs::create_dir_all(den.transcript().parent().unwrap()).unwrap();
    std::fs::write(den.transcript(), "said\n").unwrap();
    std::fs::create_dir_all(own(&den).join("notes")).unwrap();
    std::fs::write(own(&den).join("notes/run.sh"), "hi").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(own(&den).join("notes/run.sh"), mode).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", own(&den).join("link")).unwrap();
    }

    // A file that a terminal adds on the way would be left behind.
    let id = copy_own(&mut here, &mut there).await;
    std::fs::write(own(&den).join("late"), "x").unwrap();
    let why = step(&mut here, "commit", id.clone()).await.unwrap_err();
    assert!(why.contains("changed"), "{why}");
    step(&mut there, "cancel", id).await.unwrap();
    assert!(!own(&mac).exists());

    let id = copy_own(&mut here, &mut there).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    assert_eq!(std::fs::read(own(&mac).join("late")).unwrap(), b"x");
    let script = own(&mac).join("notes/run.sh");
    assert_eq!(std::fs::read(&script).unwrap(), b"hi");
    let kept = den.root.path().join("state/moved/6d31.files");
    assert!(!own(&den).exists() && kept.join("notes/run.sh").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            script.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(kept.join("link").is_symlink() && !own(&mac).join("link").exists());
    }

    let id = copy_own(&mut there, &mut here).await;
    step(&mut there, "commit", id.clone()).await.unwrap();
    step(&mut here, "finish", id).await.unwrap();
    assert!(own(&den).join("late").is_file() && !kept.exists());
}

/// [`copy`] for a session without a working directory.
async fn copy_own(from: &mut Client, to: &mut Client) -> Value {
    let offer = step(from, "offer", json!({})).await.unwrap();
    let id = offer["manifest"]["move"].clone();
    assert_eq!(offer["manifest"]["chats"][0]["folders"], json!([]));
    let params = json!({"manifest": offer["manifest"], "extras": offer["extras"]});
    step(to, "receive", params).await.unwrap();
    copy_files(from, to, &offer).await;
    json!({"move": id})
}

#[tokio::test]
async fn a_codex_session_leaves_the_archive_for_its_day() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, mut there) = (den.client().await, mac.client().await);
    let created = json!({
        "channel": URI, "provider": "codex", "workingDirectories": [den.uri_of()],
        "_meta": {"acp": {"sessionId": AGENT}},
    });
    let created = here.call("createSession", created).await;
    assert!(created.get("error").is_none(), "{created}");
    until(|| den.starts() == 1 && step_is_idle(&den)).await;
    let name = format!("rollout-2026-12-24T07-48-04-{AGENT}.jsonl");
    let archive = den.root.path().join("agent/archived_sessions");
    std::fs::create_dir_all(&archive).unwrap();
    std::fs::write(archive.join(&name), "{}\n").unwrap();

    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    for bad in [
        "x.jsonl",
        "../x.jsonl",
        "2026-12-24T07-48-04",
        "2026/12/24T07-48-04",
    ] {
        let mut offer = offer.clone();
        offer["manifest"]["files"][0]["name"] = json!(format!("rollout-{bad}-{AGENT}.jsonl"));
        if bad != "2026-12-24T07-48-04" {
            receive(&mut there, &offer, &mac.uri_of())
                .await
                .expect_err(bad);
        }
    }
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    copy_files(&mut here, &mut there, &offer).await;
    let id = json!({"move": offer["manifest"]["move"]});
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    let day = mac.root.path().join("agent/sessions/2026/12/24");
    assert_eq!(std::fs::read(day.join(&name)).unwrap(), b"{}\n");
    // No file name there has the id that Codex looks for. It is out of the
    // archive, where Codex would go on looking for it once it is back.
    assert!(std::fs::read_dir(&archive).unwrap().next().is_none());
    let left = std::fs::read_dir(den.root.path().join("agent/sessions/2026/12/24"));
    let left: Vec<_> = left.unwrap().flatten().collect();
    assert_eq!(left.len(), 1);
    assert!(!left[0].file_name().to_str().unwrap().contains(AGENT));
}

#[tokio::test]
async fn a_row_that_cannot_be_removed_does_not_undo_the_commit() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    let broken = &den.store.3;
    broken.store(true, std::sync::atomic::Ordering::SeqCst);
    here.send(json!({
        "jsonrpc": "2.0", "id": 900, "method": "_labby/move/commit",
        "params": {"channel": URI, "move": id["move"]},
    }))
    .await;
    until(|| den.host.dispatcher().lock().is_disposing(URI)).await;
    // The answer comes once it has waited for the row in vain.
    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(60)).await;
    let answer = here.wait(|message| message["id"] == 900).await;
    tokio::time::resume();
    assert!(answer.get("error").is_none(), "{answer}");
    assert!(den.knows() && !den.has_agent_session());
    step(&mut there, "finish", id).await.unwrap();
}

#[tokio::test]
async fn an_offer_during_a_commit_agrees_with_it() {
    for _ in 0..20 {
        let (den, mac) = (Machine::new(), Machine::new());
        let (mut here, _) = den.session().await;
        let (mut there, mut again) = (mac.client().await, den.client().await);
        let id = copy(&mut here, &mut there, &mac.uri_of()).await;
        let (committed, offered) = tokio::join!(
            step(&mut here, "commit", id.clone()),
            step(&mut again, "offer", json!({})),
        );
        committed.unwrap();
        assert!(!den.has_agent_session());
        if let Ok(offered) = offered {
            assert_eq!(offered["committed"], id["move"]);
        }
        let mut twice = mac.client().await;
        let (one, two) = tokio::join!(
            step(&mut there, "finish", id.clone()),
            step(&mut twice, "finish", id),
        );
        one.unwrap();
        two.unwrap();
        assert!(mac.knows() && mac.has_agent_session());
    }
}

#[tokio::test]
async fn an_id_on_the_move_is_taken_for_everybody_else() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    copy_files(&mut here, &mut there, &offer).await;
    let id = json!({"move": offer["manifest"]["move"]});
    step(&mut here, "commit", id.clone()).await.unwrap();

    let create = json!({
        "channel": URI, "provider": "claude", "workingDirectories": [mac.uri_of()],
    });
    let mut eve = mac.client_of("eve").await;
    receive(&mut eve, &offer, &mac.uri_of()).await.unwrap_err();
    let created = eve.call("createSession", create.clone()).await;
    assert!(created.get("error").is_some(), "{created}");
    let created = here.call("createSession", create.clone()).await;
    assert!(created.get("error").is_some(), "{created}");
    // Nor can somebody bring a session under an id that left here.
    let mut eve = den.client_of("eve").await;
    receive(&mut eve, &offer, &den.uri_of()).await.unwrap_err();
    step(&mut there, "finish", id).await.unwrap();
    assert!(
        mac.store
            .1
            .lock()
            .unwrap()
            .contains_key(&SessionId::new("m1"))
    );
}

#[tokio::test]
async fn a_change_on_the_way_is_not_lost() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    let title = json!({"type": "session/titleChanged", "title": "New"});
    here.dispatch(URI, 2, title).await;
    let why = step(&mut here, "commit", id).await.unwrap_err();
    assert!(why.contains("title"), "{why}");
    assert!(den.has_agent_session() && den.knows());
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    let record = mac.store.0.lock().unwrap()[&SessionId::new("m1")].clone();
    assert_eq!(record.title.as_deref(), Some("New"));
}

#[tokio::test]
async fn an_agent_that_does_not_let_go_keeps_its_session() {
    let den = Machine::new();
    let mut here = den.client().await;
    let uri = "ahp-session:/stuck1";
    let created = json!({
        "channel": uri, "provider": "codex", "workingDirectories": [den.uri_of()],
        "_meta": {"acp": {"sessionId": AGENT}},
    });
    here.call("createSession", created).await;
    until(|| den.host.dispatcher().lock().sessions[uri].attached).await;
    for _ in 0..2 {
        let why = step_of(uri, &mut here, "offer", json!({}))
            .await
            .unwrap_err();
        assert!(why.contains("did not say that it closed"), "{why}");
    }
}

#[tokio::test]
async fn a_copy_damaged_while_it_waits_is_not_put_in_place() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    std::fs::write(mac.root.path().join("state/incoming/6d31/0"), "").unwrap();
    let why = step(&mut there, "finish", id).await.unwrap_err();
    assert!(why.contains("damaged"), "{why}");
    assert!(!mac.knows() && !mac.has_agent_session());
}

#[tokio::test]
async fn an_old_copy_does_not_bring_back_a_session_that_went_on() {
    let (den, mac, tower) = (Machine::new(), Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let (mut there, mut on) = (mac.client().await, tower.client().await);
    let first = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", first.clone()).await.unwrap();
    // As if it had stopped before it cleared the copy away.
    let waiting = mac.root.path().join("state/incoming/6d31");
    let aside = mac.root.path().join("aside");
    std::fs::create_dir(&aside).unwrap();
    for file in std::fs::read_dir(&waiting).unwrap().flatten() {
        std::fs::copy(file.path(), aside.join(file.file_name())).unwrap();
    }
    step(&mut there, "finish", first.clone()).await.unwrap();
    std::fs::rename(&aside, &waiting).unwrap();

    let second = copy(&mut there, &mut on, &tower.uri_of()).await;
    step(&mut there, "commit", second.clone()).await.unwrap();
    step(&mut on, "finish", second).await.unwrap();
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    assert_eq!(offer["committed"], first["move"]);
    step(&mut there, "finish", first).await.unwrap_err();
    assert!(!mac.knows() && !mac.has_agent_session() && tower.knows());
}

#[tokio::test]
async fn too_much_is_refused_and_what_a_restart_left_is_cleared() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let mut big = offer.clone();
    big["manifest"]["files"][0]["size"] = json!(u64::MAX);
    receive(&mut there, &big, &mac.uri_of()).await.unwrap_err();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    std::mem::forget(there);
    let mac = mac.restarted();
    assert_eq!(waiting(&mac), 1);
    let mut there = mac.client().await;
    let mut offer = offer.clone();
    offer["manifest"]["chats"][0]["session"] = json!("m2");
    let params = json!({
        "manifest": offer["manifest"], "extras": offer["extras"],
        "workingDirectories": [mac.uri_of()],
    });
    step_of("ahp-session:/m2", &mut there, "receive", params)
        .await
        .unwrap();
    assert_eq!(waiting(&mac), 1);
    let extras = mac.store.1.lock().unwrap();
    assert!(!extras.contains_key(&SessionId::new("m1")));
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_falls_silent_lets_the_session_go_on() {
    let den = Machine::new();
    let (mut here, chat) = den.session().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    here.dispatch(&chat, 2, turn("t1")).await;
    tokio::time::sleep(Duration::from_secs(100)).await;
    assert_eq!(den.starts(), 1);
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(den.starts(), 2);
    let id = json!({"move": offer["manifest"]["move"]});
    step(&mut here, "commit", id).await.unwrap_err();
    assert!(den.has_agent_session());
}

#[tokio::test]
async fn a_session_that_came_back_is_not_taken_for_gone() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    // To another folder, so that its old place stays empty.
    let other = den.root.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let id = copy(&mut there, &mut here, &super::super::file_uri(&other)).await;
    step(&mut there, "commit", id.clone()).await.unwrap();
    let broken = &den.store.2;
    broken.store(true, std::sync::atomic::Ordering::SeqCst);
    step(&mut here, "finish", id.clone()).await.unwrap_err();
    // Nothing that a stop after this could leave says that it left.
    assert!(!den.root.path().join("state/moved/6d31.json").exists());
    broken.store(false, std::sync::atomic::Ordering::SeqCst);
    step(&mut here, "finish", id).await.unwrap();
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    assert!(offer["committed"].is_null(), "{offer}");
    assert!(den.knows());
}

#[tokio::test]
async fn settings_that_cannot_be_removed_keep_their_copy() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    let id = json!({"move": offer["manifest"]["move"]});
    let broken = &mac.store.3;
    broken.store(true, std::sync::atomic::Ordering::SeqCst);
    step(&mut there, "cancel", id.clone()).await.unwrap();
    assert_eq!(waiting(&mac), 1);
    broken.store(false, std::sync::atomic::Ordering::SeqCst);
    step(&mut there, "cancel", id).await.unwrap();
    assert_eq!(waiting(&mac), 0);
    assert!(mac.store.1.lock().unwrap().is_empty());
}

/// Whether the project folder has the transcript of the chat at `uri`.
fn has_history(machine: &Machine, uri: &str) -> bool {
    machine.transcript_of(uri).exists()
}

#[tokio::test]
async fn a_chat_whose_row_outlived_its_sessions_does_not_bar_the_way_back() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, two, _) = several(&den).await;
    let mut there = mac.client().await;
    let row = den.store.0.lock().unwrap()[&id_of(&two)].clone();
    let extras = den.store.1.lock().unwrap()[&id_of(&two)].clone();
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    drop(here);
    // As if Labby had stopped after it removed the session, but not yet this.
    let store = Store::default();
    store.0.lock().unwrap().insert(id_of(&two), row);
    store.1.lock().unwrap().insert(id_of(&two), extras);
    let den = Machine::over(den.root, store, Provider::default());

    let mut here = den.client().await;
    let id = copy(&mut there, &mut here, &den.uri_of()).await;
    step(&mut there, "commit", id.clone()).await.unwrap();
    step(&mut here, "finish", id).await.unwrap();
    assert!(den.is_whole(&[&two]) && mac.is_empty());
    assert_eq!(den.chats(&mut here).await.len(), 3);
}

#[tokio::test]
async fn one_history_that_cannot_be_given_back_does_not_keep_the_others() {
    let den = Machine::new();
    let mut held = several(&den).await;
    let (two, mac) = (held.1.clone(), Machine::new());
    let mut there = mac.client().await;
    let id = copy(&mut held.0, &mut there, &mac.uri_of()).await;
    step(&mut held.0, "commit", id).await.unwrap();
    drop(held);
    let note = den.root.path().join("state/moved/6d31.json");
    let mut left: Value = serde_json::from_slice(&std::fs::read(&note).unwrap()).unwrap();
    left["taken"] = json!(false);
    std::fs::write(&note, left.to_string()).unwrap();
    // Something new is where the second one was.
    std::fs::write(den.transcript_of(&two), "new\n").unwrap();

    let den = den.restarted();
    assert!(den.has_agent_session() && note.exists());
    assert_eq!(std::fs::read(den.transcript_of(&two)).unwrap(), b"new\n");
    // It is given back once there is room.
    std::fs::remove_file(den.transcript_of(&two)).unwrap();
    let den = den.restarted();
    assert_eq!(std::fs::read(den.transcript_of(&two)).unwrap(), b"two\n");
    assert!(!note.exists());
}

#[tokio::test]
async fn a_chat_that_waits_has_its_id() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, two, _) = several(&den).await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    let settings = || mac.store.1.lock().unwrap().clone();
    let before = settings();
    assert!(before.contains_key(&id_of(&two)));

    let mut eve = mac.client_of("eve").await;
    let create = json!({
        "channel": two, "provider": "claude", "workingDirectories": [mac.uri_of()],
    });
    let created = eve.call("createSession", create).await;
    assert!(created.get("error").is_some(), "{created}");
    // Nor can it come as a chat of another session, whosever that is.
    let mut other = offer.clone();
    other["manifest"]["chats"][0]["session"] = json!("m2");
    other["manifest"]["chats"][0]["agentSession"] = json!("another");
    for extras in &mut other["extras"].as_array_mut().unwrap()[1..] {
        extras["parent"] = json!("ahp-session:/m2");
    }
    for client in [&mut eve, &mut there] {
        let params = json!({
            "manifest": other["manifest"], "extras": other["extras"],
            "workingDirectories": [mac.uri_of()],
        });
        let answer = step_of("ahp-session:/m2", client, "receive", params).await;
        let why = answer.unwrap_err();
        assert!(why.contains("already has the session"), "{why}");
    }
    assert_eq!(settings(), before);
}

#[tokio::test]
async fn a_session_keeps_the_account_it_was_first_finished_with() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, two, _) = several(&den).await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    let mut named = id.clone();
    named["account"] = json!("work");
    mac.store.2.store(true, std::sync::atomic::Ordering::SeqCst);
    step(&mut there, "finish", named).await.unwrap_err();
    assert!(has_history(&mac, &two), "it got as far as that");
    mac.store
        .2
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let mut other = id.clone();
    other["account"] = json!("personal");
    let why = step(&mut there, "finish", other).await.unwrap_err();
    assert!(why.contains("with the first account already"), "{why}");
    step(&mut there, "finish", id).await.unwrap();
    for (id, record) in &*mac.store.0.lock().unwrap() {
        assert_eq!(record.account, Some(AccountId::new("work")), "{id}");
    }
}

#[tokio::test]
async fn only_a_chat_whose_account_is_gone_gets_the_one_picked_for_its_agent() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, two, _) = several(&den).await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    // One of them is removed there before the end of the move.
    let file = mac.root.path().join("state/incoming/6d31/session.json");
    let mut note: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let mut records = note["records"].as_array_mut().unwrap().iter_mut();
    let gone = records.find(|record| record["id"] == json!(id_of(&two)));
    gone.unwrap()["account"] = json!("gone");
    std::fs::write(&file, note.to_string()).unwrap();

    let asked = |accounts| json!({"channel": URI, "move": id["move"], "agentSession": AGENT, "accounts": accounts});
    for accounts in [json!({}), json!({"codex": "work"})] {
        let refused = there.call("_labby/move/finish", asked(accounts)).await;
        assert_eq!(
            refused["error"]["data"],
            json!({"provider": "claude", "account": "gone"}),
            "{refused}"
        );
        assert!(!mac.knows(), "it still waits");
    }
    let done = there
        .call("_labby/move/finish", asked(json!({"claude": "work"})))
        .await;
    assert!(done.get("error").is_none(), "{done}");
    for (id, record) in &*mac.store.0.lock().unwrap() {
        let account = if *id == id_of(&two) {
            "work"
        } else {
            "default"
        };
        assert_eq!(record.account, Some(AccountId::new(account)), "{id}");
    }
}

#[tokio::test]
async fn a_refused_session_leaves_no_folders_behind() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, ..) = several(&den).await;
    let mut there = mac.client().await;
    let mut offer = step(&mut here, "offer", json!({})).await.unwrap();
    // The second would get a folder of its own, the third has none to go to.
    offer["manifest"]["chats"][1]["folders"] = json!([]);
    offer["manifest"]["chats"][2]["folders"] = json!([{"path": "/no/such", "home": null}]);
    let why = receive(&mut there, &offer, &mac.uri_of()).await;
    assert!(why.unwrap_err().contains("/no/such"));
    let made = std::fs::read_dir(mac.root.path().join("state/workspaces"));
    assert_eq!(made.map_or(0, Iterator::count), 0);
}

/// Change a held entry behind the host's back.
fn change(machine: &Machine, uri: &str, with: impl FnOnce(&mut SessionRecord)) {
    let dispatcher = machine.host.dispatcher();
    let mut core = dispatcher.lock();
    let entry = core.sessions.get_mut(uri).unwrap();
    with(entry.record.as_mut().unwrap());
}

#[tokio::test]
async fn a_history_taken_halfway_is_given_back_when_the_move_is_asked_about() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id).await.unwrap();
    // As after a commit that could neither end nor be undone.
    let note = den.root.path().join("state/moved/6d31.json");
    let mut left: Value = serde_json::from_slice(&std::fs::read(&note).unwrap()).unwrap();
    left["taken"] = json!(false);
    std::fs::write(&note, left.to_string()).unwrap();
    step(&mut here, "offer", json!({})).await.unwrap_err();
    assert!(den.has_agent_session() && !note.exists());
}

#[tokio::test]
async fn chats_that_clash_are_not_received() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, two, _) = several(&den).await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    // Two chats with one id.
    let mut twice = offer.clone();
    twice["manifest"]["chats"][2]["session"] = twice["manifest"]["chats"][1]["session"].clone();
    let why = receive(&mut there, &twice, &mac.uri_of()).await;
    assert!(why.unwrap_err().contains("not the chats of one session"));
    // One that is here, and that the index does not have yet.
    let create = json!({
        "channel": two, "provider": "claude", "workingDirectories": [mac.uri_of()],
    });
    let created = there.call("createSession", create).await;
    assert!(created.get("error").is_none(), "{created}");
    mac.store.0.lock().unwrap().clear();
    let why = receive(&mut there, &offer, &mac.uri_of()).await;
    assert!(why.unwrap_err().contains("already has the session"));
    assert_eq!(waiting(&mac), 0);
}

#[tokio::test]
async fn a_named_account_is_for_the_sessions_own_agent() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _, three) = several(&den).await;
    let mut there = mac.client().await;
    let mut offer = step(&mut here, "offer", json!({})).await.unwrap();
    let chats = offer["manifest"]["chats"].as_array_mut().unwrap();
    let is_three = |chat: &Value| chat["session"] == json!(id_of(&three));
    let other = chats.iter().position(is_three).unwrap();
    chats[other]["provider"] = json!("codex");
    let params = json!({
        "manifest": offer["manifest"], "extras": offer["extras"],
        "workingDirectories": [mac.uri_of()], "account": "work",
    });
    step(&mut there, "receive", params).await.unwrap();
    let note = mac.root.path().join("state/incoming/6d31/session.json");
    let note: Value = serde_json::from_slice(&std::fs::read(note).unwrap()).unwrap();
    for (at, record) in note["records"].as_array().unwrap().iter().enumerate() {
        let account = if at == other { "default" } else { "work" };
        assert_eq!(record["account"], account, "{at}");
    }
}

/// Each chat says what it runs on, and arrives under what it is given there.
#[tokio::test]
async fn every_chat_can_have_an_account_of_its_own() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, ..) = several(&den).await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let count = offer["manifest"]["chats"].as_array().unwrap().len();
    assert_eq!(offer["accounts"], json!(vec!["default"; count]));
    // The accounts are of this host alone, so the other one may not know them.
    assert!(!offer["manifest"].to_string().contains("default"));
    let mut params = json!({
        "manifest": offer["manifest"], "extras": offer["extras"], "account": "work",
        "workingDirectories": [mac.uri_of()], "accounts": ["one"],
    });
    let why = step(&mut there, "receive", params.clone()).await;
    assert!(why.unwrap_err().contains("one account for each chat"));
    let named: Vec<_> = (0..count).map(|at| format!("account-{at}")).collect();
    params["accounts"] = json!(named);
    let received = step(&mut there, "receive", params).await.unwrap();
    assert_eq!(received["accounts"], json!(named));
}

#[tokio::test]
async fn a_chat_that_another_session_took_meanwhile_is_not_put_in_place() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, two, _) = several(&den).await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    // The agent session of the second chat, not of the first.
    let taken = json!({
        "channel": "ahp-session:/other", "provider": "claude",
        "workingDirectories": [mac.uri_of()],
        "_meta": {"acp": {"sessionId": id_of(&two)}},
    });
    let refused = there.call("createSession", taken).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains("already in ahp-session:/m1"), "{why}");
    // As if it had come before the copy did.
    let there_already = json!({"channel": "ahp-session:/other", "provider": "claude"});
    let created = there.call("createSession", there_already).await;
    assert!(created.get("error").is_none(), "{created}");
    let other = SessionId::new("other");
    until(|| mac.store.0.lock().unwrap().contains_key(&other)).await;
    {
        let mut rows = mac.store.0.lock().unwrap();
        let agent_session = id_of(&two).as_str().to_owned();
        rows.get_mut(&other).unwrap().provider_session_id = Some(agent_session);
    }
    step(&mut there, "finish", id).await.unwrap_err();
    assert!(!mac.has_agent_session() && !has_history(&mac, &two));
    assert_eq!(waiting(&mac), 1, "it can still be finished");
}

#[tokio::test]
async fn a_session_without_its_history_stays() {
    let den = Machine::new();
    let (mut here, two, _) = several(&den).await;
    std::fs::remove_file(den.transcript_of(&two)).unwrap();
    let why = step(&mut here, "offer", json!({})).await.unwrap_err();
    assert!(why.contains("has no history of this session"), "{why}");
    // None of its chats had a message.
    std::fs::remove_file(den.transcript()).unwrap();
    for uri in [URI, two.as_str()] {
        let dispatcher = den.host.dispatcher();
        let mut core = dispatcher.lock();
        core.sessions.get_mut(uri).unwrap().extras.unprompted = true;
    }
    let why = step(&mut here, "offer", json!({})).await.unwrap_err();
    assert!(why.contains("has no message yet"), "{why}");
}

#[tokio::test]
async fn a_chats_own_folder_is_kept_when_it_leaves() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, two, _) = several(&den).await;
    let mut there = mac.client().await;
    // One that works in a folder that Labby made for it alone.
    let hex: String = (id_of(&two).as_str().bytes())
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let own = den.root.path().join("state/workspaces").join(&hex);
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("work"), "x").unwrap();
    change(&den, &two, |record| record.working_directories.clear());
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id).await.unwrap();
    let kept = den.root.path().join("state/moved").join(hex + ".files");
    assert!(kept.join("work").is_file() && !own.exists());
}

#[tokio::test]
async fn an_offer_too_long_to_send_is_refused() {
    let den = Machine::new();
    let (mut here, _) = den.session().await;
    let long = "x".repeat(3 * 1024 * 1024);
    {
        let dispatcher = den.host.dispatcher();
        let mut core = dispatcher.lock();
        core.sessions.get_mut(URI).unwrap().extras.system_prompt = Some(long.into());
    }
    let why = step(&mut here, "offer", json!({})).await.unwrap_err();
    assert!(why.contains("too long to send"), "{why}");
}

#[tokio::test]
async fn a_chat_whose_agent_does_not_let_go_keeps_the_session() {
    let den = Machine::new();
    let (mut here, two, _) = several(&den).await;
    den.provider.1.stuck.lock().unwrap().push(id_of(&two));
    let why = step(&mut here, "offer", json!({})).await.unwrap_err();
    assert!(why.contains("did not say that it closed"), "{why}");
}

/// Three Codex sessions, the older ones first.
const FIRST: &str = "01a2ac1b-8af8-72f0-8b43-000000000001";
const SECOND: &str = "01a2ac1b-8dda-7570-8118-000000000002";
const THIRD: &str = "01a2ac1b-9dda-7570-8118-000000000003";

/// The first line of a Codex session, a fork of ORIGINAL if there is one.
fn meta(original: Option<&str>) -> String {
    let base = original.map(|id| json!({"thread_id": id}));
    format!("{}\n", json!({"payload": {"history_base": base}}))
}

/// [`meta`] of a fork that says where it branched off.
fn meta_at(original: &str, end: usize) -> String {
    let base = json!({"thread_id": original, "end_ordinal_exclusive": 1, "end_byte_offset": end});
    format!("{}\n", json!({"payload": {"history_base": base}}))
}

impl Machine {
    fn rollout(&self, id: &str) -> PathBuf {
        let day = self.root.path().join("agent/sessions/2026/12/24");
        std::fs::create_dir_all(&day).unwrap();
        day.join(format!("rollout-2026-12-24T07-48-04-{id}.jsonl"))
    }

    /// The session, over the agent session ID that Codex has already.
    async fn codex(&self, id: &str) -> Client {
        let mut client = self.client().await;
        let created = json!({
            "channel": URI, "provider": "codex", "workingDirectories": [self.uri_of()],
            "_meta": {"acp": {"sessionId": id}},
        });
        let created = client.call("createSession", created).await;
        assert!(created.get("error").is_none(), "{created}");
        until(|| self.starts() == 1 && step_is_idle(self)).await;
        client
    }
}

/// [`step`] `finish` for the agent session ID.
async fn finish(client: &mut Client, moved: &Value, id: &str) -> Answer {
    let params = json!({"channel": URI, "move": moved["move"], "agentSession": id});
    let mut answer = client.call("_labby/move/finish", params).await;
    match answer.get("error") {
        None => Ok(answer["result"].take()),
        Some(error) => Err(error["message"].as_str().unwrap().to_owned()),
    }
}

#[tokio::test]
async fn a_codex_fork_takes_its_originals_along() {
    let (den, mac) = (Machine::new(), Machine::new());
    // The first one went on after the fork.
    let base = meta_at(FIRST, meta(None).len());
    std::fs::write(den.rollout(FIRST), meta(None) + "later\n").unwrap();
    std::fs::write(den.rollout(SECOND), &base).unwrap();
    std::fs::write(den.rollout(THIRD), meta(Some(SECOND))).unwrap();
    let (mut here, mut there) = (den.codex(THIRD).await, mac.client().await);
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    // And goes on meanwhile.
    let grown = meta(None) + "later\nmore\n";
    std::fs::write(den.rollout(FIRST), &grown).unwrap();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    copy_files(&mut here, &mut there, &offer).await;
    let id = json!({"move": offer["manifest"]["move"]});
    step(&mut here, "commit", id.clone()).await.unwrap();
    finish(&mut there, &id, THIRD).await.unwrap();
    let read = |machine: &Machine, id| std::fs::read_to_string(machine.rollout(id)).unwrap();
    assert_eq!(read(&mac, FIRST), meta(None));
    assert_eq!(read(&mac, SECOND), base);
    assert_eq!(read(&mac, THIRD), meta(Some(SECOND)));
    assert!(den.rollout(FIRST).exists() && den.rollout(SECOND).exists());
    assert!(!den.rollout(THIRD).exists());

    // Back, where the first one has gone on.
    let id = copy(&mut there, &mut here, &den.uri_of()).await;
    step(&mut there, "commit", id.clone()).await.unwrap();
    finish(&mut here, &id, THIRD).await.unwrap();
    assert_eq!(read(&den, FIRST), grown);
    assert_eq!(read(&den, THIRD), meta(Some(SECOND)));
}

#[tokio::test]
async fn an_original_stays_while_a_fork_here_needs_it() {
    let (den, mac) = (Machine::new(), Machine::new());
    std::fs::write(den.rollout(FIRST), meta(None)).unwrap();
    std::fs::write(den.rollout(SECOND), meta(Some(FIRST))).unwrap();
    let (mut here, mut there) = (den.codex(FIRST).await, mac.client().await);
    let why = step(&mut here, "offer", json!({})).await.unwrap_err();
    assert!(
        why.contains("a fork of this chat here still needs it"),
        "{why}"
    );
    std::fs::remove_file(den.rollout(SECOND)).unwrap();
    until(|| step_is_idle(&den)).await;

    // One that is made on the way counts too.
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    std::fs::write(den.rollout(SECOND), meta(Some(FIRST))).unwrap();
    let why = step(&mut here, "commit", id).await.unwrap_err();
    assert!(
        why.contains("a fork of this chat here still needs it"),
        "{why}"
    );
    assert!(den.rollout(FIRST).exists() && den.knows());
}

#[tokio::test]
async fn an_original_can_follow_its_fork() {
    let (den, mac) = (Machine::new(), Machine::new());
    let all = meta(None) + "more\n";
    std::fs::write(den.rollout(FIRST), &all).unwrap();
    // The fork brought it when it moved there.
    std::fs::write(mac.rollout(FIRST), meta(None)).unwrap();
    std::fs::write(mac.rollout(SECOND), meta(Some(FIRST))).unwrap();
    let (mut here, mut there) = (den.codex(FIRST).await, mac.client().await);
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    // What went on there on its own is not replaced.
    step(&mut there, "cancel", id.clone()).await.unwrap();
    step(&mut here, "cancel", id).await.unwrap();
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    std::fs::write(mac.rollout(FIRST), meta(None) + "something else\n").unwrap();
    receive(&mut there, &offer, &mac.uri_of())
        .await
        .unwrap_err();
    std::fs::write(mac.rollout(FIRST), meta(None) + "else\n").unwrap();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    let id = json!({"move": offer["manifest"]["move"]});
    let part = json!({"move": id["move"], "file": 0, "offset": 0, "data": BASE64.encode(&all)});
    step(&mut there, "write", part).await.unwrap();
    let why = step(&mut there, "check", id.clone()).await.unwrap_err();
    assert!(why.contains("already has the session"), "{why}");
    step(&mut there, "cancel", id.clone()).await.unwrap();
    step(&mut here, "cancel", id).await.unwrap();

    std::fs::write(mac.rollout(FIRST), meta(None)).unwrap();
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    finish(&mut there, &id, FIRST).await.unwrap();
    assert_eq!(std::fs::read_to_string(mac.rollout(FIRST)).unwrap(), all);
    assert!(mac.knows() && !den.rollout(FIRST).exists());
}

#[tokio::test]
async fn a_codex_chat_and_its_fork_move_as_one() {
    let (den, mac) = (Machine::new(), Machine::new());
    std::fs::write(den.rollout(FIRST), meta(None)).unwrap();
    let mut here = den.codex(FIRST).await;
    let two = add_chat(&den, &mut here, "ahp-chat:/two", json!({})).await;
    std::fs::write(den.rollout(SECOND), meta(Some(FIRST))).unwrap();
    change(&den, &two, |record| {
        record.provider_session_id = Some(SECOND.into());
    });
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    assert_eq!(offer["manifest"]["files"].as_array().unwrap().len(), 2);
    let place = |at: usize| offer["manifest"]["files"][at]["place"].clone();
    assert_eq!([place(0), place(1)], ["transcript", "transcript"]);
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    copy_files(&mut here, &mut there, &offer).await;
    let id = json!({"move": offer["manifest"]["move"]});
    step(&mut here, "commit", id.clone()).await.unwrap();
    finish(&mut there, &id, FIRST).await.unwrap();
    assert!(mac.rollout(FIRST).exists() && mac.rollout(SECOND).exists());
    assert!(!den.rollout(FIRST).exists() && !den.rollout(SECOND).exists());
}

#[tokio::test]
async fn a_chat_that_codex_compressed_says_so() {
    let (den, mac) = (Machine::new(), Machine::new());
    let packed = |machine: &Machine| machine.rollout(FIRST).with_extension("jsonl.zst");
    std::fs::write(packed(&den), "x").unwrap();
    let (mut here, mut there) = (den.codex(FIRST).await, mac.client().await);
    let why = step(&mut here, "offer", json!({})).await.unwrap_err();
    assert!(why.contains("compressed"), "{why}");
    std::fs::remove_file(packed(&den)).unwrap();
    std::fs::write(den.rollout(FIRST), meta(None)).unwrap();
    until(|| step_is_idle(&den)).await;
    std::fs::write(packed(&mac), "x").unwrap();
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let why = receive(&mut there, &offer, &mac.uri_of()).await;
    assert!(why.unwrap_err().contains("compressed"));
}

/// A session of FIRST that ran under one account before the one it has now,
/// after WITH made the files in the folders of the two.
async fn pooled(with: impl FnOnce(&[PathBuf; 2])) -> (TestPool, Client) {
    let (root, accounts) = crate::accounts::tests::fixture();
    let alice = OwnerId::new("alice");
    let (_, earlier) = accounts.add_codex(&alice, "one").await.unwrap();
    let (now, current) = accounts.add_codex(&alice, "two").await.unwrap();
    let homes = [earlier.codex_home, current.codex_home];
    for home in &homes {
        std::fs::create_dir_all(in_home(home, FIRST).parent().unwrap()).unwrap();
        std::fs::write(in_home(home, FIRST), meta(None)).unwrap();
    }
    with(&homes);
    let (store, provider) = (Store::default(), Provider::default());
    *provider.1.history.lock().unwrap() = Some(root.path().join("agent"));
    let host = Host::new(
        Limits::default(),
        store,
        provider.clone(),
        accounts,
        Recorder::default(),
    );
    host.set_session_workspaces(root.path().join("state/workspaces"));
    let mut here = Client {
        conn: host.connect(alice),
        next_id: 0,
        seen: Vec::new(),
        patience: Duration::from_secs(5),
    };
    here.initialize("c1").await;
    let mac = Machine::new();
    let created = json!({
        "channel": URI, "provider": "codex", "workingDirectories": [mac.uri_of()],
        "config": {"account": now.id}, "_meta": {"acp": {"sessionId": FIRST}},
    });
    let created = here.call("createSession", created).await;
    assert!(created.get("error").is_none(), "{created}");
    assert!(wait_ready(&mut here, URI).await);
    until(|| host.dispatcher().lock().at_rest(URI).is_ok()).await;
    let pool = TestPool {
        host,
        mac,
        homes,
        _root: root,
    };
    (pool, here)
}

struct TestPool {
    host: Host<Store, Provider, crate::accounts::Accounts, Recorder>,
    mac: Machine,
    homes: [PathBuf; 2],
    _root: tempfile::TempDir,
}

fn in_home(home: &std::path::Path, id: &str) -> PathBuf {
    home.join(format!(
        "sessions/2026/12/24/rollout-2026-12-24T07-48-04-{id}.jsonl"
    ))
}

#[tokio::test]
async fn a_chat_leaves_no_copy_with_a_pools_earlier_account() {
    for is_packed in [false, true] {
        let (pool, mut here) = pooled(|[earlier, _]| {
            if is_packed {
                let plain = in_home(earlier, FIRST);
                let packed = zstd::encode_all(meta(None).as_bytes(), 0).unwrap();
                std::fs::write(plain.with_extension("jsonl.zst"), packed).unwrap();
                std::fs::remove_file(plain).unwrap();
            }
        })
        .await;
        let (mac, homes) = (&pool.mac, &pool.homes);
        let mut there = mac.client().await;
        let id = copy(&mut here, &mut there, &mac.uri_of()).await;
        assert!(in_home(&homes[1], FIRST).exists());
        step(&mut here, "commit", id.clone()).await.unwrap();
        finish(&mut there, &id, FIRST).await.unwrap();
        for home in homes {
            let file = in_home(home, FIRST);
            assert!(!file.exists() && !file.with_extension("jsonl.zst").exists());
            let kept = format!("labby-moved-{}", FIRST.replace('-', ""));
            assert!(file.with_file_name(kept).exists());
        }
    }
}

#[tokio::test]
async fn an_earlier_account_keeps_the_copies_that_its_fork_needs() {
    let (pool, mut here) = pooled(|homes| {
        for home in homes {
            std::fs::write(in_home(home, SECOND), meta(Some(FIRST))).unwrap();
        }
        // Stays, and goes on from the first one by way of the second.
        std::fs::write(in_home(&homes[0], THIRD), meta(Some(SECOND))).unwrap();
    })
    .await;
    let added = json!({"channel": URI, "chat": "ahp-chat:/two"});
    let added = here.call("createChat", added).await;
    assert!(added.get("error").is_none(), "{added}");
    {
        let dispatcher = pool.host.dispatcher();
        let mut core = dispatcher.lock();
        let two = core.children(URI).pop().unwrap();
        let record = core.sessions.get_mut(&two).unwrap().record.as_mut();
        record.unwrap().provider_session_id = Some(SECOND.into());
    }
    let (mac, [earlier, current]) = (&pool.mac, &pool.homes);
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    finish(&mut there, &id, FIRST).await.unwrap();
    for id in [FIRST, SECOND, THIRD] {
        assert!(in_home(earlier, id).exists(), "{id}");
        assert!(!in_home(current, id).exists(), "{id}");
    }
}

#[tokio::test]
async fn an_archived_codex_chat_is_archived_again_when_it_stays() {
    let den = Machine::new();
    std::fs::write(den.rollout(FIRST), meta(None)).unwrap();
    let _phone = den.codex(FIRST).await;
    // As when it was archived and its agent stopped.
    let folder = den.root.path().join("agent/archived_sessions");
    std::fs::create_dir_all(&folder).unwrap();
    let from = den.rollout(FIRST);
    std::fs::rename(&from, folder.join(from.file_name().unwrap())).unwrap();
    {
        let dispatcher = den.host.dispatcher();
        let mut core = dispatcher.lock();
        core.let_go(URI);
        let extras = &mut core.sessions.get_mut(URI).unwrap().extras;
        (extras.archived, extras.agent_archived) = (true, true);
        let mut kept = den.store.1.lock().unwrap();
        kept.insert(SessionId::new("m1"), extras.clone());
    }
    let is_archived = || {
        let dispatcher = den.host.dispatcher();
        let core = dispatcher.lock();
        core.sessions[URI].extras.agent_archived && !den.rollout(FIRST).exists()
    };

    let mut here = den.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    assert!(den.rollout(FIRST).exists(), "not out of the archive");
    let id = SessionId::new("m1");
    let kept = den.store.1.lock().unwrap()[&id].agent_archived;
    assert!(!kept, "a restart would not know of it");
    let id = json!({"move": offer["manifest"]["move"]});
    step(&mut here, "cancel", id).await.unwrap();
    until(is_archived).await;
}

#[tokio::test]
async fn a_chat_that_someone_is_resuming_is_not_finished_too() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    let key = (ProviderKind::Claude, AGENT.to_owned());
    let claims = || mac.host.dispatcher().lock().resumed.get(&key).cloned();
    let other = ("ahp-session:/other".to_owned(), OwnerId::new("alice"));
    let dispatcher = mac.host.dispatcher();
    dispatcher.lock().resumed.insert(key.clone(), other.clone());
    let why = step(&mut there, "finish", id.clone()).await.unwrap_err();
    assert!(why.contains("already in ahp-session:/other"), "{why}");
    assert!(!mac.knows() && !mac.has_agent_session());
    assert_eq!(claims(), Some(other));

    // A try that fails leaves nothing behind.
    dispatcher.lock().resumed.clear();
    mac.store.2.store(true, std::sync::atomic::Ordering::SeqCst);
    step(&mut there, "finish", id.clone()).await.unwrap_err();
    assert_eq!(claims(), None);
    mac.store
        .2
        .store(false, std::sync::atomic::Ordering::SeqCst);
    step(&mut there, "finish", id).await.unwrap();
    // Who looked at the index before that still finds it taken.
    assert_eq!(claims().unwrap().0, URI);
}

#[tokio::test]
async fn a_chat_being_resumed_there_is_refused_before_it_leaves() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let other = ("ahp-session:/other".to_owned(), OwnerId::new("alice"));
    let key = (ProviderKind::Claude, AGENT.to_owned());
    mac.host.dispatcher().lock().resumed.insert(key, other);
    let why = receive(&mut there, &offer, &mac.uri_of()).await;
    assert!(why.unwrap_err().contains("already in ahp-session:/other"));
}

#[tokio::test]
async fn settings_this_labby_does_not_know_are_refused_not_lost() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let changed = |at: &str, value: Value| {
        let mut offer = offer.clone();
        let (parent, name) = at.rsplit_once('/').unwrap();
        offer.pointer_mut(parent).unwrap()[name] = value;
        offer
    };
    for at in [
        "/extras/0/chatFolders",
        "/manifest/later",
        "/manifest/chats/0/later",
        "/manifest/files/0/later",
        "/manifest/chats/0/folders/0/later",
    ] {
        let why = receive(&mut there, &changed(at, json!(["x"])), &mac.uri_of()).await;
        let why = why.expect_err(at);
        assert!(why.contains("update Labby"), "{at}: {why}");
    }
    let kind = changed("/manifest/files/0/place", json!("elsewhere"));
    let why = receive(&mut there, &kind, &mac.uri_of()).await;
    assert!(why.unwrap_err().contains("update Labby"));
    assert_eq!(waiting(&mac), 0);
    // One that nobody set is no loss.
    let empty = changed("/extras/0/chatFolders", json!([]));
    receive(&mut there, &empty, &mac.uri_of()).await.unwrap();
}

#[tokio::test]
async fn names_that_clash_on_this_disk_are_refused_before_the_commit() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let mut pairs = vec![("a", "a/x"), ("b/a/x", "b/a"), ("same", "same")];
    if cfg!(target_os = "macos") {
        pairs.extend([("Read", "read"), ("caf\u{e9}", "cafe\u{301}")]);
    }
    for (one, two) in pairs {
        let mut bad = offer.clone();
        let files = bad["manifest"]["files"].as_array_mut().unwrap();
        let mut second = files[1].clone();
        files[1]["name"] = json!(one);
        second["name"] = json!(two);
        files.push(second);
        let why = receive(&mut there, &bad, &mac.uri_of()).await;
        let why = why.expect_err(one);
        assert!(why.contains("two files"), "{why}");
    }
    assert_eq!(waiting(&mac), 0);
}

#[tokio::test]
async fn a_restart_lists_no_session_without_its_history() {
    let (den, mac) = (Machine::new(), Machine::new());
    let mut held = several(&den).await;
    let (two, mut there) = (held.1.clone(), mac.client().await);
    let id = copy(&mut held.0, &mut there, &mac.uri_of()).await;
    let rows = den.store.0.lock().unwrap().clone();
    assert!(rows.contains_key(&id_of(&two)));
    step(&mut held.0, "commit", id.clone()).await.unwrap();
    drop(held);
    // As if Labby had stopped before the rows went.
    let store = Store::default();
    *store.0.lock().unwrap() = rows;
    let den = Machine::over(den.root, store, Provider::default());
    let own = den.root.path().join("state/workspaces/6d31");
    std::fs::create_dir_all(&own).unwrap();
    let mut here = den.client().await;
    let listed = here
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(listed["result"]["items"], json!([]), "{listed}");
    until(|| den.is_empty()).await;
    assert!(!own.exists(), "kept with the old history");
    assert!(den.root.path().join("state/moved/6d31.files").exists());
    // It can still be finished, and come back.
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    assert_eq!(offer["committed"], id["move"]);
    step(&mut there, "finish", id).await.unwrap();
    let id = copy(&mut there, &mut here, &den.uri_of()).await;
    step(&mut there, "commit", id.clone()).await.unwrap();
    step(&mut here, "finish", id).await.unwrap();
    assert!(den.is_whole(&[&two]));
    let mut again = den.client().await;
    let listed = again
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(listed["result"]["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn comments_on_files_name_the_folders_here() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let comment = |id: &str, resource: &str| {
        json!({
            "id": id, "origin": {"session": URI}, "resource": resource, "resolved": false,
            "entries": [{"id": "e", "text": "why?"}],
        })
    };
    let mut there = mac.client().await;
    let mut offer = step(&mut here, "offer", json!({})).await.unwrap();
    let project = den.uri_of();
    let beside = format!("{project}-other/a.rs");
    offer["extras"][0]["annotations"] = json!([
        comment("in", &format!("{project}/src/a%20b.rs")),
        comment("self", &project),
        comment("beside", &beside),
        comment("out", "file:///etc/hosts"),
        comment("up", &format!("{project}/../x")),
        comment("other", "https://example.com/x"),
    ]);
    let accepted = receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    assert_eq!(accepted["droppedComments"], 3);
    let kept = mac.store.1.lock().unwrap()[&SessionId::new("m1")].clone();
    let kept: Vec<_> = kept
        .annotations
        .iter()
        .map(|one| (one.id.as_str(), one.resource.as_str()))
        .collect();
    let here = mac.uri_of();
    assert_eq!(
        kept,
        [
            ("in", format!("{here}/src/a%20b.rs").as_str()),
            ("self", here.as_str()),
            ("other", "https://example.com/x"),
        ]
    );
}

#[tokio::test]
async fn empty_folders_and_comments_in_a_sessions_own_folder_come_along() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, mut there) = (den.client().await, mac.client().await);
    let created = json!({
        "channel": URI, "provider": "claude", "_meta": {"acp": {"sessionId": AGENT}},
    });
    here.call("createSession", created).await;
    until(|| den.starts() == 1 && step_is_idle(&den)).await;
    let own = |machine: &Machine| machine.root.path().join("state/workspaces/6d31");
    std::fs::create_dir_all(den.transcript().parent().unwrap()).unwrap();
    std::fs::write(den.transcript(), "said\n").unwrap();
    std::fs::create_dir_all(own(&den).join(".git/refs/heads")).unwrap();
    std::fs::create_dir_all(own(&den).join(".git/objects")).unwrap();
    std::fs::write(own(&den).join(".git/HEAD"), "x").unwrap();
    let mut offer = step(&mut here, "offer", json!({})).await.unwrap();
    let file = super::super::file_uri(&own(&den).join("a.rs"));
    offer["extras"][0]["annotations"] = json!([{
        "id": "a", "origin": {"session": URI}, "resource": file, "resolved": false,
        "entries": [{"id": "e", "text": "why?"}],
    }]);
    let params = json!({"manifest": offer["manifest"], "extras": offer["extras"]});
    step(&mut there, "receive", params).await.unwrap();
    let kept = mac.store.1.lock().unwrap()[&SessionId::new("m1")].clone();
    assert_eq!(
        kept.annotations[0].resource,
        super::super::file_uri(&own(&mac).join("a.rs"))
    );
    copy_files(&mut here, &mut there, &offer).await;
    let id = json!({"move": offer["manifest"]["move"]});
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    assert!(own(&mac).join(".git/refs/heads").is_dir());
    assert!(own(&mac).join(".git/objects").is_dir());
    assert!(own(&mac).join(".git/HEAD").is_file());
}

#[tokio::test]
async fn two_forks_of_one_chat_bring_as_much_of_it_as_both_need() {
    let (den, mac) = (Machine::new(), Machine::new());
    let all = meta(None) + "one\ntwo\n";
    std::fs::write(den.rollout(FIRST), &all).unwrap();
    std::fs::write(den.rollout(SECOND), meta_at(FIRST, all.len() - 8)).unwrap();
    std::fs::write(den.rollout(THIRD), meta_at(FIRST, all.len() - 4)).unwrap();
    let mut here = den.codex(SECOND).await;
    let two = add_chat(&den, &mut here, "ahp-chat:/two", json!({})).await;
    change(&den, &two, |record| {
        record.provider_session_id = Some(THIRD.into());
    });
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    finish(&mut there, &id, SECOND).await.unwrap();
    let came = std::fs::read_to_string(mac.rollout(FIRST)).unwrap();
    assert_eq!(came, meta(None) + "one\n");
}

#[tokio::test]
async fn a_session_that_came_back_under_another_history_outlives_a_restart() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    // Going back to an earlier point there gave it a new agent session.
    let later = "50daa2cf-304c-4639-9dc3-37de02c7e6b4";
    let file = mac.transcript();
    std::fs::rename(&file, file.with_file_name(format!("{later}.jsonl"))).unwrap();
    let mut there = mac.client().await;
    there.call("subscribe", json!({"channel": URI})).await;
    until(|| step_is_idle(&mac)).await;
    change(&mac, URI, |record| {
        record.provider_session_id = Some(later.into());
    });
    let id = copy(&mut there, &mut here, &den.uri_of()).await;
    step(&mut there, "commit", id.clone()).await.unwrap();
    finish(&mut here, &id, later).await.unwrap();
    drop(here);

    let den = den.restarted();
    let mut here = den.client().await;
    let listed = here
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(listed["result"]["items"].as_array().unwrap().len(), 1);
    assert!(den.knows());
}

#[tokio::test]
async fn a_compressed_original_there_must_have_all_that_the_fork_needs() {
    let all = meta(None) + "more\n";
    for (has, is_enough) in [(all.clone(), true), (meta(None), false)] {
        let (den, mac) = (Machine::new(), Machine::new());
        std::fs::write(den.rollout(FIRST), &all).unwrap();
        std::fs::write(den.rollout(SECOND), meta(Some(FIRST))).unwrap();
        let packed = mac.rollout(FIRST).with_extension("jsonl.zst");
        std::fs::write(&packed, zstd::encode_all(has.as_bytes(), 0).unwrap()).unwrap();
        let (mut here, mut there) = (den.codex(SECOND).await, mac.client().await);
        let offer = step(&mut here, "offer", json!({})).await.unwrap();
        receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
        let id = json!({"move": offer["manifest"]["move"]});
        for (file, entry) in (0..).zip(offer["manifest"]["files"].as_array().unwrap()) {
            let read = json!({"move": id["move"], "file": file, "offset": 0});
            let part = step(&mut here, "read", read).await.unwrap();
            let write =
                json!({"move": id["move"], "file": file, "offset": 0, "data": part["data"]});
            step(&mut there, "write", write).await.unwrap();
            assert!(entry["size"].as_u64().unwrap() > 0);
        }
        let checked = step(&mut there, "check", id.clone()).await;
        if is_enough {
            checked.unwrap();
            step(&mut here, "commit", id.clone()).await.unwrap();
            finish(&mut there, &id, SECOND).await.unwrap();
            assert!(!mac.rollout(FIRST).exists() && packed.exists());
        } else {
            let why = checked.unwrap_err();
            assert!(why.contains("compressed"), "{why}");
            assert!(den.rollout(SECOND).exists());
        }
    }
}

#[tokio::test]
async fn an_original_that_is_open_there_is_not_replaced() {
    let (den, mac) = (Machine::new(), Machine::new());
    std::fs::write(den.rollout(FIRST), meta(None) + "more\n").unwrap();
    std::fs::write(den.rollout(SECOND), meta(Some(FIRST))).unwrap();
    std::fs::write(mac.rollout(FIRST), meta(None)).unwrap();
    let mut here = den.codex(SECOND).await;
    let mut there = mac.client().await;
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    receive(&mut there, &offer, &mac.uri_of()).await.unwrap();
    // While the fork is on its way, nobody opens what comes with it.
    let resume = json!({
        "channel": "ahp-session:/other", "provider": "codex",
        "workingDirectories": [mac.uri_of()], "_meta": {"acp": {"sessionId": FIRST}},
    });
    let refused = there.call("createSession", resume).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains("already in ahp-session:/m1"), "{why}");
    // Somebody had it open before.
    let other = ("ahp-session:/other".to_owned(), OwnerId::new("alice"));
    let key = (ProviderKind::Codex, FIRST.to_owned());
    let dispatcher = mac.host.dispatcher();
    dispatcher.lock().resumed.insert(key, other);
    let id = json!({"move": offer["manifest"]["move"]});
    for file in 0..offer["manifest"]["files"].as_array().unwrap().len() {
        let read = json!({"move": id["move"], "file": file, "offset": 0});
        let part = step(&mut here, "read", read).await.unwrap();
        let write = json!({"move": id["move"], "file": file, "offset": 0, "data": part["data"]});
        step(&mut there, "write", write).await.unwrap();
    }
    let why = step(&mut there, "check", id.clone()).await.unwrap_err();
    assert!(why.contains("is open here"), "{why}");
    dispatcher.lock().resumed.clear();
    step(&mut there, "check", id).await.unwrap();
}

#[tokio::test]
async fn a_returning_fork_does_not_hide_that_its_original_left() {
    let (den, mac) = (Machine::new(), Machine::new());
    std::fs::write(den.rollout(FIRST), meta(None)).unwrap();
    let mut here = den.codex(FIRST).await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    // The beginning comes back with a fork.
    std::fs::write(den.rollout(FIRST), meta(None)).unwrap();
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    assert_eq!(offer["committed"], id["move"]);
}

#[tokio::test]
async fn a_chat_that_was_another_persons_here_is_not_received() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let key = (ProviderKind::Claude, AGENT.to_owned());
    let was = |owner: &str| {
        let mut former = mac.store.6.lock().unwrap();
        former.insert(key.clone(), OwnerId::new(owner));
    };
    was("eve");
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    let why = receive(&mut there, &offer, &mac.uri_of()).await;
    let why = why.unwrap_err();
    assert!(why.contains("agent session not found"), "{why}");
    assert_eq!(waiting(&mac), 0);
    let cancel = json!({"move": offer["manifest"]["move"]});
    step(&mut here, "cancel", cancel).await.unwrap();
    // One's own can come back.
    was("alice");
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    assert!(mac.knows());
}

#[tokio::test]
async fn a_chat_that_arrives_is_not_imported_meanwhile() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    *mac.provider.1.stored.lock().unwrap() = vec![crate::provider::StoredChat {
        id: AGENT.into(),
        folder: mac.project(),
        title: None,
        updated_at: None,
        archived: false,
    }];
    let account = AccountId::new("machine-1");
    for (owner, session) in [("alice", Some(URI)), ("eve", None)] {
        let (owner, ids) = (OwnerId::new(owner), vec![AGENT.to_owned()]);
        let import = mac
            .host
            .import_chats(&owner, ProviderKind::Claude, &account, ids);
        let import = import.await.unwrap().remove(0);
        assert!(import.skipped.is_some());
        assert_eq!(import.session.as_deref(), session);
    }
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    assert!(mac.knows());
}

#[tokio::test]
async fn a_chat_that_may_only_read_stays_so() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    {
        let dispatcher = den.host.dispatcher();
        let mut core = dispatcher.lock();
        core.sessions.get_mut(URI).unwrap().extras.read_only = true;
    }
    change(&den, URI, |record| record.read_only = true);
    let mut there = mac.client().await;
    let mut offer = step(&mut here, "offer", json!({})).await.unwrap();
    // Without a word on it, or with one that is not known, nothing is taken.
    let chat = offer["manifest"]["chats"][0].as_object_mut().unwrap();
    assert_eq!(
        chat.remove("readOnly").or(chat.remove("read_only")),
        Some(json!(true))
    );
    receive(&mut there, &offer, &mac.uri_of())
        .await
        .unwrap_err();
    let cancel = json!({"move": offer["manifest"]["move"]});
    step(&mut here, "cancel", cancel).await.unwrap();

    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    let row = mac.store.0.lock().unwrap()[&SessionId::new("m1")].clone();
    assert!(row.read_only);
    let dispatcher = mac.host.dispatcher();
    assert!(dispatcher.lock().sessions[URI].extras.read_only);
}

/// A Labby that does not know them would not take the session.
#[tokio::test]
async fn an_agents_own_names_do_not_keep_a_session_here() {
    let den = Machine::new();
    let (mut here, _) = den.session().await;
    let names = json!({"model": {"choices": [], "names": {"large": {"value": "large-2026", "stale": false}}}});
    {
        let dispatcher = den.host.dispatcher();
        let mut core = dispatcher.lock();
        let entry = core.sessions.get_mut(URI).unwrap();
        entry.extras.own_names = serde_json::from_value(names).unwrap();
    }
    let offer = step(&mut here, "offer", json!({})).await.unwrap();
    assert_eq!(offer["extras"][0]["ownNames"], json!({}), "{offer}");
}

#[tokio::test]
async fn a_chat_that_only_read_here_before_comes_back_as_one() {
    let (den, mac) = (Machine::new(), Machine::new());
    let (mut here, _) = den.session().await;
    let mut there = mac.client().await;
    mac.store.5.lock().unwrap().insert(AGENT.to_owned());
    let id = copy(&mut here, &mut there, &mac.uri_of()).await;
    step(&mut here, "commit", id.clone()).await.unwrap();
    step(&mut there, "finish", id).await.unwrap();
    let row = mac.store.0.lock().unwrap()[&SessionId::new("m1")].clone();
    assert!(row.read_only);
    let dispatcher = mac.host.dispatcher();
    assert!(dispatcher.lock().sessions[URI].extras.read_only);
}

/// A move only asks where an account's agent keeps its chats, which is no reason
/// to keep a login that another Labby lends.
#[tokio::test]
async fn a_move_keeps_no_borrowed_login() {
    #[derive(Default)]
    struct Lent(Mutex<Vec<String>>, bool);
    impl Lent {
        fn note(&self, what: &str) {
            self.0.lock().unwrap().push(what.to_owned());
        }
    }
    impl AccountResolver for Lent {
        async fn runs_under(
            &self,
            _: &OwnerId,
            _: ProviderKind,
            requested: Option<&AccountId>,
        ) -> Option<AccountId> {
            Some(requested.cloned().unwrap_or(AccountId::new("lent")))
        }
        async fn resolve_to_look(
            &self,
            owner: &OwnerId,
            provider: ProviderKind,
            account: &AccountId,
        ) -> Result<AccountLaunch> {
            self.note("look");
            if self.1 {
                return Err(crate::AgentHostError::Unavailable("away".into()));
            }
            Accounts.resolve(owner, provider, Some(account)).await
        }
        fn look_over(&self, _: &OwnerId, account: &AccountId) {
            self.note(&format!("{account} over"));
        }
        async fn resolve(
            &self,
            owner: &OwnerId,
            provider: ProviderKind,
            requested: Option<&AccountId>,
        ) -> Result<AccountLaunch> {
            self.note("chat");
            Accounts.resolve(owner, provider, requested).await
        }
    }
    let alice = OwnerId::new("alice");
    for (away, calls) in [
        (false, vec!["look", "lent over"]),
        // Then as the start of a session does, which can fall back.
        (true, vec!["look", "lent over", "chat"]),
    ] {
        let accounts = Lent(Mutex::default(), away);
        let placed = super::super::moving::placed(&accounts, &alice, ProviderKind::Claude, None);
        assert!(placed.await.is_ok());
        assert_eq!(*accounts.0.lock().unwrap(), calls);
    }
}

/// Codex goes on with a chat only under the kind of login it began with.
#[tokio::test]
async fn a_codex_chat_arrives_only_under_its_kind_of_login() {
    for renewed_there in [true, false] {
        let (den, mac) = (Machine::new(), Machine::new());
        std::fs::write(den.rollout(FIRST), meta(None)).unwrap();
        let login = |machine: &Machine| {
            let home = machine
                .rollout(FIRST)
                .ancestors()
                .nth(5)
                .unwrap()
                .to_owned();
            home.join("access-token")
        };
        std::fs::write(login(if renewed_there { &mac } else { &den }), "x").unwrap();
        let (mut here, mut there) = (den.codex(FIRST).await, mac.client().await);
        let offer = step(&mut here, "offer", json!({})).await.unwrap();
        let why = receive(&mut there, &offer, &mac.uri_of()).await;
        let expected = if renewed_there {
            "pick another account there"
        } else {
            "pick one of those there"
        };
        assert!(why.unwrap_err().contains(expected));
        assert_eq!(waiting(&mac), 0);

        // The same kind on both sides.
        std::fs::write(login(&den), "x").unwrap();
        std::fs::write(login(&mac), "x").unwrap();
        let id = json!({"move": offer["manifest"]["move"]});
        step(&mut here, "cancel", id).await.unwrap();
        let id = copy(&mut here, &mut there, &mac.uri_of()).await;
        step(&mut here, "commit", id.clone()).await.unwrap();
        finish(&mut there, &id, FIRST).await.unwrap();
        assert!(mac.rollout(FIRST).exists() && !den.rollout(FIRST).exists());
    }
}
