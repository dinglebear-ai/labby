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
    let own = json!({"workingDirectories": ["file:///tmp/work"]});
    created(alice, S1, "ahp-chat:/own", own).await;
    created(alice, S1, "ahp-chat:/closed", json!({})).await;
    alice
        .call("disposeChat", json!({"channel": "ahp-chat:/closed"}))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let again = restarted(&rig);
    let mut alice = Client::new(&again, "alice");
    alice.initialize("c1").await;
    assert_eq!(listed(&mut alice).await.len(), 1);
    let own = state(&mut alice, "ahp-chat:/own").await;
    assert_eq!(own["workingDirectories"], json!(["file:///tmp/work"]));
    // Also the first chat, which the others name as their origin.
    assert_eq!(
        catalog(&mut alice, S1).await,
        [
            "ahp-chat:/side",
            first.as_str(),
            "ahp-chat:/two",
            "ahp-chat:/own"
        ]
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
async fn what_the_host_approves_holds_for_all_chats_of_that_agent() {
    let mut rig = rig(Limits::default()).await;
    rig.host.set_mcp_tokens(Arc::new(Tokens::default()));
    let alice = &mut rig.alice;
    let params = json!({"channel": "ahp-session:/s2", "provider": "codex",
        "workingDirectories": ["file:///tmp/work"],
        "_meta": {"acp": {"approveMcpServers": ["labby"]}}});
    alice.call("createSession", params).await;
    assert!(wait_ready(alice, "ahp-session:/s2").await);
    for (chat, provider, approved) in [("two", "codex", true), ("three", "claude", false)] {
        let more = json!({"provider": provider});
        created(alice, "ahp-session:/s2", &format!("ahp-chat:/{chat}"), more).await;
        let agent = format!("ahp-session:/{}", last_agent(&rig.provider));
        let dispatcher = rig.host.dispatcher();
        assert_eq!(approves_own(&dispatcher, &agent), approved, "{chat}");
    }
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
    // Once to read what was said, and once to go on.
    assert_eq!(count(&rig.provider, "context "), before + 2);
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

/// Wait for the provider to have seen a call that starts with `call`.
async fn provider_began(provider: &Provider, call: &str) {
    for _ in 0..200 {
        if count(provider, call) > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(provider.calls(), [call], "never seen");
}

fn gate(provider: &Provider) -> Arc<tokio::sync::Semaphore> {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *provider.1.gate.lock().unwrap() = Some(gate.clone());
    gate
}

/// Its first message would run under other rules than those of its source.
#[tokio::test]
async fn a_copy_that_does_not_get_its_sources_settings_is_refused() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    ask(&mut rig.alice, &first, 1, "t1", "one").await;
    {
        let dispatcher = rig.host.dispatcher();
        let mut core = dispatcher.lock();
        let extras = &mut core.sessions.get_mut(S1).unwrap().extras;
        extras.settings.insert("mode".into(), json!("ask"));
    }
    let message = json!({"text": "do it", "origin": {"kind": "user"}});
    for kind in ["fork", "sideChat"] {
        let source = json!({"kind": kind, "chat": first, "turnId": "t1"});
        let more = json!({"source": source, "initialMessage": message});
        let refused = create(&mut rig.alice, S1, "ahp-chat:/two", more).await;
        let why = refused["error"]["message"].as_str().unwrap();
        assert!(
            why.contains("mode") && why.contains("no such setting"),
            "{why}"
        );
        let agent = last_agent(&rig.provider);
        provider_saw(&rig.provider, &format!("close {agent}")).await;
    }
    assert_eq!(catalog(&mut rig.alice, S1).await.len(), 1);
    let turns = rig.recorder.0.lock().unwrap();
    assert_eq!(turns.iter().filter(|a| *a == "chat/turnStarted").count(), 1);
}

#[tokio::test]
async fn a_chat_that_goes_on_while_it_is_copied_is_not_forked() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    ask(&mut rig.alice, &first, 1, "t1", "one").await;
    let gate = gate(&rig.provider);
    let mut other = Client::new(&rig.host, "alice");
    other.initialize("c2").await;
    let source = json!({"kind": "fork", "chat": first, "turnId": "t1"});
    let forking = create(&mut other, S1, "ahp-chat:/two", json!({"source": source}));
    let meanwhile = async {
        provider_began(&rig.provider, "fork ").await;
        ask(&mut rig.alice, &first, 2, "t2", "two").await;
        gate.add_permits(10);
    };
    let (answer, ()) = tokio::join!(forking, meanwhile);
    let why = answer["error"]["message"].as_str().unwrap();
    assert!(why.contains("went on"), "{why}");
    assert_eq!(catalog(&mut rig.alice, S1).await.len(), 1);
}

#[tokio::test]
async fn a_named_point_is_used_for_the_last_turn_too() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    ask(&mut rig.alice, &first, 1, "t1", "one").await;
    let cursor = json!([{"chat": first, "cursorId": "c1", "turnId": "t1",
        "capabilities": {"fork": {}}, "fork": {"turnId": "t1"}}]);
    let dispatcher = rig.host.dispatcher();
    dispatcher
        .update_meta(S1, |meta| {
            meta.insert(crate::map::CURSORS_KEY.to_owned(), cursor);
        })
        .unwrap();
    let source = json!({"kind": "fork", "chat": first, "turnId": "t1"});
    created(
        &mut rig.alice,
        S1,
        "ahp-chat:/two",
        json!({"source": source}),
    )
    .await;
    assert_eq!(count(&rig.provider, "cursor c1"), 1);
}

