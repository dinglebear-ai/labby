//! What clients hand to a session: sign-ins, plugins and tools. Each stays with
//! its owner, and with the client that lent it.

use super::*;
use crate::SignInSpec;
use crate::test_log::TestLog;

const S1: &str = "ahp-session:/s1";
const RESOURCE: &str = "https://models.example.com";
const TOKEN: &str = "made-up-token-1";

fn signs_in(host: &TestHost, required: bool) {
    let spec = json!({"resource": RESOURCE, "env": "MODEL_TOKEN", "required": required,
        "authorization_servers": ["https://login.example.com"], "scopes": ["models"]});
    let spec: SignInSpec = serde_json::from_value(spec).unwrap();
    host.set_sign_in(ProviderKind::Claude, spec);
}

async fn sign_in(client: &mut Client, more: Value) -> Value {
    let mut params = json!({"channel": "ahp-root://", "resource": RESOURCE, "token": TOKEN});
    for (key, value) in more.as_object().unwrap() {
        params[key] = value.clone();
    }
    client.call("authenticate", params).await
}

async fn create(client: &mut Client, uri: &str) -> Value {
    let params =
        json!({"channel": uri, "provider": "claude", "workingDirectories": ["file:///tmp/work"]});
    client.call("createSession", params).await
}

fn says(id: &str) -> Value {
    json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-25T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}}})
}

/// The environment each start gave, in order.
fn environments(provider: &Provider) -> Vec<String> {
    let calls = provider.calls().into_iter();
    calls.filter(|call| call.starts_with("env ")).collect()
}

async fn eventually(done: impl Fn() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(done(), "not in time");
}

async fn session(client: &mut Client, uri: &str) -> Value {
    let answer = client.call("subscribe", json!({"channel": uri})).await;
    answer["result"]["snapshot"]["state"].clone()
}

#[tokio::test]
async fn only_the_owner_of_a_sign_in_gets_an_agent_with_it() {
    let log = TestLog::start();
    let (host, _, provider, _) = host(Limits::default());
    signs_in(&host, true);
    let mut alice = Client::new(&host, "alice");
    let hello = alice.initialize("c1").await;
    let asked = &hello["result"]["snapshots"][0]["state"]["agents"];
    assert!(asked.to_string().contains(RESOURCE), "{hello}");
    let refused = create(&mut alice, S1).await;
    assert_eq!(refused["error"]["code"], -32007, "{refused}");
    assert_eq!(
        refused["error"]["data"]["resources"][0]["resource"], RESOURCE,
        "{refused}"
    );
    let signed = sign_in(&mut alice, json!({})).await;
    assert_eq!(signed["result"], json!({}), "{signed}");
    ready_session(&mut alice, S1).await;
    assert_eq!(
        environments(&provider),
        [format!("env s1 MODEL_TOKEN={TOKEN}")]
    );

    // Nobody else gets it: not with their own session, nor under this name.
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;
    let refused = create(&mut bob, "ahp-session:/s2").await;
    assert_eq!(refused["error"]["code"], -32007, "{refused}");
    sign_in(&mut bob, json!({"token": "made-up-token-2"})).await;
    ready_session(&mut bob, "ahp-session:/s2").await;
    assert_eq!(
        environments(&provider)[1..],
        ["env s2 MODEL_TOKEN=made-up-token-2"]
    );

    // Another resource's token is not taken.
    let other = sign_in(&mut alice, json!({"resource": "https://other.example.com"})).await;
    assert_eq!(other["error"]["code"], -32602, "{other}");
    assert!(!log.text().contains("made-up-token"), "{}", log.text());
}

