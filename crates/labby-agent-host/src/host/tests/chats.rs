//! Several chats in one session: each runs its own agent, and only the session
//! that shows it says so.

use super::*;

const S1: &str = "ahp-session:/s1";
const INVALID_PARAMS: i64 = -32602;

/// A host, its first client and session `s1` with its default chat.
struct Rig {
    host: TestHost,
    store: Store,
    provider: Provider,
    recorder: Recorder,
    alice: Client,
    first: String,
}

async fn rig(limits: Limits) -> Rig {
    let (host, store, provider, recorder) = host(limits);
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let first = ready_session(&mut alice, S1).await;
    Rig {
        host,
        store,
        provider,
        recorder,
        alice,
        first,
    }
}

async fn create(client: &mut Client, session: &str, chat: &str, more: Value) -> Value {
    let mut params = json!({"channel": session, "chat": chat});
    for (key, value) in more.as_object().unwrap() {
        params[key] = value.clone();
    }
    client.call("createChat", params).await
}

async fn created(client: &mut Client, session: &str, chat: &str, more: Value) {
    let answer = create(client, session, chat, more).await;
    assert!(answer.get("error").is_none(), "{answer}");
}

async fn state(client: &mut Client, uri: &str) -> Value {
    let answer = client.call("subscribe", json!({"channel": uri})).await;
    assert!(answer.get("error").is_none(), "{answer}");
    answer["result"]["snapshot"]["state"].clone()
}

async fn catalog(client: &mut Client, session: &str) -> Vec<String> {
    state(client, session).await["chats"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chat| chat["resource"].as_str().unwrap().to_owned())
        .collect()
}

async fn listed(client: &mut Client) -> Vec<Value> {
    let answer = client
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    answer["result"]["items"].as_array().unwrap().clone()
}

fn says(id: &str, text: &str) -> Value {
    let mut start = turn(id);
    start["message"]["text"] = json!(text);
    start
}

/// Send a message that ends at once, and wait for that.
async fn ask(client: &mut Client, chat: &str, seq: i64, id: &str, text: &str) {
    client.call("subscribe", json!({"channel": chat})).await;
    client.dispatch(chat, seq, says(id, text)).await;
    client
        .wait(|m| action_of(m, "chat/turnComplete") && m["params"]["action"]["turnId"] == id)
        .await;
}

/// The host session that runs the agent of the chat created last.
fn last_agent(provider: &Provider) -> String {
    let calls = provider.calls();
    let start = calls.iter().rfind(|call| call.starts_with("start "));
    start
        .and_then(|call| call.split(' ').nth(1))
        .unwrap()
        .to_owned()
}

fn count(provider: &Provider, start: &str) -> usize {
    let calls = provider.calls();
    calls.iter().filter(|call| call.starts_with(start)).count()
}

fn restarted(rig: &Rig) -> TestHost {
    Host::new(
        Limits::default(),
        rig.store.clone(),
        rig.provider.clone(),
        Accounts,
        Recorder::default(),
    )
}