#[tokio::test]
async fn an_agent_known_to_take_no_fork_is_not_started_for_one() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    ask(&mut rig.alice, &first, 1, "t1", "one").await;
    *rig.provider.1.no_fork.lock().unwrap() = Some(ProviderKind::Claude);
    let source = json!({"kind": "fork", "chat": first, "turnId": "t1"});
    let refused = create(
        &mut rig.alice,
        S1,
        "ahp-chat:/two",
        json!({"source": source}),
    )
    .await;
    assert_eq!(refused["error"]["code"], INVALID_PARAMS, "{refused}");
    assert_eq!(count(&rig.provider, "start "), 1);
}

/// AHP: an empty list takes all folders away, and an agent runs in one.
#[tokio::test]
async fn a_chat_without_any_folder_is_refused() {
    let mut rig = rig(Limits::default()).await;
    let none = json!({"workingDirectories": []});
    let refused = create(&mut rig.alice, S1, "ahp-chat:/two", none).await;
    assert_eq!(refused["error"]["code"], INVALID_PARAMS, "{refused}");
}

/// While a session is being deleted, its chats stay as they are.
#[tokio::test]
async fn nothing_comes_or_goes_while_a_session_is_deleted() {
    let mut rig = rig(Limits::default()).await;
    ready_session(&mut rig.alice, "ahp-session:/s2").await;
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    created(&mut rig.alice, S1, "ahp-chat:/three", json!({})).await;
    created(
        &mut rig.alice,
        "ahp-session:/s2",
        "ahp-chat:/other",
        json!({}),
    )
    .await;
    let gate = gate(&rig.provider);
    let mut other = Client::new(&rig.host, "alice");
    other.initialize("c2").await;
    let delete = json!({"channel": S1, "_meta": {"acp": {"delete": true}}});
    let deleting = other.call("disposeSession", delete);
    let alice = &mut rig.alice;
    let provider = &rig.provider;
    let meanwhile = async {
        provider_began(provider, "delete ").await;
        let to = |session: &str| json!({"kind": "session", "session": session});
        for (chat, to) in [
            ("ahp-chat:/two", to("ahp-session:/s2")),
            ("ahp-chat:/three", json!({"kind": "newSession"})),
            ("ahp-chat:/other", to(S1)),
        ] {
            let params = json!({"channel": chat, "destination": to});
            let refused = alice.call("moveChat", params).await;
            assert!(refused["error"]["message"].is_string(), "{chat} {refused}");
        }
        let refused = create(alice, S1, "ahp-chat:/late", json!({})).await;
        assert!(refused["error"]["message"].is_string(), "{refused}");
        gate.add_permits(10);
    };
    let (answer, ()) = tokio::join!(deleting, meanwhile);
    assert!(answer.get("error").is_none(), "{answer}");
    assert_eq!(count(provider, "delete "), 3);
    assert_eq!(catalog(alice, "ahp-session:/s2").await.len(), 2);
}