#[tokio::test]
async fn a_changed_sign_in_reaches_the_agent_before_the_next_message() {
    let (host, _, provider, recorder) = host(Limits::default());
    signs_in(&host, true);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    sign_in(&mut alice, json!({})).await;
    let chat = ready_session(&mut alice, S1).await;
    alice.call("subscribe", json!({"channel": chat})).await;
    alice.dispatch(&chat, 1, says("t1")).await;
    eventually(|| recorder.0.lock().unwrap().len() == 1).await;
    assert_eq!(environments(&provider).len(), 1);

    sign_in(
        &mut alice,
        json!({"token": "made-up-token-2", "expiresIn": 3600}),
    )
    .await;
    alice.dispatch(&chat, 2, says("t2")).await;
    eventually(|| environments(&provider).len() == 2).await;
    assert_eq!(
        environments(&provider)[1],
        "env s1 MODEL_TOKEN=made-up-token-2"
    );
    eventually(|| recorder.0.lock().unwrap().len() == 2).await;

    // A required one that is taken back: the turn fails, and clients are asked.
    sign_in(&mut alice, json!({"token": ""})).await;
    alice.dispatch(&chat, 3, says("t3")).await;
    let asked = alice.wait(|m| m["method"] == "auth/required").await;
    assert_eq!(asked["params"]["resource"]["resource"], RESOURCE, "{asked}");
    assert_eq!(asked["params"]["reason"], "required", "{asked}");
    let ended = alice
        .wait(|m| action_of(m, "chat/error") || action_of(m, "chat/turnCancelled"))
        .await;
    assert!(ended.to_string().contains("needs a sign-in"), "{ended}");
    assert_eq!(environments(&provider).len(), 2);

    // Signing in again is all it takes.
    sign_in(&mut alice, json!({"token": "made-up-token-3"})).await;
    alice.dispatch(&chat, 4, says("t4")).await;
    eventually(|| environments(&provider).len() == 3).await;
    assert_eq!(
        environments(&provider)[2],
        "env s1 MODEL_TOKEN=made-up-token-3"
    );
}

#[tokio::test]
async fn an_optional_sign_in_is_not_waited_for() {
    let (host, _, provider, _) = host(Limits::default());
    signs_in(&host, false);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, S1).await;
    assert_eq!(environments(&provider), [""; 0]);
}

/// Sets a setting and returns why the host refused it, if it did.
async fn set(client: &mut Client, seq: i64, config: Value, replace: bool) -> Option<String> {
    let action = json!({"type": "root/configChanged", "config": config, "replace": replace});
    client.dispatch("ahp-root://", seq, action).await;
    let own = |m: &Value| m["params"]["origin"]["clientSeq"] == seq;
    let echo = client.wait(own).await;
    echo["params"]["rejectionReason"]
        .as_str()
        .map(str::to_owned)
}

#[tokio::test]
async fn a_setting_that_cannot_be_kept_goes_back() {
    let (host, ..) = host(Limits::default());
    let settings = json!({
        "schema": {"type": "object", "properties": {"fast": {"type": "boolean", "title": "Fast"}}},
        "values": {"fast": false}});
    let kept = Arc::new(Mutex::new(Vec::new()));
    let writes = Arc::clone(&kept);
    host.set_settings(serde_json::from_value(settings).unwrap(), move |change| {
        let mut writes = writes.lock().unwrap();
        writes.push(change.clone());
        if writes.len() == 2 {
            Err("disk full".to_owned())
        } else {
            Ok(())
        }
    });
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    assert_eq!(set(&mut alice, 1, json!({"fast": true}), false).await, None);
    for (seq, config, replace) in [
        (2, json!({"fast": "yes"}), false),
        (3, json!({"slow": true}), false),
        (4, json!({"fast/type": true}), false),
        (5, json!({}), true),
    ] {
        assert!(
            set(&mut alice, seq, config.clone(), replace)
                .await
                .is_some(),
            "{config}"
        );
    }
    assert_eq!(set(&mut alice, 6, json!({"fast": false}), true).await, None);
    let back = |m: &Value| {
        action_of(m, "root/configChanged") && m["params"].get("origin").is_none_or(Value::is_null)
    };
    let back = alice.wait(back).await;
    assert_eq!(
        back["params"]["action"]["config"],
        json!({"fast": true}),
        "{back}"
    );
    let changes = kept.lock().unwrap().clone();
    assert_eq!(json!(changes), json!([{"fast": true}, {"fast": false}]));
}

/// The second change comes while the first one, which fails, is under way.
#[tokio::test]
async fn a_setting_shows_as_it_is_after_a_change_that_failed() {
    let (host, ..) = host(Limits::default());
    let settings = json!({
        "schema": {"type": "object", "properties": {"fast": {"type": "boolean", "title": "Fast"}}},
        "values": {"fast": false}});
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (wait, tries) = (Mutex::new(wait), std::sync::atomic::AtomicU8::new(0));
    host.set_settings(serde_json::from_value(settings).unwrap(), move |_| {
        wait.lock().unwrap().recv().unwrap();
        let first = tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
        if first {
            Err("disk full".to_owned())
        } else {
            Ok(())
        }
    });
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    assert_eq!(set(&mut alice, 1, json!({"fast": true}), false).await, None);
    assert_eq!(set(&mut alice, 2, json!({"fast": true}), false).await, None);
    go.send(()).unwrap();
    go.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let root = session(&mut alice, "ahp-root://").await;
    assert_eq!(root["config"]["values"], json!({"fast": true}), "{root}");
}