#[tokio::test]
async fn a_second_chat_runs_beside_the_first() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    let root = state(alice, "ahp-root://").await;
    for agent in root["agents"].as_array().unwrap() {
        let many = &agent["capabilities"]["multipleChats"];
        assert_eq!(*many, json!({"fork": true, "sideChat": true}), "{agent}");
    }
    let more = json!({"title": "Second"});
    created(alice, S1, "ahp-chat:/two", more).await;
    assert_eq!(count(&rig.provider, "start "), 2);
    // The session lists it before the answer.
    let added = alice
        .seen
        .iter()
        .find(|m| action_of(m, "session/chatAdded"))
        .expect("the chat is announced first");
    let summary = &added["params"]["action"]["summary"];
    assert_eq!(added["params"]["channel"], S1);
    assert_eq!(summary["title"], "Second");
    assert_eq!(summary["movable"], true);
    assert_eq!(summary["origin"], json!({"kind": "user"}));
    assert!(summary.get("provider").is_none(), "{summary}");
    assert_eq!(catalog(alice, S1).await, [&rig.first, "ahp-chat:/two"]);
    assert_eq!(state(alice, S1).await["defaultChat"], rig.first);
    // The agent is told the title.
    let agent = last_agent(&rig.provider);
    provider_saw(&rig.provider, &format!("title acp-{agent} Second default")).await;

    // Its messages go to its own agent, and both chats can work at once.
    alice.call("subscribe", json!({"channel": rig.first})).await;
    alice
        .dispatch(&rig.first, 1, says("t1", "keep going"))
        .await;
    alice.wait(|m| action_of(m, "chat/turnStarted")).await;
    ask(alice, "ahp-chat:/two", 2, "t2", "hi").await;
    let two = state(alice, "ahp-chat:/two").await;
    assert_eq!(two["turns"].as_array().unwrap().len(), 1);
    assert_eq!(state(alice, &rig.first).await["activeTurn"]["id"], "t1");

    // What runs it is not a session anyone sees.
    let sessions = listed(alice).await;
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(sessions[0]["chats"].as_array().unwrap().len(), 2);
    let hidden = format!("ahp-session:/{agent}");
    let answer = alice.call("subscribe", json!({"channel": hidden})).await;
    assert!(answer.get("error").is_some(), "{answer}");
    assert!(!alice.seen.iter().any(|m| {
        m["method"].as_str().is_some_and(|m| m.starts_with("root/"))
            && m.to_string().contains(&agent)
    }));
}

#[tokio::test]
async fn a_chat_whose_agent_does_not_start_is_refused_and_leaves_nothing() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    rig.provider.fail_next_start();
    let refused = create(alice, S1, "ahp-chat:/two", json!({})).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains("adapter refused"), "{why}");
    assert_eq!(catalog(alice, S1).await, [rig.first.as_str()]);
    let agent = last_agent(&rig.provider);
    provider_saw(&rig.provider, &format!("forget {agent}")).await;
    assert_eq!(rig.store.0.lock().unwrap().len(), 1);
    // The name is free again.
    created(alice, S1, "ahp-chat:/two", json!({})).await;
}

#[tokio::test]
async fn a_chat_still_starting_is_seen_by_nobody_and_goes_with_its_session() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    let gate = rig.provider.hold_starts();
    alice
        .send(json!({"jsonrpc": "2.0", "id": 900, "method": "createChat",
            "params": {"channel": S1, "chat": "ahp-chat:/two"}}))
        .await;
    while count(&rig.provider, "start ") < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The client's other messages do not wait for it.
    let early = alice
        .call("subscribe", json!({"channel": "ahp-chat:/two"}))
        .await;
    assert!(early.get("error").is_some(), "{early}");
    let taken = create(alice, S1, "ahp-chat:/two", json!({})).await;
    assert!(taken.get("error").is_some(), "{taken}");
    alice.call("disposeSession", json!({"channel": S1})).await;
    gate.add_permits(4);
    let answer = alice.wait(|m| m["id"] == 900).await;
    assert!(answer.get("error").is_some(), "{answer}");
    let agent = last_agent(&rig.provider);
    provider_saw(&rig.provider, &format!("close {agent}")).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(rig.store.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn chats_that_make_no_sense_are_refused_and_start_nothing() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    let alice = &mut rig.alice;
    let mut bob = Client::new(&rig.host, "bob");
    bob.initialize("c1").await;
    let hidden = create(&mut bob, S1, "ahp-chat:/two", json!({})).await;
    assert_eq!(hidden["error"]["code"], -32001, "{hidden}");
    for (session, chat, more, why) in [
        ("ahp-session:/no", "ahp-chat:/x", json!({}), "not found"),
        (S1, "ahp-session:/x", json!({}), "ahp-chat"),
        (S1, first.as_str(), json!({}), "already exists"),
        (S1, "ahp-chat:/x", json!({"provider": "nope"}), "nope"),
        (
            S1,
            "ahp-chat:/x",
            json!({"workingDirectories": ["file:///etc"]}),
            "working director",
        ),
        (
            S1,
            "ahp-chat:/x",
            json!({"source": {"kind": "odd", "chat": first, "turnId": "t"}}),
            "source",
        ),
    ] {
        let answer = create(alice, session, chat, more).await;
        let said = answer["error"]["message"].as_str().unwrap();
        assert!(said.contains(why), "{why}: {said}");
    }
    let odd = create(alice, S1, "ahp-chat:/x", json!({"provider": "nope"})).await;
    assert_eq!(odd["error"]["code"], INVALID_PARAMS);
    assert_eq!(count(&rig.provider, "start "), 1);
}