#[tokio::test]
async fn a_closed_first_chat_stops_its_agent_and_stays_closed() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    let closed = json!({"channel": first});
    let answer = rig.alice.call("disposeChat", closed).await;
    assert!(answer.get("error").is_none(), "{answer}");
    provider_saw(&rig.provider, "close s1").await;
    assert_eq!(catalog(&mut rig.alice, S1).await, ["ahp-chat:/two"]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let again = restarted(&rig);
    let mut alice = Client::new(&again, "alice");
    alice.initialize("c1").await;
    assert_eq!(catalog(&mut alice, S1).await, ["ahp-chat:/two"]);
    assert!(state(&mut alice, S1).await.get("defaultChat").is_none());
}

/// An agent that stops ends its own work, not that of a session's other agents.
#[tokio::test]
async fn work_of_one_chat_goes_on_when_another_ones_agent_stops() {
    let mut rig = rig(Limits::default()).await;
    let first = rig.first.clone();
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    let work = json!({"type": "chat/backgroundWorkSet", "work": {
        "id": "sub-1", "kind": "subagent", "title": "Look", "startedAt": "2026-07-30T00:00:00Z"}});
    rig.host
        .dispatcher()
        .dispatch("ahp-chat:/two", serde_json::from_value(work).unwrap())
        .unwrap();
    rig.alice
        .call("disposeChat", json!({"channel": first}))
        .await;
    provider_saw(&rig.provider, "close s1").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let two = state(&mut rig.alice, "ahp-chat:/two").await;
    assert_eq!(two["backgroundWork"][0]["id"], "sub-1", "{two}");
}

#[tokio::test]
async fn a_chat_keeps_the_folders_it_was_opened_with() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    let own = json!({"workingDirectories": ["file:///tmp/work"]});
    created(alice, S1, "ahp-chat:/two", own).await;
    alice.call("subscribe", json!({"channel": S1})).await;
    let mut seq = 0;
    for (channel, kind) in [
        ("ahp-chat:/two", "chat/workingDirectoryRemoved"),
        (S1, "session/workingDirectoryRemoved"),
    ] {
        seq += 1;
        let change = json!({"type": kind, "directory": "file:///tmp/work"});
        alice.dispatch(channel, seq, change).await;
        let refused = alice
            .wait(|m| {
                m["params"]["origin"]["clientSeq"] == seq
                    && m["params"]["channel"] == channel
                    && m["method"] == "action"
            })
            .await;
        let why = refused["params"]["rejectionReason"].as_str().unwrap_or("");
        assert!(why.contains("folder"), "{kind}: {refused}");
    }
}

/// A new folder of the session is one of every chat that chose none itself.
#[tokio::test]
async fn a_folder_the_session_gets_reaches_its_chats_agents() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    created(alice, S1, "ahp-chat:/two", json!({})).await;
    let agent = last_agent(&rig.provider);
    let own = json!({"workingDirectories": ["file:///tmp/work"]});
    created(alice, S1, "ahp-chat:/own", own).await;
    let own = last_agent(&rig.provider);
    let more = json!({"type": "session/workingDirectorySet", "directory": "file:///tmp/more"});
    alice.dispatch(S1, 1, more).await;
    alice.call("ping", json!({"channel": "ahp-root://"})).await;
    for (agent, folders) in [(agent, 2), (own, 1)] {
        let agent = format!("ahp-session:/{agent}");
        let run = rig.host.dispatcher().session_state(&agent).unwrap();
        assert_eq!(run.working_directories.unwrap().len(), folders, "{agent}");
    }

    // It may go again: no chat was opened for it.
    let gone = json!({"type": "session/workingDirectoryRemoved", "directory": "file:///tmp/more"});
    alice.dispatch(S1, 2, gone).await;
    let gone = alice
        .wait(|m| action_of(m, "session/workingDirectoryRemoved"))
        .await;
    assert!(gone["params"].get("rejectionReason").is_none(), "{gone}");
}

