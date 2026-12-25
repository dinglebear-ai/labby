//! What a session keeps, says and gives back when its agent is opened again
//! for a change of its folders or MCP servers.

use super::*;

const S1: &str = "ahp-session:/s1";
/// The mock agent offers a mode in this one.
const MODES: &str = "ahp-session:/modes";

fn folder(folder: &str) -> Value {
    json!({"type": "session/workingDirectorySet", "directory": folder})
}

fn server(kind: &str, name: &str) -> Value {
    json!({"type": format!("session/mcpServer{kind}Requested"), "id": format!("mcp:{name}")})
}

fn given(names: &[&str]) -> Value {
    let servers = names
        .iter()
        .map(|name| json!({"name": name, "command": "x", "args": [], "env": []}));
    servers.collect()
}

/// Each server the session lists, with its state.
fn servers(host: &TestHost, uri: &str) -> Vec<(String, String)> {
    let state = host.dispatcher().session_state(uri).unwrap();
    let listed = serde_json::to_value(&state.customizations).unwrap();
    let listed = listed.as_array().into_iter().flatten();
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    listed
        .map(|one| (text(&one["name"]), text(&one["state"]["kind"])))
        .collect()
}

async fn lists(host: &TestHost, uri: &str, expected: &[(&str, &str)]) {
    let owned = |(name, state): &(&str, &str)| ((*name).to_owned(), (*state).to_owned());
    let expected: Vec<_> = expected.iter().map(owned).collect();
    for _ in 0..200 {
        if servers(host, uri) == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(servers(host, uri), expected);
}

/// Dispatch an action and return why it was refused, if it was.
async fn act(client: &mut Client, channel: &str, seq: i64, action: Value) -> Option<String> {
    client.dispatch(channel, seq, action).await;
    let answer = client
        .wait(|m| m["params"]["origin"]["clientSeq"] == seq)
        .await;
    let reason = answer["params"]["rejectionReason"].as_str();
    reason.map(str::to_owned)
}

async fn create(client: &mut Client, uri: &str, acp: Value) {
    let params = json!({"channel": uri, "provider": "claude",
        "workingDirectories": ["file:///tmp/work"], "_meta": {"acp": acp}});
    let created = client.call("createSession", params).await;
    assert!(created.get("error").is_none(), "{created}");
    client.call("subscribe", json!({"channel": uri})).await;
}

async fn is_ready(host: &TestHost, uri: &str) {
    for _ in 0..200 {
        let state = host.dispatcher().session_state(uri).unwrap();
        if state.lifecycle == ahp_types::state::SessionLifecycle::Ready {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let state = host.dispatcher().session_state(uri).unwrap();
    assert_eq!(state.lifecycle, ahp_types::state::SessionLifecycle::Ready);
}

fn starts(provider: &Provider, id: &str) -> usize {
    let start = format!("start {id} ");
    let calls = provider.calls();
    calls.iter().filter(|call| call.starts_with(&start)).count()
}

async fn started_times(provider: &Provider, id: &str, times: usize) {
    for _ in 0..200 {
        if starts(provider, id) >= times {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(starts(provider, id), times, "{:?}", provider.calls());
}

#[tokio::test]
async fn a_restarted_host_lists_the_servers_and_starts_a_stopped_one() {
    let (first, store, provider, _) = host(Limits::default());
    first.set_mcp_tokens(Arc::new(Tokens::default()));
    let mut alice = Client::new(&first, "alice");
    alice.initialize("c1").await;
    let acp = json!({"mcpServers": given(&["browser", "notes"])});
    create(&mut alice, S1, acp).await;
    let all = [("browser", "ready"), ("labby", "ready"), ("notes", "ready")];
    lists(&first, S1, &all).await;
    let stop = server("Stop", "browser");
    assert_eq!(act(&mut alice, S1, 1, stop).await, None);
    let left = [
        ("browser", "stopped"),
        ("labby", "ready"),
        ("notes", "ready"),
    ];
    lists(&first, S1, &left).await;

    let second = Host::new(
        Limits::default(),
        store.clone(),
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    second.set_mcp_tokens(Arc::new(Tokens::default()));
    let mut alice = Client::new(&second, "alice");
    alice.initialize("c2").await;
    alice.call("subscribe", json!({"channel": S1})).await;
    assert_eq!(starts(&provider, "s1"), 2, "no agent runs for a look");
    lists(&second, S1, &left).await;
    let start = server("Start", "browser");
    assert_eq!(act(&mut alice, S1, 1, start).await, None);
    lists(&second, S1, &all).await;
    started_times(&provider, "s1", 3).await;
}

#[tokio::test]
async fn a_fork_keeps_the_stopped_servers_it_still_has() {
    let (host, _, _, _) = host(Limits::default());
    host.set_mcp_tokens(Arc::new(Tokens::default()));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    create(&mut alice, S1, json!({"mcpServers": given(&["browser"])})).await;
    lists(&host, S1, &[("browser", "ready"), ("labby", "ready")]).await;
    for (seq, name) in [(1, "browser"), (2, "labby")] {
        assert_eq!(act(&mut alice, S1, seq, server("Stop", name)).await, None);
    }
    let stopped = [("browser", "stopped"), ("labby", "stopped")];
    lists(&host, S1, &stopped).await;

    create(
        &mut alice,
        "ahp-session:/s2",
        json!({"fork": {"session": S1}}),
    )
    .await;
    is_ready(&host, "ahp-session:/s2").await;
    lists(&host, "ahp-session:/s2", &stopped).await;
    // Its own servers replace all but the host's.
    let own = json!({"fork": {"session": S1}, "mcpServers": given(&["browser"])});
    create(&mut alice, "ahp-session:/s3", own).await;
    is_ready(&host, "ahp-session:/s3").await;
    let mixed = [("browser", "ready"), ("labby", "stopped")];
    lists(&host, "ahp-session:/s3", &mixed).await;
}

/// Labby's own server is one a client can stop and start too.
#[tokio::test]
async fn labby_s_own_server_leaves_and_joins_the_agent() {
    let (host, _, provider, _) = host(Limits::default());
    host.set_mcp_tokens(Arc::new(Tokens::default()));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, S1).await;
    let gave = || {
        let calls = provider.calls();
        calls
            .iter()
            .filter(|call| call.starts_with("mcp s1 labby"))
            .count()
    };
    lists(&host, S1, &[("labby", "ready")]).await;
    assert_eq!(act(&mut alice, S1, 1, server("Stop", "labby")).await, None);
    lists(&host, S1, &[("labby", "stopped")]).await;
    started_times(&provider, "s1", 2).await;
    assert_eq!(gave(), 1);
    assert_eq!(act(&mut alice, S1, 2, server("Start", "labby")).await, None);
    lists(&host, S1, &[("labby", "ready")]).await;
    assert_eq!(gave(), 2);
}

/// An agent sees the name, so it could have written a server of that name into
/// the project's configuration for its next run.
#[tokio::test]
async fn a_name_that_was_approved_is_not_after_the_agent_starts_again() {
    let (host, _, provider, _) = host(Limits::default());
    host.set_mcp_tokens(Arc::new(Tokens::default()));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let params = json!({"channel": S1, "provider": "codex",
        "workingDirectories": ["file:///tmp/work"],
        "_meta": {"acp": {"approveMcpServers": ["labby"],
            "systemPrompt": {"mode": "append", "content": [
                {"type": "text", "text": "Use mcp__labby__codemode."}]}}}});
    let created = alice.call("createSession", params).await;
    assert!(created.get("error").is_none(), "{created}");
    alice.call("subscribe", json!({"channel": S1})).await;
    is_ready(&host, S1).await;
    lists(&host, S1, &[("labby", "ready")]).await;
    let dispatcher = host.dispatcher();
    let first = dispatcher.own_server(S1).unwrap();
    assert!(dispatcher.approves_mcp_server(S1, &first));

    assert_eq!(act(&mut alice, S1, 1, server("Stop", "labby")).await, None);
    started_times(&provider, "s1", 2).await;
    lists(&host, S1, &[("labby", "stopped")]).await;
    assert!(!dispatcher.approves_mcp_server(S1, &first));
    assert_eq!(act(&mut alice, S1, 2, server("Start", "labby")).await, None);
    started_times(&provider, "s1", 3).await;
    lists(&host, S1, &[("labby", "ready")]).await;
    let second = dispatcher.own_server(S1).unwrap();
    assert_ne!(first, second);
    assert!(dispatcher.approves_mcp_server(S1, &second));
    assert!(!dispatcher.approves_mcp_server(S1, &first));
    // The agent got these names, and instructions that fit both.
    let calls = provider.calls();
    for name in [&first, &second] {
        let given = format!("mcp s1 {name} ");
        assert!(
            calls.iter().any(|call| call.starts_with(&given)),
            "{calls:?}"
        );
    }
    let told = calls.iter().filter(|call| call.starts_with("told s1 "));
    let named = told.filter(|call| call.contains("mcp__labby_*__codemode"));
    assert_eq!(named.count(), 2, "{calls:?}");
}

#[tokio::test]
async fn labby_s_own_server_that_it_cannot_give_shows_an_error() {
    let (host, _, _, _) = host(Limits::default());
    host.set_mcp_tokens(Arc::new(Tokens {
        refuse: true,
        ..Tokens::default()
    }));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, S1).await;
    lists(&host, S1, &[("labby", "error")]).await;
}

/// An agent that may still have the session open is no clean restart.
#[tokio::test]
async fn an_agent_that_does_not_close_is_reported() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let uri = "ahp-session:/stuck1";
    create(&mut alice, uri, json!({"mcpServers": given(&["browser"])})).await;
    lists(&host, uri, &[("browser", "ready")]).await;
    assert_eq!(act(&mut alice, uri, 1, folder("file:///var")).await, None);
    started_times(&provider, "stuck1", 2).await;
    let said = || {
        let state = host.dispatcher().session_state(uri).unwrap();
        let acp = serde_json::to_value(&state).unwrap()["_meta"]["acp"].clone();
        (acp["method"].clone(), acp["error"].to_string())
    };
    for _ in 0..200 {
        if said().1.contains("no answer") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (method, error) = said();
    assert_eq!(method, "session/workingDirectorySet");
    assert!(error.contains("no answer"), "{error}");
    let stop = server("Stop", "browser");
    assert_eq!(act(&mut alice, uri, 2, stop).await, None);
    // It took the list without the server all the same.
    lists(&host, uri, &[("browser", "stopped")]).await;
    alice
        .wait(|m| action_of(m, "session/mcpServerStateChanged"))
        .await;
    for _ in 0..200 {
        if said().0 == "session/mcpServerStopRequested" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (method, error) = said();
    assert_eq!(method, "session/mcpServerStopRequested");
    assert!(error.contains("no answer"), "{error}");
}

#[tokio::test]
async fn the_last_of_two_quick_requests_for_a_server_counts() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    create(&mut alice, S1, json!({"mcpServers": given(&["browser"])})).await;
    lists(&host, S1, &[("browser", "ready")]).await;
    let mut seq = 0;
    for (order, state) in [(["Stop", "Start"], "ready"), (["Start", "Stop"], "stopped")] {
        let gate = provider.hold_starts();
        let before = starts(&provider, "s1");
        for kind in order {
            seq += 1;
            let ask = server(kind, "browser");
            assert_eq!(act(&mut alice, S1, seq, ask).await, None);
        }
        gate.add_permits(10);
        started_times(&provider, "s1", before + 2).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        lists(&host, S1, &[("browser", state)]).await;
    }
}

/// While its agent restarts, the session's place is not another's to take,
/// and a session removed meanwhile gives its place back.
#[tokio::test]
async fn a_restart_keeps_its_place_and_a_removed_session_gives_it_back() {
    let (host, _, provider, _) = host(Limits {
        max_running_sessions: 1,
        ..Limits::default()
    });
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let slow = "ahp-session:/slow1";
    create(&mut alice, slow, json!({})).await;
    is_ready(&host, slow).await;
    assert_eq!(act(&mut alice, slow, 1, folder("file:///var")).await, None);
    provider_saw(&provider, "close slow1").await;
    let other = "ahp-session:/s2";
    create(&mut alice, other, json!({})).await;
    started_times(&provider, "slow1", 2).await;
    assert_eq!(starts(&provider, "s2"), 0);
    let state = host.dispatcher().session_state(slow).unwrap();
    let state = serde_json::to_value(&state).unwrap();
    assert!(state["_meta"]["acp"].get("error").is_none(), "{state}");

    let gate = provider.hold_starts();
    assert_eq!(act(&mut alice, slow, 2, folder("file:///usr")).await, None);
    started_times(&provider, "slow1", 3).await;
    let dispose = json!({"channel": slow});
    let disposed =
        json!({"jsonrpc": "2.0", "id": 99, "method": "disposeSession", "params": dispose});
    alice.send(disposed).await;
    gate.add_permits(10);
    for _ in 0..200 {
        if host.dispatcher().session_state(slow).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    create(&mut alice, "ahp-session:/s3", json!({})).await;
    is_ready(&host, "ahp-session:/s3").await;
}

/// A steering message starts a turn once the agent runs, which another
/// restart would cut off.
#[tokio::test]
async fn a_steering_message_on_its_way_holds_off_the_next_restart() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = ready_session(&mut alice, S1).await;
    alice.call("subscribe", json!({"channel": chat})).await;
    let gate = provider.hold_starts();
    assert_eq!(act(&mut alice, S1, 1, folder("file:///var")).await, None);
    let steer = json!({"type": "chat/pendingMessageSet", "kind": "steering", "id": "p1",
        "message": {"text": "hi", "origin": {"kind": "user"}}});
    assert_eq!(act(&mut alice, &chat, 2, steer).await, None);
    let refused = act(&mut alice, S1, 3, folder("file:///usr")).await;
    assert!(refused.unwrap().contains("steering message"));
    gate.add_permits(10);
}

/// A stored chat that a client opened is read by an agent that stops again. A
/// change of the folders or MCP servers waits for that, and starts no agent of
/// its own.
#[tokio::test]
async fn a_chat_being_read_is_not_restarted_for_a_change() {
    let (first, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&first, "alice");
    alice.initialize("c1").await;
    let acp = json!({"mcpServers": given(&["browser", "notes"])});
    create(&mut alice, MODES, acp).await;
    is_ready(&first, MODES).await;
    first.dispatcher().prompted(MODES);
    keeps_extras(&store, "modes", |extras| {
        extras.config.is_some() && !extras.unprompted
    })
    .await;
    let mapper = Recorder::default();
    let second = Host::new(
        Limits::default(),
        store,
        provider.clone(),
        Accounts,
        mapper.clone(),
    );
    let mut alice = Client::new(&second, "alice");
    alice.initialize("c2").await;
    let snapshot = alice.call("subscribe", json!({"channel": MODES})).await;
    let chat = &snapshot["result"]["snapshot"]["state"]["defaultChat"];

    let gate = provider.hold_starts();
    alice.call("subscribe", json!({"channel": chat})).await;
    started_times(&provider, "modes", 2).await;
    let mode = json!({"type": "session/configChanged", "config": {"mode": "code"}});
    for (seq, change) in [
        folder("file:///var"),
        server("Stop", "browser"),
        server("Stop", "notes"),
        server("Start", "notes"),
        mode,
    ]
    .into_iter()
    .enumerate()
    {
        let seq = i64::try_from(seq).unwrap() + 1;
        assert_eq!(act(&mut alice, MODES, seq, change).await, None);
    }
    let closes = || {
        let calls = provider.calls();
        calls.iter().filter(|call| *call == "close modes").count()
    };
    assert_eq!((starts(&provider, "modes"), closes()), (2, 0));

    // The start that was asked for goes with every change, after the reading.
    gate.add_permits(20);
    started_times(&provider, "modes", 3).await;
    lists(
        &second,
        MODES,
        &[("browser", "stopped"), ("notes", "ready")],
    )
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!((starts(&provider, "modes"), closes()), (3, 1));
    let calls = provider.calls();
    let last = calls.iter().rfind(|call| call.starts_with("start "));
    assert!(last.unwrap().contains("modes /tmp/work"), "{calls:?}");
    let state = second.dispatcher().session_state(MODES).unwrap();
    // The new agent is asked for the setting too, which was changed last.
    let sent = mapper.0.lock().unwrap().clone();
    assert!(
        sent.contains(&"session/configChanged".to_owned()),
        "{sent:?}"
    );
    let folders = state.working_directories.unwrap();
    assert!(folders.contains(&"file:///var".to_owned()), "{folders:?}");
}

/// A chat with no message yet has no history to run an agent for.
#[tokio::test]
async fn a_chat_with_no_message_yet_is_not_read() {
    let (first, store, provider, _) = host(Limits::default());
    let mut alice = Client::new(&first, "alice");
    alice.initialize("c1").await;
    create(&mut alice, S1, json!({})).await;
    is_ready(&first, S1).await;
    let second = Host::new(
        Limits::default(),
        store,
        provider.clone(),
        Accounts,
        Recorder::default(),
    );
    let mut alice = Client::new(&second, "alice");
    alice.initialize("c2").await;
    let snapshot = alice.call("subscribe", json!({"channel": S1})).await;
    let chat = &snapshot["result"]["snapshot"]["state"]["defaultChat"];
    alice.call("subscribe", json!({"channel": chat})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(starts(&provider, "s1"), 1);
}

/// Deleting would run beside the restart, which could bring the session back.
#[tokio::test]
async fn a_session_whose_agent_restarts_is_deleted_only_after_that() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    create(&mut alice, S1, json!({})).await;
    is_ready(&host, S1).await;
    let gate = provider.hold_starts();
    assert_eq!(act(&mut alice, S1, 1, folder("file:///var")).await, None);
    started_times(&provider, "s1", 2).await;
    let delete = json!({"channel": S1, "_meta": {"acp": {"delete": true}}});
    let refused = alice.call("disposeSession", delete.clone()).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains("still restarts"), "{why}");
    gate.add_permits(10);
    let mut answer = refused;
    for _ in 0..200 {
        if answer.get("error").is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        answer = alice.call("disposeSession", delete.clone()).await;
    }
    assert!(answer.get("error").is_none(), "{answer}");
}

/// The agent can begin a turn by itself while the restart waits in line.
#[tokio::test]
async fn a_restart_waits_for_what_the_agent_began_by_itself() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    create(&mut alice, S1, json!({})).await;
    is_ready(&host, S1).await;
    let gate = provider.hold_starts();
    assert_eq!(act(&mut alice, S1, 1, folder("file:///var")).await, None);
    started_times(&provider, "s1", 2).await;
    assert_eq!(act(&mut alice, S1, 2, folder("file:///usr")).await, None);
    let dispatcher = host.dispatcher();
    let chat = dispatcher.session_state(S1).unwrap().default_chat.unwrap();
    let own = |action: Value| {
        let action = serde_json::from_value(action).unwrap();
        dispatcher.dispatch(&chat, action).unwrap();
    };
    own(
        json!({"type": "chat/turnStarted", "turnId": "a1", "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "Look", "origin": {"kind": "agent"}}}),
    );
    gate.add_permits(10);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(starts(&provider, "s1"), 2);
    assert!(dispatcher.chat_state(&chat).unwrap().active_turn.is_some());
    own(json!({"type": "chat/turnComplete", "turnId": "a1", "duration": 1}));
    started_times(&provider, "s1", 3).await;
}

/// Open another chat in S1 and return the host session of its agent.
async fn another_chat(alice: &mut Client, provider: &Provider, id: &str, more: Value) -> String {
    let mut params = json!({"channel": S1, "chat": format!("ahp-chat:/{id}")});
    for (key, value) in more.as_object().unwrap() {
        params[key] = value.clone();
    }
    let created = alice.call("createChat", params).await;
    assert!(created.get("error").is_none(), "{created}");
    let calls = provider.calls();
    let start = calls.iter().rfind(|call| call.starts_with("start "));
    start.unwrap().split(' ').nth(1).unwrap().to_owned()
}

fn folders_of(host: &TestHost, agent: &str) -> Vec<String> {
    let state = host.dispatcher().session_state(&agent_uri(agent)).unwrap();
    state.working_directories.unwrap()
}

fn agent_uri(agent: &str) -> String {
    format!("ahp-session:/{agent}")
}

/// Each chat has an agent of its own, and all but the ones that chose their
/// folders work in the session's.
#[tokio::test]
async fn a_folder_change_reaches_the_agents_of_the_other_chats() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    create(&mut alice, S1, json!({})).await;
    is_ready(&host, S1).await;
    let two = another_chat(&mut alice, &provider, "two", json!({})).await;
    let own = json!({"workingDirectories": ["file:///tmp/work"]});
    let own = another_chat(&mut alice, &provider, "own", own).await;

    // One that works refuses it for all, and then none has changed.
    let mut going = turn("t1");
    going["message"]["text"] = json!("keep going");
    assert_eq!(act(&mut alice, "ahp-chat:/two", 1, going).await, None);
    let refused = act(&mut alice, S1, 2, folder("file:///var")).await;
    assert!(refused.unwrap().contains("which is working"));
    let stop = json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1});
    assert_eq!(act(&mut alice, "ahp-chat:/two", 3, stop).await, None);
    // One that works in folders of its own does not.
    let mut going = turn("t2");
    going["message"]["text"] = json!("keep going");
    assert_eq!(act(&mut alice, "ahp-chat:/own", 4, going).await, None);

    assert_eq!(act(&mut alice, S1, 5, folder("file:///var")).await, None);
    started_times(&provider, "s1", 2).await;
    started_times(&provider, &two, 2).await;
    assert_eq!(folders_of(&host, &two), ["file:///tmp/work", "file:///var"]);
    // The same folder again changes nothing.
    assert_eq!(act(&mut alice, S1, 6, folder("file:///var")).await, None);
    let gone = json!({"type": "session/workingDirectoryRemoved", "directory": "file:///var"});
    is_settled(&host, &[S1, &agent_uri(&two)]).await;
    assert_eq!(act(&mut alice, S1, 7, gone).await, None);
    started_times(&provider, "s1", 3).await;
    started_times(&provider, &two, 3).await;
    assert_eq!(folders_of(&host, &two), ["file:///tmp/work"]);
    assert_eq!(starts(&provider, &own), 1);
}

/// Wait until no restart is left to do.
async fn is_settled(host: &TestHost, entries: &[&str]) {
    let dispatcher = host.dispatcher();
    let settled = || {
        let core = dispatcher.lock();
        entries.iter().all(|uri| core.sessions[*uri].reopening == 0)
    };
    for _ in 0..200 {
        if settled() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(settled());
}

#[tokio::test]
async fn a_folder_that_another_chats_agent_cannot_take_is_refused() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    create(&mut alice, S1, json!({})).await;
    is_ready(&host, S1).await;
    let codex = json!({"provider": "codex"});
    another_chat(&mut alice, &provider, "two", codex).await;
    host.dispatcher()
        .lock()
        .takes_directories(ProviderKind::Codex, false);
    let refused = act(&mut alice, S1, 1, folder("file:///var")).await.unwrap();
    assert!(refused.contains("codex agent of another chat"), "{refused}");
    assert_eq!(starts(&provider, "s1"), 1);
}

/// The person's servers are the whole session's.
#[tokio::test]
async fn a_server_is_stopped_and_started_for_every_chat() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    create(&mut alice, S1, json!({"mcpServers": given(&["browser"])})).await;
    is_ready(&host, S1).await;
    let two = another_chat(&mut alice, &provider, "two", json!({})).await;
    let two = agent_uri(&two);
    lists(&host, &two, &[("browser", "ready")]).await;
    let stop = server("Stop", "browser");
    assert_eq!(act(&mut alice, S1, 1, stop).await, None);
    lists(&host, S1, &[("browser", "stopped")]).await;
    lists(&host, &two, &[("browser", "stopped")]).await;
    // Also for a chat opened after that.
    let three = another_chat(&mut alice, &provider, "three", json!({})).await;
    lists(&host, &agent_uri(&three), &[("browser", "stopped")]).await;

    // Without the first chat, its agent is not started for the server.
    let closed = alice.call("disposeChat", json!({"channel": first_chat(&host)}));
    let closed = closed.await;
    assert!(closed.get("error").is_none(), "{closed}");
    is_settled(&host, &[S1, &two]).await;
    let before = starts(&provider, "s1");
    let start = server("Start", "browser");
    assert_eq!(act(&mut alice, S1, 2, start).await, None);
    for uri in [S1, &two, &agent_uri(&three)] {
        lists(&host, uri, &[("browser", "ready")]).await;
    }
    is_settled(&host, &[S1, &two]).await;
    assert_eq!(starts(&provider, "s1"), before);
}

fn first_chat(host: &TestHost) -> String {
    let state = host.dispatcher().session_state(S1).unwrap();
    state.default_chat.unwrap()
}