#[tokio::test]
async fn a_chat_can_run_another_agent() {
    let mut rig = rig(Limits::default()).await;
    let mut other = Client::new(&rig.host, "alice");
    let hello = other.initialize("c2").await;
    assert_eq!(hello["result"]["multipleChatProviders"], json!({}));
    let alice = &mut rig.alice;
    created(alice, S1, "ahp-chat:/two", json!({"provider": "codex"})).await;
    assert_eq!(state(alice, "ahp-chat:/two").await["provider"], "codex");
    let chats = state(alice, S1).await["chats"].clone();
    assert_eq!(chats[1]["provider"], "codex");
    let agent = SessionId::new(last_agent(&rig.provider));
    let stored = rig.store.0.lock().unwrap()[&agent].clone();
    assert_eq!(stored.provider, ProviderKind::Codex);
    // A copy goes on with the agent that has the history.
    ask(alice, &rig.first, 1, "t1", "hi").await;
    let source = json!({"kind": "sideChat", "chat": rig.first, "turnId": "t1"});
    let wrong = json!({"provider": "codex", "source": source});
    let refused = create(alice, S1, "ahp-chat:/three", wrong).await;
    assert_eq!(refused["error"]["code"], INVALID_PARAMS, "{refused}");
}

#[tokio::test]
async fn a_first_message_goes_out_as_the_chat_opens() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    let message = json!({"text": "begin", "origin": {"kind": "user"}});
    created(
        alice,
        S1,
        "ahp-chat:/two",
        json!({"initialMessage": message, "workingDirectories": ["file:///tmp/work"]}),
    )
    .await;
    let mut chat = state(alice, "ahp-chat:/two").await;
    assert_eq!(chat["workingDirectories"], json!(["file:///tmp/work"]));
    for _ in 0..100 {
        if chat["turns"].as_array().unwrap().len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        chat = state(alice, "ahp-chat:/two").await;
    }
    assert_eq!(chat["turns"][0]["message"]["text"], "begin");
    assert_eq!(chat["turns"][0]["state"], "complete");
}

#[tokio::test]
async fn a_fork_copies_the_agents_own_history() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    let alice = &mut rig.alice;
    ask(alice, &first, 1, "t1", "one").await;
    ask(alice, &first, 2, "t2", "two").await;
    let fork = |turn: &str| json!({"source": {"kind": "fork", "chat": first, "turnId": turn}});

    // An agent without cursors copies all it has, which ends at the last turn.
    created(alice, S1, "ahp-chat:/two", fork("t2")).await;
    let agent = last_agent(&rig.provider);
    provider_saw(
        &rig.provider,
        &format!("fork {agent} of acp-s1, instructed false"),
    )
    .await;
    assert_eq!(count(&rig.provider, "cursor"), 0);
    let copy = state(alice, "ahp-chat:/two").await;
    let origin = json!({"kind": "fork", "chat": first, "turnId": "t2"});
    assert_eq!(copy["origin"], origin);

    let earlier = create(alice, S1, "ahp-chat:/three", fork("t1")).await;
    let why = earlier["error"]["message"].as_str().unwrap();
    assert!(why.contains("last turn"), "{why}");
    let unknown = create(alice, S1, "ahp-chat:/three", fork("t9")).await;
    assert_eq!(unknown["error"]["code"], INVALID_PARAMS, "{unknown}");

    // One that names the point can copy up to there.
    let cursor = json!([{"chat": first, "cursorId": "c1", "turnId": "t1",
        "capabilities": {"fork": {}}, "fork": {"turnId": "t1"}}]);
    let dispatcher = rig.host.dispatcher();
    dispatcher
        .update_meta(S1, |meta| {
            meta.insert(crate::map::CURSORS_KEY.to_owned(), cursor);
        })
        .unwrap();
    created(alice, S1, "ahp-chat:/three", fork("t1")).await;
    assert_eq!(count(&rig.provider, "cursor c1"), 1);
}