/// A plugin's files as the client that has them serves them.
type Files = Vec<(&'static str, Value)>;

fn good() -> Files {
    let folder = |entries: Value| json!({"entries": entries});
    let file = |text: &str| json!({"data": text, "encoding": "utf-8"});
    vec![
        (
            "virtual://c1/p",
            folder(json!([
            {"name": ".plugin", "type": "directory"}, {"name": "skills", "type": "directory"}])),
        ),
        (
            "virtual://c1/p/.plugin",
            folder(json!([{"name": "plugin.json", "type": "file"}])),
        ),
        (
            "virtual://c1/p/.plugin/plugin.json",
            file("{\"name\": \"p\"}"),
        ),
        (
            "virtual://c1/p/skills",
            folder(json!([{"name": "a b", "type": "directory"}])),
        ),
        (
            "virtual://c1/p/skills/a%20b",
            folder(json!([{"name": "SKILL.md", "type": "file"}])),
        ),
        (
            "virtual://c1/p/skills/a%20b/SKILL.md",
            json!({"data": "aGk=", "encoding": "base64"}),
        ),
    ]
}

/// Answer the host's requests until the plugin is loaded or has failed.
async fn serve(client: &mut Client, files: &Files) -> Value {
    client.seen.clear();
    loop {
        let message = client.next().await;
        if let (Some(id), Some(_)) = (message["id"].as_str(), message["method"].as_str()) {
            let uri = message["params"]["uri"].as_str().unwrap();
            let found = files.iter().find(|(own, _)| *own == uri);
            let mut answer = json!({"jsonrpc": "2.0", "id": id});
            match found {
                Some((_, content)) => answer["result"] = content.clone(),
                None => answer["error"] = json!({"code": -32008, "message": "no such file"}),
            }
            client.send(answer).await;
        }
        let shown = &message["params"]["action"]["customization"];
        if action_of(&message, "session/customizationUpdated")
            && matches!(shown["load"]["kind"].as_str(), Some("loaded" | "error"))
        {
            return shown.clone();
        }
    }
}

fn brings(uri: &str) -> Value {
    json!({"type": "session/activeClientSet", "activeClient": {"clientId": "c1", "tools": [],
        "customizations": [{"type": "plugin", "id": "p", "uri": uri, "name": "P"}]}})
}

#[tokio::test]
async fn an_agent_starts_with_the_plugins_of_its_sessions_clients() {
    let root = tempfile::tempdir().unwrap();
    let (host, _, provider, _) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, S1).await;
    alice.call("subscribe", json!({"channel": chat})).await;
    // Another person's client of the same name is asked for nothing.
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;

    alice.dispatch(S1, 1, brings("virtual://c1/p")).await;
    let loaded = serve(&mut alice, &good()).await;
    assert_eq!(loaded["load"]["kind"], "loaded", "{loaded}");
    assert_eq!(loaded["children"][0]["name"], "a b", "{loaded}");
    let given = || {
        let calls = provider.calls().into_iter();
        let given = calls.filter(|call| call.starts_with("options s1"));
        given.collect::<Vec<_>>()
    };
    assert_eq!(given(), [""; 0], "the agent opens again only for a message");
    alice.dispatch(&chat, 2, says("t1")).await;
    eventually(|| given().len() == 1).await;
    let options: Value =
        serde_json::from_str(given()[0].strip_prefix("options s1 ").unwrap()).unwrap();
    let copy = std::path::PathBuf::from(options["plugins"][0]["path"].as_str().unwrap());
    assert!(copy.starts_with(root.path()), "{}", copy.display());
    let read = |file: &str| std::fs::read_to_string(copy.join(file)).unwrap();
    assert_eq!(read("skills/a b/SKILL.md"), "hi");
    assert_eq!(read(".claude-plugin/plugin.json"), "{\"name\": \"p\"}");
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;

    // Off for the next message, and its copy goes with the client.
    let off = json!({"type": "session/customizationToggled", "id": "p",
        "enablement": [{"kind": "session", "enabled": false}]});
    alice.dispatch(S1, 3, off).await;
    let starts = || {
        provider
            .calls()
            .iter()
            .filter(|call| call.starts_with("start s1"))
            .count()
    };
    let before = starts();
    alice.dispatch(&chat, 4, says("t2")).await;
    eventually(|| starts() == before + 1).await;
    assert_eq!(given().len(), 1);
    let left = json!({"type": "session/activeClientRemoved", "clientId": "c1"});
    alice.dispatch(S1, 5, left).await;
    eventually(|| !copy.exists()).await;
    assert!(
        session(&mut alice, S1).await["customizations"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    session(&mut bob, "ahp-root://").await;
    assert!(
        !bob.seen.iter().any(|m| m["method"] == "resourceList"),
        "{:?}",
        bob.seen
    );
}

#[tokio::test]
async fn a_plugin_that_cannot_be_copied_says_why_and_leaves_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (host, ..) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, S1).await;
    let entry = |name: &str| json!({"entries": [{"name": name, "type": "file"}]});
    let deep = json!({"entries": [{"name": "d", "type": "directory"}]});
    let mut nested: Files = vec![("virtual://c1/deep", deep.clone())];
    for uri in [
        "virtual://c1/deep/d",
        "virtual://c1/deep/d/d",
        "virtual://c1/deep/d/d/d",
        "virtual://c1/deep/d/d/d/d",
        "virtual://c1/deep/d/d/d/d/d",
        "virtual://c1/deep/d/d/d/d/d/d",
        "virtual://c1/deep/d/d/d/d/d/d/d",
    ] {
        nested.push((uri, deep.clone()));
    }
    let many: Vec<Value> = (0..600)
        .map(|n| json!({"name": format!("{n}"), "type": "directory"}))
        .collect();
    for (seq, (uri, files, why)) in [
        (
            "virtual://c1/up",
            vec![("virtual://c1/up", entry("../../escape"))],
            "no file name",
        ),
        (
            "virtual://c1/dots",
            vec![("virtual://c1/dots", entry(".."))],
            "no file name",
        ),
        ("virtual://c1/gone", vec![], "no such file"),
        ("virtual://c1/deep", nested, "folders in each other"),
        (
            "virtual://c1/many",
            vec![("virtual://c1/many", json!({"entries": many}))],
            "more than",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        alice
            .dispatch(S1, i64::try_from(seq).unwrap() + 1, brings(uri))
            .await;
        let shown = serve(&mut alice, &files).await;
        assert_eq!(shown["load"]["kind"], "error", "{uri}: {shown}");
        assert!(
            shown["load"]["message"].as_str().unwrap().contains(why),
            "{uri}: {shown}"
        );
    }
    let folder = root.path().join(".plugins");
    let left = || {
        let sessions = std::fs::read_dir(&folder).into_iter().flatten().flatten();
        let copies = sessions.flat_map(|one| std::fs::read_dir(one.path()).unwrap());
        copies.count()
    };
    eventually(|| left() == 0).await;
}

/// A client that brings another version while the host still reads the last one.
#[tokio::test]
async fn a_plugin_that_changes_while_it_is_copied_is_copied_again() {
    let root = tempfile::tempdir().unwrap();
    let (host, ..) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, S1).await;
    alice.dispatch(S1, 1, brings("virtual://c1/p")).await;
    let first = alice.wait(|m| m["method"] == "resourceList").await;
    alice.dispatch(S1, 2, brings("virtual://c1/p")).await;
    alice
        .wait(|m| m["params"]["origin"]["clientSeq"] == 2)
        .await;
    let empty = json!({"jsonrpc": "2.0", "id": first["id"], "result": {"entries": []}});
    alice.send(empty).await;
    let loaded = serve(&mut alice, &good()).await;
    assert_eq!(loaded["children"][0]["name"], "a b", "{loaded}");

    // One that failed is tried again as it is, and an MCP server's id is not
    // a plugin's to take.
    let versioned = |id: &str| {
        let mut one = brings("virtual://c1/q");
        one["activeClient"]["customizations"][0]["nonce"] = json!("1");
        one["activeClient"]["customizations"][0]["id"] = json!(id);
        one
    };
    alice.dispatch(S1, 3, versioned("q")).await;
    assert_eq!(serve(&mut alice, &vec![]).await["load"]["kind"], "error");
    let files = vec![("virtual://c1/q", json!({"entries": []}))];
    alice.dispatch(S1, 4, versioned("q")).await;
    assert_eq!(serve(&mut alice, &files).await["load"]["kind"], "loaded");
    alice.dispatch(S1, 5, versioned("mcp:labby")).await;
    let refused = alice
        .wait(|m| m["params"]["origin"]["clientSeq"] == 5)
        .await;
    assert!(
        refused["params"]["rejectionReason"].is_string(),
        "{refused}"
    );
}