/// The first chat of a session names its folders only when it chose them.
#[tokio::test]
async fn a_chat_that_moved_out_with_its_folders_names_a_new_one() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    let own = json!({"workingDirectories": ["file:///tmp/work"]});
    created(alice, S1, "ahp-chat:/own", own).await;
    let to = json!({"channel": "ahp-chat:/own", "destination": {"kind": "newSession"}});
    let moved = alice.call("moveChat", to).await;
    let session = moved["result"]["session"].as_str().unwrap().to_owned();
    for channel in [&session, "ahp-chat:/own"] {
        alice.call("subscribe", json!({"channel": channel})).await;
    }
    let more = json!({"type": "session/workingDirectorySet", "directory": "file:///tmp/more"});
    alice.dispatch(&session, 1, more).await;
    alice
        .wait(|m| action_of(m, "chat/workingDirectorySet"))
        .await;
    let chat = alice
        .call("subscribe", json!({"channel": "ahp-chat:/own"}))
        .await;
    let folders = &chat["result"]["snapshot"]["state"]["workingDirectories"];
    assert_eq!(folders.as_array().unwrap().len(), 2, "{chat}");
}

#[tokio::test]
async fn a_client_that_follows_holds_what_a_new_one_is_given() {
    let (host, _, provider, _) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let gate = gate(&provider);
    let new = json!({"channel": "ahp-session:/modes1", "provider": "claude",
        "workingDirectories": ["file:///tmp/modes"]});
    alice.call("createSession", new).await;
    let session = "ahp-session:/modes1";
    let at = alice.seen.len();
    let shown = alice.call("subscribe", json!({"channel": session})).await;
    let shown = shown["result"]["snapshot"].clone();
    let first = shown["state"]["defaultChat"].as_str().unwrap().to_owned();
    let chat = alice.call("subscribe", json!({"channel": first})).await;
    let chat = chat["result"]["snapshot"].clone();
    gate.add_permits(10);
    alice.wait(|m| action_of(m, "session/ready")).await;
    in_step(&mut alice, at, &first, &chat).await;
    // What a session can set is not sent, only shown: AHP has no action for it.
    let at = alice.seen.len();
    let shown = alice.call("subscribe", json!({"channel": session})).await;
    let shown = shown["result"]["snapshot"].clone();
    created(
        &mut alice,
        session,
        "ahp-chat:/two",
        json!({"title": "Two"}),
    )
    .await;
    ask(&mut alice, "ahp-chat:/two", 1, "t1", "hi").await;
    in_step(&mut alice, at, session, &shown).await;
}

/// Without one of its own, a client would offer it the session's settings.
#[tokio::test]
async fn a_chat_of_an_agent_without_settings_says_so() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    ready_session(&mut alice, "ahp-session:/modes1").await;
    let more = json!({"provider": "codex"});
    created(&mut alice, "ahp-session:/modes1", "ahp-chat:/two", more).await;
    let config = state(&mut alice, "ahp-chat:/two").await["config"].clone();
    assert_eq!(config["schema"]["properties"], json!({}), "{config}");
    assert_eq!(config["values"], json!({}), "{config}");
}