#[tokio::test]
async fn a_running_or_foreign_turn_is_not_forked() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    let alice = &mut rig.alice;
    ask(alice, &first, 1, "t1", "one").await;
    alice.dispatch(&first, 2, says("t2", "keep going")).await;
    alice
        .wait(|m| action_of(m, "chat/turnStarted") && m["params"]["action"]["turnId"] == "t2")
        .await;
    // The agent would copy the running turn along.
    for id in ["t1", "t2"] {
        let source = json!({"kind": "fork", "chat": first, "turnId": id});
        let refused = create(alice, S1, "ahp-chat:/x", json!({"source": source})).await;
        assert_eq!(refused["error"]["code"], INVALID_PARAMS, "{refused}");
    }
    let elsewhere = ready_session(alice, "ahp-session:/s2").await;
    ask(alice, &elsewhere, 3, "u1", "other").await;
    for kind in ["fork", "sideChat"] {
        let source = json!({"kind": kind, "chat": elsewhere, "turnId": "u1"});
        let refused = create(alice, S1, "ahp-chat:/x", json!({"source": source})).await;
        assert_eq!(refused["error"]["code"], INVALID_PARAMS, "{refused}");
    }
}

#[tokio::test]
async fn a_side_chat_knows_what_was_said_but_does_not_show_it() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    let alice = &mut rig.alice;
    ask(alice, &first, 1, "t1", "the cat is Miso").await;
    ask(alice, &first, 2, "t2", "said later").await;
    let source = json!({"kind": "sideChat", "chat": first, "turnId": "t1",
        "selection": {"text": "Miso", "responsePartId": "p1"}});
    created(alice, S1, "ahp-chat:/side", json!({"source": source})).await;
    let side = state(alice, "ahp-chat:/side").await;
    assert_eq!(side["turns"], json!([]));
    assert_eq!(side["origin"], source);
    let calls = rig.provider.calls();
    let context = calls.iter().find(|c| c.starts_with("context ")).unwrap();
    assert!(context.contains("the cat is Miso"), "{context}");
    assert!(!context.contains("said later"), "{context}");
    assert!(!calls.iter().any(|call| call.starts_with("fork ")));

    // Also of a turn still running.
    alice.dispatch(&first, 3, says("t3", "keep going")).await;
    alice
        .wait(|m| action_of(m, "chat/turnStarted") && m["params"]["action"]["turnId"] == "t3")
        .await;
    let source = json!({"kind": "sideChat", "chat": first, "turnId": "t3"});
    created(alice, S1, "ahp-chat:/now", json!({"source": source})).await;
    let calls = rig.provider.calls();
    let context = calls.iter().rfind(|c| c.starts_with("context ")).unwrap();
    assert!(context.contains("said later") && context.contains("keep going"));

    let empty = json!({"kind": "sideChat", "chat": first, "turnId": "t1",
        "selection": {"text": ""}});
    let refused = create(alice, S1, "ahp-chat:/x", json!({"source": empty})).await;
    assert_eq!(refused["error"]["code"], INVALID_PARAMS, "{refused}");
}