/// A client that says nothing holds up neither a cancel nor a tool's result.
#[tokio::test]
async fn a_turn_can_be_stopped_while_a_plugin_is_copied() {
    let root = tempfile::tempdir().unwrap();
    let (host, _, _, recorder) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, S1).await;
    let mut hold = says("t1");
    hold["message"]["text"] = json!("hold");
    alice.dispatch(&chat, 1, hold).await;
    let heard = |what: &str| recorder.0.lock().unwrap().iter().any(|kind| kind == what);
    eventually(|| heard("chat/turnStarted")).await;
    alice.dispatch(S1, 2, brings("virtual://c1/p")).await;
    alice.wait(|m| m["method"] == "resourceList").await;
    let stop = json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1});
    alice.dispatch(&chat, 3, stop).await;
    eventually(|| heard("chat/turnCancelled")).await;
}

#[tokio::test]
async fn a_moved_chat_gets_what_the_clients_of_its_new_session_lend() {
    let root = tempfile::tempdir().unwrap();
    let (host, _, provider, _) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, S1).await;
    ready_session(&mut alice, "ahp-session:/s2").await;
    alice.dispatch(S1, 1, brings("virtual://c1/p")).await;
    serve(&mut alice, &good()).await;
    let made = alice
        .call(
            "createChat",
            json!({"channel": S1, "chat": "ahp-chat:/two"}),
        )
        .await;
    assert!(made.get("error").is_none(), "{made}");
    let given = provider
        .calls()
        .into_iter()
        .rfind(|call| call.starts_with("options "));
    let options: Value =
        serde_json::from_str(given.unwrap().splitn(3, ' ').nth(2).unwrap()).unwrap();
    let copy = std::path::PathBuf::from(options["plugins"][0]["path"].as_str().unwrap());
    let moved = json!({"channel": "ahp-chat:/two",
        "destination": {"kind": "session", "session": "ahp-session:/s2"}});
    let moved = alice.call("moveChat", moved).await;
    assert!(moved.get("error").is_none(), "{moved}");

    // Its agent still runs with the copy when the session it was in goes.
    alice.call("disposeSession", json!({"channel": S1})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(copy.exists());
    let before = provider.calls().len();
    alice.dispatch("ahp-chat:/two", 2, says("t1")).await;
    let fresh = || {
        let calls = provider.calls();
        let start = calls[before..]
            .iter()
            .any(|call| call.starts_with("start "));
        start
            && !calls[before..]
                .iter()
                .any(|call| call.starts_with("options "))
    };
    eventually(fresh).await;
}

/// A hook or a command of a plugin is often a script that is run as
/// a program.
#[cfg(unix)]
#[tokio::test]
async fn a_plugins_scripts_can_be_run() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().unwrap();
    let (host, ..) = host(Limits::default());
    host.set_session_workspaces(root.path().to_path_buf());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, S1).await;
    let files: Files = vec![
        (
            "virtual://c1/p",
            json!({"entries": [{"name": "check.sh", "type": "file"}]}),
        ),
        (
            "virtual://c1/p/check.sh",
            json!({"data": "#!/bin/sh\nexit 0\n", "encoding": "utf-8"}),
        ),
    ];
    alice.dispatch(S1, 1, brings("virtual://c1/p")).await;
    let loaded = serve(&mut alice, &files).await;
    assert_eq!(loaded["load"]["kind"], "loaded", "{loaded}");
    let copies = std::fs::read_dir(root.path().join(".plugins")).unwrap();
    let copy = copies.map(|copy| copy.unwrap().path()).next().unwrap();
    let mode = std::fs::metadata(copy.join("check.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o100, 0o100, "{mode:o}");
}