/// A crash can leave a chat's row naming one that has itself moved since.
#[tokio::test]
async fn a_chat_of_a_moved_chat_comes_back_in_a_session_that_is_shown() {
    let mut rig = rig(Limits::default()).await;
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    let two = last_agent(&rig.provider);
    // Several, since the index lists them in any order.
    for n in 0..6 {
        let chat = format!("ahp-chat:/of-two-{n}");
        created(&mut rig.alice, S1, &chat, json!({})).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    for (id, extras) in rig.store.1.lock().unwrap().iter_mut() {
        if extras.parent.is_some() && id.as_str() != two {
            extras.parent = Some(format!("ahp-session:/{two}"));
        }
    }
    let again = restarted(&rig);
    let mut alice = Client::new(&again, "alice");
    alice.initialize("c1").await;
    assert_eq!(listed(&mut alice).await.len(), 1);
    assert_eq!(catalog(&mut alice, S1).await.len(), 8);
}

/// Another agent of the session can wait for an answer when a chat goes.
#[tokio::test]
async fn what_a_closed_chat_waited_for_goes_with_it() {
    let mut rig = rig(Limits::default()).await;
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    let two = "ahp-chat:/two";
    rig.alice.dispatch(two, 1, says("t1", "keep going")).await;
    rig.alice
        .call("ping", json!({"channel": "ahp-root://"}))
        .await;
    let request = json!({"type": "chat/inputRequested",
        "request": {"id": "q1", "message": "Which?"}});
    let dispatcher = rig.host.dispatcher();
    let asked = serde_json::from_value(request).unwrap();
    dispatcher.dispatch("ahp-chat:/two", asked).unwrap();
    let waits = state(&mut rig.alice, S1).await["inputNeeded"].clone();
    assert_eq!(waits.as_array().map(Vec::len), Some(1), "{waits}");
    rig.alice.call("disposeChat", json!({"channel": two})).await;
    let waits = state(&mut rig.alice, S1).await["inputNeeded"].clone();
    assert!(waits.as_array().is_none_or(Vec::is_empty), "{waits}");
}

/// Its own folders and the end of the copied history come before its message.
#[tokio::test]
async fn a_fork_is_whole_before_its_first_message() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    let own = json!({"workingDirectories": ["file:///tmp/work"]});
    created(alice, S1, "ahp-chat:/two", own).await;
    ask(alice, "ahp-chat:/two", 1, "t1", "one").await;
    let source = json!({"kind": "fork", "chat": "ahp-chat:/two", "turnId": "t1"});
    let message = json!({"text": "go on", "origin": {"kind": "user"}});
    let more = json!({"source": source, "initialMessage": message});
    created(alice, S1, "ahp-chat:/three", more).await;
    let copy = state(alice, "ahp-chat:/three").await;
    assert_eq!(copy["workingDirectories"], json!(["file:///tmp/work"]));
    for _ in 0..200 {
        if rig.recorder.0.lock().unwrap().len() > 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let saw = rig.recorder.0.lock().unwrap().clone();
    assert_eq!(saw, ["chat/turnStarted", "caught up", "chat/turnStarted"]);
}

#[tokio::test]
async fn a_chat_runs_under_its_sessions_account_with_the_same_provider_only() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    let params = json!({"channel": "ahp-session:/s2", "provider": "claude",
        "workingDirectories": ["file:///tmp/work"], "config": {"account": "work"}});
    alice.call("createSession", params).await;
    wait_ready(alice, "ahp-session:/s2").await;
    for (chat, more, account) in [
        ("ahp-chat:/two", json!({}), "work"),
        ("ahp-chat:/three", json!({"provider": "codex"}), "default"),
    ] {
        created(alice, "ahp-session:/s2", chat, more).await;
        let agent = last_agent(&rig.provider);
        let start = format!("start {agent} /tmp/work None {account}");
        provider_saw(&rig.provider, &start).await;
    }
}