#[tokio::test]
async fn disposing_a_chat_stops_only_its_own_agent() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    created(alice, S1, "ahp-chat:/two", json!({})).await;
    let agent = last_agent(&rig.provider);
    let gone = alice
        .call("disposeChat", json!({"channel": "ahp-chat:/two"}))
        .await;
    assert!(gone.get("error").is_none(), "{gone}");
    assert_eq!(catalog(alice, S1).await, [rig.first.as_str()]);
    provider_saw(&rig.provider, &format!("close {agent}")).await;
    assert_eq!(count(&rig.provider, "close s1"), 0);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(rig.store.0.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_session_takes_its_chats_along_when_it_goes() {
    for how in [json!({}), json!({"wait": true}), json!({"delete": true})] {
        let mut rig = rig(Limits::default()).await;
        let alice = &mut rig.alice;
        created(alice, S1, "ahp-chat:/two", json!({})).await;
        let agent = last_agent(&rig.provider);
        let gone = alice
            .call(
                "disposeSession",
                json!({"channel": S1, "_meta": {"acp": how}}),
            )
            .await;
        assert!(gone.get("error").is_none(), "{gone}");
        if how == json!({"wait": true}) {
            assert_eq!(count(&rig.provider, &format!("close {agent}")), 1);
        }
        if how == json!({"delete": true}) {
            assert_eq!(count(&rig.provider, "delete "), 2);
        }
        provider_saw(&rig.provider, &format!("close {agent}")).await;
        provider_saw(&rig.provider, "close s1").await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(rig.store.0.lock().unwrap().is_empty());
        assert_eq!(listed(alice).await.len(), 0);
    }
}

#[tokio::test]
async fn an_archived_session_archives_its_chats() {
    let limits = Limits {
        idle_timeout: Duration::ZERO,
        reap_interval: Duration::from_millis(20),
        ..Limits::default()
    };
    let mut rig = rig(limits).await;
    let _reaper = rig.host.run_reaper();
    let alice = &mut rig.alice;
    created(alice, S1, "ahp-chat:/two", json!({})).await;
    let agent = last_agent(&rig.provider);
    // A chat nobody watches stops alone: `s1` still has a subscriber.
    provider_saw(&rig.provider, &format!("close {agent}")).await;
    assert_eq!(count(&rig.provider, "close s1"), 0);
    let archive = json!({"type": "session/isArchivedChanged", "isArchived": true});
    alice.dispatch(S1, 1, archive).await;
    provider_saw(&rig.provider, &format!("archive acp-{agent} true default")).await;
}

#[tokio::test]
async fn chats_come_back_after_a_restart() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    let alice = &mut rig.alice;
    ask(alice, &first, 1, "t1", "one").await;
    let source = json!({"kind": "sideChat", "chat": first, "turnId": "t1"});
    created(alice, S1, "ahp-chat:/two", json!({"title": "Second"})).await;
    let more = json!({"source": source, "title": "Aside"});
    created(alice, S1, "ahp-chat:/side", more).await;
    let agent = last_agent(&rig.provider);
    let to = json!({"kind": "session", "session": S1});
    let moved = alice
        .call(
            "moveChat",
            json!({"channel": "ahp-chat:/side", "destination": to}),
        )
        .await;
    assert_eq!(moved["result"]["session"], S1, "{moved}");
    tokio::time::sleep(Duration::from_millis(50)).await;

    let again = restarted(&rig);
    let mut alice = Client::new(&again, "alice");
    alice.initialize("c1").await;
    assert_eq!(listed(&mut alice).await.len(), 1);
    // Also the first chat, which the others name as their origin.
    assert_eq!(
        catalog(&mut alice, S1).await,
        ["ahp-chat:/side", first.as_str(), "ahp-chat:/two"]
    );
    let side = state(&mut alice, "ahp-chat:/side").await;
    assert_eq!(side["origin"], source);
    assert_eq!(side["title"], "Aside");
    assert_eq!(side["movable"], true);
    ask(&mut alice, "ahp-chat:/side", 1, "u1", "go on").await;
    provider_saw(
        &rig.provider,
        &format!("start {agent} /tmp/work Some(\"acp-{agent}\") default"),
    )
    .await;
}

#[tokio::test]
async fn a_chat_has_settings_of_its_own() {
    let (host, _, provider, recorder) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let new = json!({"channel": "ahp-session:/modes1", "provider": "claude",
        "workingDirectories": ["file:///tmp/modes"]});
    alice.call("createSession", new).await;
    let session = "ahp-session:/modes1";
    alice.call("subscribe", json!({"channel": session})).await;
    while state(&mut alice, session).await["lifecycle"] != "ready" {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    created(&mut alice, session, "ahp-chat:/two", json!({})).await;
    let shown = state(&mut alice, session).await;
    let mode = &shown["config"]["schema"]["properties"]["mode"];
    assert_eq!(mode["chatMutable"], true, "{mode}");
    let first = shown["defaultChat"].as_str().unwrap().to_owned();
    for chat in [first.as_str(), "ahp-chat:/two"] {
        let config = state(&mut alice, chat).await["config"].clone();
        assert_eq!(config, json!({"values": {"mode": "ask"}}), "{chat}");
    }
    let to = |mode: &str| json!({"type": "chat/configChanged", "config": {"mode": mode}});
    alice.dispatch("ahp-chat:/two", 1, to("code")).await;
    alice
        .wait(|m| action_of(m, "chat/configChanged") && m["params"]["channel"] == "ahp-chat:/two")
        .await;
    let mut sent = false;
    for _ in 0..100 {
        sent = recorder
            .0
            .lock()
            .unwrap()
            .contains(&"session/configChanged".to_owned());
        if sent {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(sent, "the agent is told");
    // The session's own, which its first chat runs with, stays.
    let shown = state(&mut alice, session).await;
    assert_eq!(shown["config"]["values"]["mode"], "ask");
    assert_eq!(
        state(&mut alice, &first).await["config"]["values"]["mode"],
        "ask"
    );
    // The first chat's settings are the session's, from either side.
    alice.dispatch(&first, 2, to("code")).await;
    alice
        .wait(|m| action_of(m, "session/configChanged") && m["params"]["channel"] == session)
        .await;
    alice.dispatch("ahp-chat:/two", 3, to("nope")).await;
    let refused = alice
        .wait(|m| m["params"]["rejectionReason"].is_string())
        .await;
    assert_eq!(refused["params"]["channel"], "ahp-chat:/two");

    // A chat of another agent brings that agent's own settings.
    let more = json!({"provider": "codex"});
    created(&mut alice, session, "ahp-chat:/three", more).await;
    let config = state(&mut alice, "ahp-chat:/three").await["config"].clone();
    assert_eq!(config["schema"]["properties"]["mode"]["title"], "Mode");
    drop(provider);
}

#[tokio::test]
async fn what_a_chats_agent_says_reaches_the_session() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    created(alice, S1, "ahp-chat:/two", json!({})).await;
    let agent = SessionId::new(last_agent(&rig.provider));
    let dispatcher = rig.host.dispatcher();
    crate::map::pass_through(&dispatcher, &agent, json!({"note": 1}));
    let meta = state(alice, S1).await["_meta"].clone();
    assert_eq!(meta["chats"]["ahp-chat:/two"]["acp"], json!({"note": 1}));
    dispatcher.agent_titled(&dispatcher.session_uri(&agent), "Named", false);
    assert_eq!(state(alice, "ahp-chat:/two").await["title"], "Named");
    let shown = state(alice, S1).await;
    assert_eq!(shown["chats"][1]["title"], "Named");
    assert_eq!(shown["title"], "");
    drop(rig.recorder);
}

#[tokio::test]
async fn an_agent_in_use_is_named_by_the_session_that_shows_it() {
    let mut rig = rig(Limits::default()).await;
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    let agent = last_agent(&rig.provider);
    let params = json!({"channel": "ahp-session:/s2", "provider": "claude",
        "workingDirectories": ["file:///tmp/work"],
        "_meta": {"acp": {"sessionId": format!("acp-{agent}")}}});
    let refused = rig.alice.call("createSession", params).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains(S1), "{why}");
    assert!(!why.contains(&format!("ahp-session:/{agent}")), "{why}");
}

/// They can say what the agent must not do, so a new chat is no way around.
#[tokio::test]
async fn the_agents_options_hold_for_all_chats_of_that_agent() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    let params = json!({"channel": "ahp-session:/s2", "provider": "claude",
        "workingDirectories": ["file:///tmp/work"],
        "_meta": {"acp": {"agentOptions": {"disallowedTools": ["Bash"]}}}});
    alice.call("createSession", params).await;
    let mut session = Value::Null;
    for _ in 0..200 {
        session = state(alice, "ahp-session:/s2").await;
        if session["lifecycle"] == "ready" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(session["lifecycle"], "ready", "{session}");
    created(alice, "ahp-session:/s2", "ahp-chat:/two", json!({})).await;
    let agent = last_agent(&rig.provider);
    provider_saw(
        &rig.provider,
        &format!(r#"options {agent} {{"disallowedTools":["Bash"]}}"#),
    )
    .await;
    let other = json!({"provider": "codex"});
    created(alice, "ahp-session:/s2", "ahp-chat:/three", other).await;
    let agent = last_agent(&rig.provider);
    assert_eq!(count(&rig.provider, &format!("options {agent} ")), 0);
}

#[tokio::test]
async fn of_two_chats_with_one_uri_only_one_is_made() {
    let mut rig = rig(Limits::default()).await;
    let mut other = Client::new(&rig.host, "alice");
    other.initialize("c2").await;
    let (one, two) = tokio::join!(
        create(&mut rig.alice, S1, "ahp-chat:/two", json!({})),
        create(&mut other, S1, "ahp-chat:/two", json!({})),
    );
    let failed = [&one, &two]
        .iter()
        .filter(|a| a.get("error").is_some())
        .count();
    assert_eq!(failed, 1, "{one} {two}");
    assert_eq!(catalog(&mut rig.alice, S1).await.len(), 2);
    assert_eq!(count(&rig.provider, "start "), 2);
}

#[tokio::test]
async fn a_side_chat_opened_before_a_restart_still_knows_its_source() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    ask(&mut rig.alice, &first, 1, "t1", "the plan").await;
    let source = json!({"kind": "sideChat", "chat": first, "turnId": "t1"});
    created(
        &mut rig.alice,
        S1,
        "ahp-chat:/side",
        json!({"source": source}),
    )
    .await;
    // One made from a side chat knows it too.
    ask(&mut rig.alice, "ahp-chat:/side", 1, "u1", "aside").await;
    let copy = json!({"kind": "fork", "chat": "ahp-chat:/side", "turnId": "u1"});
    created(
        &mut rig.alice,
        S1,
        "ahp-chat:/copy",
        json!({"source": copy}),
    )
    .await;
    let agent = last_agent(&rig.provider);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let before = count(&rig.provider, "context ");
    assert_eq!(before, 2);
    let again = restarted(&rig);
    let mut alice = Client::new(&again, "alice");
    alice.initialize("c1").await;
    ask(&mut alice, "ahp-chat:/copy", 1, "v1", "go on").await;
    assert_eq!(last_agent(&rig.provider), agent);
    assert_eq!(count(&rig.provider, "context "), before + 1);
}

#[tokio::test]
async fn a_client_that_was_away_learns_of_the_chats() {
    let mut rig = rig(Limits::default()).await;
    let mut away = Client::new(&rig.host, "alice");
    let hello = away.initialize("c2").await;
    let seq = hello["result"]["serverSeq"].clone();
    away.call("subscribe", json!({"channel": S1})).await;
    drop(away);
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    let mut back = Client::new(&rig.host, "alice");
    let params = json!({"channel": "ahp-root://", "clientId": "c2",
        "lastSeenServerSeq": seq, "subscriptions": ["ahp-root://", S1]});
    let missed = back.call("reconnect", params).await;
    let text = missed["result"].to_string();
    assert!(text.contains("ahp-chat:/two"), "{missed}");
    let agent = last_agent(&rig.provider);
    assert!(!text.contains(&agent), "{missed}");
}

#[tokio::test]
async fn a_chat_over_the_limit_is_refused_with_the_reason() {
    let limits = Limits {
        max_running_sessions: 1,
        ..Limits::default()
    };
    let mut rig = rig(limits).await;
    let refused = create(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains("limit"), "{why}");
    assert_eq!(catalog(&mut rig.alice, S1).await.len(), 1);
}