/// Whether the agent should archive the chat too is known to its own row.
#[tokio::test]
async fn a_chat_is_archived_as_the_session_it_is_in() {
    let mut rig = rig(Limits::default()).await;
    ready_session(&mut rig.alice, "ahp-session:/s2").await;
    let archive = json!({"type": "session/isArchivedChanged", "isArchived": true});
    rig.alice.dispatch(S1, 1, archive).await;
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    let agent = format!("ahp-session:/{}", last_agent(&rig.provider));
    let dispatcher = rig.host.dispatcher();
    assert!(dispatcher.lock().sessions[&agent].extras.archived);
    for (to, archived) in [("ahp-session:/s2", false), (S1, true)] {
        let to = json!({"kind": "session", "session": to});
        let params = json!({"channel": "ahp-chat:/two", "destination": to});
        rig.alice.call("moveChat", params).await;
        assert_eq!(dispatcher.lock().sessions[&agent].extras.archived, archived);
    }
}

#[tokio::test]
async fn a_stored_chat_never_joins_another_owners_session() {
    let mut rig = rig(Limits::default()).await;
    let mut bob = Client::new(&rig.host, "bob");
    bob.initialize("b1").await;
    ready_session(&mut bob, "ahp-session:/bobs").await;
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    for extras in rig.store.1.lock().unwrap().values_mut() {
        if extras.parent.is_some() {
            extras.parent = Some("ahp-session:/bobs".to_owned());
        }
    }
    let again = restarted(&rig);
    let mut bob = Client::new(&again, "bob");
    bob.initialize("b1").await;
    let mut alice = Client::new(&again, "alice");
    alice.initialize("c1").await;
    assert_eq!(catalog(&mut bob, "ahp-session:/bobs").await.len(), 1);
    assert_eq!(listed(&mut alice).await.len(), 2);
}

/// The agent is asked for the chat that a client opens, not for its session's.
#[tokio::test]
async fn the_old_messages_of_an_added_chat_are_read_from_its_own_agent() {
    let mut rig = rig(Limits::default()).await;
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    let agent = last_agent(&rig.provider);
    ask(&mut rig.alice, "ahp-chat:/two", 1, "t1", "hello").await;
    keeps_extras(&rig.store, &agent, |extras| !extras.unprompted).await;
    let again = restarted(&rig);
    let mut alice = Client::new(&again, "alice");
    alice.initialize("c1").await;
    state(&mut alice, "ahp-chat:/two").await;
    let start = format!("start {agent} /tmp/work Some(\"acp-{agent}\") default");
    provider_saw(&rig.provider, &start).await;
    assert_eq!(count(&rig.provider, "start s1 "), 1);
}

#[tokio::test]
async fn a_session_whose_agent_refuses_a_delete_goes_on() {
    let mut rig = rig(Limits::default()).await;
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    rig.provider.fail_next_resume("acp-s1");
    let delete = json!({"channel": S1, "_meta": {"acp": {"delete": true}}});
    let refused = rig.alice.call("disposeSession", delete.clone()).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains("in use"), "{why}");
    assert_eq!(catalog(&mut rig.alice, S1).await, [rig.first.as_str()]);
    created(&mut rig.alice, S1, "ahp-chat:/three", json!({})).await;

    // The agent of one still starting could not be told to delete it.
    let gate = gate(&rig.provider);
    let mut other = Client::new(&rig.host, "alice");
    other.initialize("c2").await;
    let starting = create(&mut other, S1, "ahp-chat:/four", json!({}));
    let meanwhile = async {
        for _ in 0..200 {
            if count(&rig.provider, "start ") == 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let refused = rig.alice.call("disposeSession", delete).await;
        let why = refused["error"]["message"].as_str().unwrap();
        assert!(why.contains("still starting"), "{why}");
        gate.add_permits(10);
    };
    let (answer, ()) = tokio::join!(starting, meanwhile);
    assert!(answer.get("error").is_none(), "{answer}");
}

/// What it is called inside the host is nothing a client could open.
#[tokio::test]
async fn an_agent_that_does_not_stop_is_said_to_be_closing() {
    let mut rig = rig(Limits::default()).await;
    created(&mut rig.alice, S1, "ahp-chat:/two", json!({})).await;
    let agent = last_agent(&rig.provider);
    *rig.provider.1.close_gate.lock().unwrap() = Some(Arc::new(tokio::sync::Semaphore::new(0)));
    rig.alice
        .call("disposeChat", json!({"channel": "ahp-chat:/two"}))
        .await;
    let params = json!({"channel": "ahp-session:/s2", "provider": "claude",
        "workingDirectories": ["file:///tmp/work"],
        "_meta": {"acp": {"sessionId": format!("acp-{agent}")}}});
    let resume = json!({"jsonrpc": "2.0", "id": 99, "method": "createSession", "params": params});
    rig.alice.send(resume).await;
    // It gives the agent 10 seconds to stop.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let refused = loop {
        let message = rig.alice.next().await;
        if message["id"] == 99 {
            break message;
        }
    };
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains("still closing"), "{why}");
}

/// Clients see one session, whichever agent runs the chat.
#[tokio::test]
async fn comments_and_telemetry_are_of_the_session_that_lists_the_chat() {
    let mut rig = rig(Limits::default()).await;
    let two = "ahp-chat:/two";
    let mut logs = Client::new(&rig.host, "alice");
    logs.initialize("c2").await;
    let channel = json!({"channel": "ahp-otlp://logs"});
    logs.call("subscribe", channel).await;
    created(&mut rig.alice, S1, two, json!({})).await;
    let note = json!({"id": "n1", "origin": {"session": S1, "chat": two},
        "resource": "file:///a.rs", "resolved": false, "entries": [{"id": "e1", "text": "why?"}]});
    let notes = json!({"channel": "ahp-annotations:/s1"});
    rig.alice.call("subscribe", notes).await;
    let set = json!({"type": "annotations/set", "annotation": note});
    rig.alice.dispatch("ahp-annotations:/s1", 1, set).await;
    let taken = rig.alice.wait(|m| action_of(m, "annotations/set")).await;
    assert!(taken["params"].get("rejectionReason").is_none(), "{taken}");

    // The agent of the second chat is given them, under the name clients use.
    let agent = format!("ahp-session:/{}", last_agent(&rig.provider));
    let (named, kept) = rig.host.dispatcher().annotations(&agent);
    assert_eq!((named.as_str(), kept.len()), ("ahp-annotations:/s1", 1));
    let hidden = json!({"channel": agent.replace("session", "annotations")});
    let answer = rig.alice.call("subscribe", hidden).await;
    assert_eq!(answer["error"]["code"], -32008, "{answer}");

    ask(&mut rig.alice, two, 2, "t1", "hi").await;
    let started = logs
        .wait(|m| {
            m["method"] == "otlp/exportLogs"
                && !m.to_string().contains("session ready")
                && m.to_string().contains("turn started")
        })
        .await;
    assert!(started.to_string().contains(r#"{"stringValue":"s1"}"#));
    let told = |m: &&Value| m.to_string().contains("session ready");
    assert_eq!(logs.seen.iter().filter(told).count(), 0);

    // A comment stays, and can change, when its chat is gone.
    let gone = rig.alice.call("disposeChat", json!({"channel": two})).await;
    assert!(gone.get("error").is_none(), "{gone}");
    let mut done = note;
    done["resolved"] = json!(true);
    let set = json!({"type": "annotations/set", "annotation": done});
    rig.alice.dispatch("ahp-annotations:/s1", 3, set).await;
    let mine = |m: &Value| m["params"]["origin"]["clientSeq"] == 3;
    let taken = rig.alice.wait(mine).await;
    assert!(taken["params"].get("rejectionReason").is_none(), "{taken}");
}

/// A chat moved in from another session brings what that one approved,
/// but a chat made from it goes by this session, which approved nothing.
#[tokio::test]
async fn a_chat_made_from_a_moved_one_goes_by_its_new_session() {
    let mut rig = rig(Limits::default()).await;
    rig.host.set_mcp_tokens(Arc::new(Tokens::default()));
    let alice = &mut rig.alice;
    for (id, approve) in [("a", json!(["labby"])), ("b", json!([]))] {
        let session = format!("ahp-session:/{id}");
        let params = json!({"channel": session, "provider": "codex",
            "workingDirectories": ["file:///tmp/work"],
            "_meta": {"acp": {"approveMcpServers": approve}}});
        alice.call("createSession", params).await;
        assert!(wait_ready(alice, &session).await);
    }
    created(alice, "ahp-session:/a", "ahp-chat:/two", json!({})).await;
    ask(alice, "ahp-chat:/two", 1, "t1", "one").await;
    let to = json!({"kind": "session", "session": "ahp-session:/b"});
    let moved = alice
        .call(
            "moveChat",
            json!({"channel": "ahp-chat:/two", "destination": to}),
        )
        .await;
    assert_eq!(moved["result"]["session"], "ahp-session:/b", "{moved}");
    let source = json!({"kind": "sideChat", "chat": "ahp-chat:/two", "turnId": "t1"});
    created(
        alice,
        "ahp-session:/b",
        "ahp-chat:/side",
        json!({"source": source}),
    )
    .await;
    let agent = format!("ahp-session:/{}", last_agent(&rig.provider));
    let dispatcher = rig.host.dispatcher();
    assert!(!approves_own(&dispatcher, &agent));
}

#[tokio::test]
async fn a_new_chat_with_a_message_takes_its_session_out_of_the_archive() {
    let mut rig = rig(Limits::default()).await;
    let alice = &mut rig.alice;
    alice
        .dispatch(
            S1,
            1,
            json!({"type": "session/isArchivedChanged", "isArchived": true}),
        )
        .await;
    alice
        .wait(|m| m["params"]["origin"]["clientSeq"] == 1)
        .await;
    let dispatcher = rig.host.dispatcher();
    let archived = || dispatcher.lock().sessions[S1].extras.archived;
    assert!(archived());
    created(alice, S1, "ahp-chat:/two", json!({})).await;
    assert!(archived(), "an empty chat is no message");
    let message = json!({"initialMessage": {"text": "hi", "origin": {"kind": "user"}}});
    created(alice, S1, "ahp-chat:/three", message).await;
    alice
        .wait(|m| {
            m["params"]["action"]["type"] == "session/isArchivedChanged"
                && m["params"]["action"]["isArchived"] == false
        })
        .await;
    assert!(!archived());
}

/// Taking out a folder that a chat never chose changes nothing.
#[tokio::test]
async fn a_chat_without_folders_of_its_own_stays_in_its_sessions() {
    let Rig {
        store, mut alice, ..
    } = rig(Limits::default()).await;
    created(&mut alice, S1, "ahp-chat:/two", json!({})).await;
    let gone = json!({"type": "chat/workingDirectoryRemoved", "directory": "file:///elsewhere"});
    alice.dispatch("ahp-chat:/two", 1, gone).await;
    alice.call("subscribe", json!({"channel": S1})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let records = store.0.lock().unwrap();
    assert_eq!(records.len(), 2);
    for record in records.values() {
        let record = format!("{record:?}");
        assert!(record.contains("/tmp/work"), "{record}");
    }
    let extras = store.1.lock().unwrap();
    assert!(extras.values().all(|extras| !extras.own_directories));
}

#[tokio::test]
async fn a_side_chat_keeps_the_recent_end_of_a_long_preceding_turn() {
    let mut rig = rig(Limits::default()).await;
    let long = format!("old{}recent", "é".repeat(100_000));
    ask(&mut rig.alice, &rig.first, 1, "t1", &long).await;
    ask(&mut rig.alice, &rig.first, 2, "t2", "continue").await;
    let source = json!({"kind": "sideChat", "chat": rig.first, "turnId": "t2"});
    created(
        &mut rig.alice,
        S1,
        "ahp-chat:/side",
        json!({"source": source}),
    )
    .await;
    let calls = rig.provider.calls();
    let context = calls.iter().find(|c| c.starts_with("context ")).unwrap();
    assert!(context.contains("recent") && context.contains("continue"));
    assert!(!context.contains("User: old") && context.contains("left out"));
}
