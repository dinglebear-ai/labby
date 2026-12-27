//! What a client does with a whole session through its agent, on ACP v1 and
//! v2: fork, delete and rename it, and see who is signed in.

use serde_json::{Value, json};

use super::conformance_tests::{CustomAgent, MOCK_AGENT, agent_with_settings, eventually};
use super::*;
use crate::OwnerId;

const MOCK_V2_AGENT: &str = include_str!("mock_acp_v2_agent.py");
const COPY: &str = "ahp-session:/copy";

/// An agent of each ACP version that offers `session` capabilities, says `more`
/// of itself, and answers as `on` says.
async fn both(session: Value, more: Value, on: Value) -> [CustomAgent; 2] {
    let mut v1 = more.clone();
    v1["sessionCapabilities"] = session.clone();
    v1["loadSession"] = json!(true);
    let mut v2 = more;
    v2["session"] = session;
    let mut steps = on.clone();
    for script in steps.as_object_mut().unwrap().values_mut() {
        let updates = script["updates"].as_array().cloned().unwrap_or_default();
        script["steps"] = updates
            .into_iter()
            .map(|update| json!(["update", update]))
            .collect();
    }
    // What v1 loads, v2 resumes with a replay.
    if let Some(load) = steps.get("session/load").cloned() {
        steps["session/resume"] = load;
    }
    let first = json!({"initialize": {"protocolVersion": 1, "agentCapabilities": v1}, "on": on});
    let second = json!({"capabilities": v2, "on": steps, "prompt": plain_answer()});
    [
        CustomAgent::start_as(MOCK_AGENT, first, false).await,
        CustomAgent::start_as(MOCK_V2_AGENT, second, true).await,
    ]
}

/// Send a message and wait until the agent has answered it, and so has had all
/// that the host sent before.
async fn answered_a_turn(agent: &mut CustomAgent) {
    let chat = agent.chat.clone();
    let turn = json!({"type": "chat/turnStarted", "turnId": "t1", "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}}});
    assert_eq!(agent.dispatch(&chat, turn).await, None);
    let turns = || agent.dispatcher.chat_state(&chat).unwrap().turns.len();
    eventually(|| turns() == 1).await;
}

fn meta(agent: &CustomAgent, session: &str, key: &str) -> Option<Value> {
    let state = agent.dispatcher.session_state(session)?;
    state.meta?.get(key).cloned()
}

fn plain_answer() -> Value {
    json!([
        ["answer", "u1"],
        ["update", {"sessionUpdate": "state_update", "state": "running"}],
        ["update", {"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"}],
    ])
}

async fn dispose(agent: &mut CustomAgent, acp: Value) -> Value {
    let params = json!({"channel": CustomAgent::SESSION, "_meta": {"acp": acp}});
    agent.call("disposeSession", params).await
}

/// ACP-V1-DELETE-INIT-FIRST, ACP-V1-DELETE-CLIENT-CHECK-CAPABILITY,
/// ACP-V1-SCHEMA-DELETE-SESSION-SHAPE: an agent that offers it is asked, after
/// it was initialized, with the session's id.
#[tokio::test]
async fn a_client_deletes_a_session_with_its_agent() {
    let on = json!({"session/delete": {"result": {}}});
    for mut agent in both(json!({"delete": {}}), json!({}), on).await {
        assert_eq!(
            meta(&agent, CustomAgent::SESSION, "acpOffers"),
            Some(json!(["delete"]))
        );
        let answer = dispose(&mut agent, json!({"delete": true})).await;
        assert!(answer.get("error").is_none(), "{answer}");
        assert_eq!(agent.sent("session/delete"), [json!({"sessionId": "s-1"})]);
        assert!(
            agent
                .dispatcher
                .session_state(CustomAgent::SESSION)
                .is_none()
        );
    }
}

#[tokio::test]
async fn a_session_its_agent_no_longer_has_is_deleted() {
    let on = json!({"session/delete": {"error": {"code": -32002, "message": "no such session"}}});
    for mut agent in both(json!({"delete": {}}), json!({}), on).await {
        let answer = dispose(&mut agent, json!({"delete": true})).await;
        assert!(answer.get("error").is_none(), "{answer}");
        assert!(
            agent
                .dispatcher
                .session_state(CustomAgent::SESSION)
                .is_none()
        );
    }
}

/// ACP-V1-DELETE-CLIENT-NO-DELETE-WITHOUT-CAPABILITY: an agent that does not
/// offer it is never asked.
#[tokio::test]
async fn a_session_the_agent_does_not_delete_stays() {
    let on = json!({"session/delete": {"error": {"code": -32603, "message": "disk full"}}});
    for mut agent in both(json!({"delete": {}}), json!({}), on.clone()).await {
        let answer = dispose(&mut agent, json!({"delete": true})).await;
        let why = answer["error"]["message"].as_str().unwrap();
        assert!(why.contains("disk full"), "{why}");
        assert!(
            agent
                .dispatcher
                .session_state(CustomAgent::SESSION)
                .is_some()
        );
    }
    for mut agent in both(json!({}), json!({}), on).await {
        assert_eq!(meta(&agent, CustomAgent::SESSION, "acpOffers"), None);
        let answer = dispose(&mut agent, json!({"delete": true})).await;
        let why = answer["error"]["message"].as_str().unwrap();
        assert!(why.contains("cannot delete a session"), "{why}");
        assert_eq!(agent.sent("session/delete"), Vec::<Value>::new());
        // Only removing it from the host still works.
        let answer = dispose(&mut agent, json!({})).await;
        assert!(answer.get("error").is_none(), "{answer}");
    }
}

#[tokio::test]
async fn a_new_title_reaches_the_agent_and_shows_as_it_stored_it() {
    let on = json!({"session/set_title": {"result": {"title": "Fix the build"}}});
    let rename = json!({"type": "session/titleChanged", "title": "  Fix the build "});
    for mut agent in both(json!({"title": {}}), json!({}), on).await {
        assert_eq!(
            agent.dispatch(CustomAgent::SESSION, rename.clone()).await,
            None
        );
        let title = || {
            let state = agent.dispatcher.session_state(CustomAgent::SESSION);
            state.unwrap().title
        };
        eventually(|| title() == "Fix the build").await;
        assert_eq!(
            agent.sent("session/set_title"),
            [json!({"sessionId": "s-1", "title": "  Fix the build "})]
        );
    }
}

#[tokio::test]
async fn a_title_the_agent_refuses_says_so_and_one_it_cannot_take_stays_here() {
    let on = json!({"session/set_title": {"error": {"code": -32602, "message": "too rude"}}});
    let rename = json!({"type": "session/titleChanged", "title": "Mine"});
    for mut agent in both(json!({"title": {}}), json!({}), on.clone()).await {
        agent.dispatch(CustomAgent::SESSION, rename.clone()).await;
        let said = || meta(&agent, CustomAgent::SESSION, "acp").unwrap_or_default();
        eventually(|| said()["error"].to_string().contains("too rude")).await;
        assert_eq!(said()["method"], "session/titleChanged");
    }
    for mut agent in both(json!({}), json!({}), on).await {
        agent.dispatch(CustomAgent::SESSION, rename.clone()).await;
        answered_a_turn(&mut agent).await;
        assert_eq!(agent.sent("session/set_title"), Vec::<Value>::new());
        let state = agent.dispatcher.session_state(CustomAgent::SESSION);
        assert_eq!(state.unwrap().title, "Mine");
    }
}

#[tokio::test]
async fn clients_see_who_is_signed_in_and_what_is_left() {
    let signed_in = json!({"state": "authenticated", "accounts": [{"label": "someone"}]});
    let quota = json!({"pools": [{"poolId": "week"}]});
    let on = json!({"auth/status": {"result": signed_in}, "quota/status": {"result": quota}});
    let offers = json!({"auth": {"status": {}}, "quota": {}});
    for agent in both(json!({}), offers, on.clone()).await {
        let shown = |key| meta(&agent, CustomAgent::SESSION, key);
        eventually(|| shown("acpAuth").is_some() && shown("acpQuota").is_some()).await;
        assert_eq!(shown("acpAuth"), Some(signed_in.clone()));
        assert_eq!(shown("acpQuota"), Some(quota.clone()));
    }
    for mut agent in both(json!({}), json!({}), on).await {
        answered_a_turn(&mut agent).await;
        assert_eq!(agent.sent("auth/status"), Vec::<Value>::new());
        assert_eq!(agent.sent("quota/status"), Vec::<Value>::new());
    }
}

#[tokio::test]
async fn a_change_of_login_or_quota_replaces_what_was_shown() {
    let profile = json!({
        "capabilities": {"session": {}, "auth": {"status": {}}, "quota": {}},
        "on": {
            "auth/status": {"result": {"state": "authenticated"}},
            "quota/status": {"result": {"pools": []}},
        },
        "prompt": [
            ["notify", "auth/status_update", {"state": "unauthenticated"}],
            ["notify", "quota/status_update", {"pools": [{"poolId": "day"}]}],
            ["answer", "u1"],
            ["update", {"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"}],
        ],
    });
    let mut agent = CustomAgent::start_as(MOCK_V2_AGENT, profile, true).await;
    let shown = |agent: &CustomAgent, key| meta(agent, CustomAgent::SESSION, key);
    eventually(|| shown(&agent, "acpAuth").is_some() && shown(&agent, "acpQuota").is_some()).await;
    let chat = agent.chat.clone();
    let turn = json!({"type": "chat/turnStarted", "turnId": "t1", "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}}});
    assert_eq!(agent.dispatch(&chat, turn).await, None);
    eventually(|| shown(&agent, "acpQuota") == Some(json!({"pools": [{"poolId": "day"}]}))).await;
    assert_eq!(
        shown(&agent, "acpAuth"),
        Some(json!({"state": "unauthenticated"}))
    );
}

fn cursor(id: &str, capabilities: Value) -> Value {
    json!({"sessionUpdate": "cursor_update", "cursorId": id, "capabilities": capabilities,
        "anchor": {"type": "user_message", "messageId": "u1", "position": "before"}})
}

async fn fork(agent: &mut CustomAgent, fork: Value, more: Value) -> Value {
    let mut params = json!({"channel": COPY, "_meta": {"acp": {"fork": fork}}});
    for (key, value) in more.as_object().unwrap() {
        params[key] = value.clone();
    }
    agent.call("createSession", params).await
}

#[tokio::test]
async fn a_fork_is_a_session_of_its_own_with_the_history_it_copied() {
    let said = |kind: &str, id: &str, body: &str| json!({"sessionUpdate": kind, "messageId": id, "content": {"type": "text", "text": body}});
    let on = json!({
        "session/new": {"result": {"sessionId": "s-1"}},
        "session/fork": {"result": {"sessionId": "s-2"}},
        "session/load": {"result": {}, "updates": [
            said("user_message_chunk", "u1", "look"),
            said("agent_message_chunk", "m1", "I did."),
        ]},
    });
    for mut agent in both(json!({"fork": {}}), json!({}), on).await {
        let source = json!({"session": CustomAgent::SESSION});
        let answer = fork(&mut agent, source, json!({})).await;
        assert!(answer.get("error").is_none(), "{answer}");
        let history = || {
            let state = agent.dispatcher.session_state(COPY)?;
            let chat = agent
                .dispatcher
                .chat_state(state.default_chat.as_deref()?)?;
            (!chat.turns.is_empty()).then(|| serde_json::to_value(chat.turns).unwrap())
        };
        eventually(|| history().is_some()).await;
        let history = history().unwrap();
        assert_eq!(history[0]["message"]["text"], "look");
        assert_eq!(history[0]["responseParts"][0]["content"], "I did.");
        let sent = agent.sent("session/fork");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["sessionId"], "s-1");
        assert_eq!(sent[0]["cwd"], "/tmp");
        assert_eq!(sent[0].get("cursorId"), None);
        let source = agent.dispatcher.chat_state(&agent.chat).unwrap();
        assert!(source.turns.is_empty(), "the original is as it was");
    }
}

#[tokio::test]
async fn a_fork_goes_only_where_the_agent_offers_one() {
    let started = json!([
        ["update", cursor("here", json!({"fork": {}}))],
        ["update", cursor("not-here", json!({"rewind": {}}))],
    ]);
    let profile = json!({
        "capabilities": {"session": {"fork": {}}},
        "started": started,
        "on": {"session/fork": {"result": {"sessionId": "s-2"}}},
    });
    let mut agent = CustomAgent::start_as(MOCK_V2_AGENT, profile, true).await;
    let listed = || meta(&agent, CustomAgent::SESSION, "acpCursors").unwrap_or_default();
    eventually(|| listed().as_array().is_some_and(|list| list.len() == 2)).await;
    let at = |id: &str| json!({"session": CustomAgent::SESSION, "cursorId": id});
    for (point, more, why) in [
        (at("not-here"), json!({}), "does not offer a fork"),
        (at("unknown"), json!({}), "does not offer a fork"),
        (
            json!({"session": "ahp-session:/none"}),
            json!({}),
            "not found",
        ),
        (json!({"cursorId": "here"}), json!({}), "must be {session"),
        (
            at("here"),
            json!({"workingDirectories": ["file:///elsewhere"]}),
            "keeps the provider, account and working directories",
        ),
        (
            at("here"),
            json!({"config": {"account": "another"}}),
            "keeps the provider, account and working directories",
        ),
    ] {
        let answer = fork(&mut agent, point, more).await;
        let message = answer["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(why), "{answer}");
    }
    assert_eq!(agent.sent("session/fork"), Vec::<Value>::new());
    let answer = fork(&mut agent, at("here"), json!({})).await;
    assert!(answer.get("error").is_none(), "{answer}");
    eventually(|| !agent.sent("session/resume").is_empty()).await;
    assert_eq!(agent.sent("session/fork")[0]["cursorId"], "here");
    assert_eq!(agent.sent("session/resume")[0]["sessionId"], "s-2");
}

#[tokio::test]
async fn an_agent_that_cannot_fork_says_so() {
    for mut agent in both(json!({}), json!({}), json!({})).await {
        let source = json!({"session": CustomAgent::SESSION});
        fork(&mut agent, source, json!({})).await;
        let failed = || {
            let state = agent.dispatcher.session_state(COPY)?;
            state.creation_error.map(|error| error.message)
        };
        eventually(|| failed().is_some()).await;
        assert!(failed().unwrap().contains("cannot fork a session"));
        assert_eq!(agent.sent("session/fork"), Vec::<Value>::new());
    }
}

/// Older titles that the agent tells of late must not undo a newer one.
#[tokio::test]
async fn a_quick_second_title_is_not_undone_by_the_first() {
    let files = tempfile::tempdir().unwrap();
    let go = files.path().join("go");
    let told = json!({"sessionUpdate": "session_info_update", "title": "One"});
    let profile = json!({
        "capabilities": {"session": {"title": {}}},
        "prompt": plain_answer(),
        "on": {"session/set_title": {
            "steps": [["wait_file", go.to_str()], ["update", told]],
            "result": {"title": "Two"},
        }},
    });
    let mut agent = CustomAgent::start_as(MOCK_V2_AGENT, profile, true).await;
    for title in ["One", "Two"] {
        let rename = json!({"type": "session/titleChanged", "title": title});
        assert_eq!(agent.dispatch(CustomAgent::SESSION, rename).await, None);
    }
    std::fs::write(&go, "").unwrap();
    eventually(|| agent.sent("session/set_title").len() == 2).await;
    eventually(|| !agent.dispatcher.is_renaming(CustomAgent::SESSION)).await;
    answered_a_turn(&mut agent).await;
    let state = agent.dispatcher.session_state(CustomAgent::SESSION);
    assert_eq!(state.unwrap().title, "Two");
}

/// A session of `agent`'s process that belongs to `owner`.
async fn start_for(agent: &CustomAgent, owner: &str, account: AccountLaunch) {
    let request = StartSession {
        session_id: SessionId::new(owner),
        owner: OwnerId::new(owner),
        provider: ProviderKind::from_name("helper").unwrap(),
        account,
        cwd: "/tmp".into(),
        additional_directories: Vec::new(),
        mcp_servers: Vec::new(),
        resume: None,
        fork: None,
        extras: crate::SessionExtras::default(),
    };
    agent.runtime.start(request).await.unwrap();
}

/// What one login has left is not for the other people on the same agent.
#[tokio::test]
async fn who_is_signed_in_is_not_shown_once_two_people_share_the_agent() {
    let on = json!({
        "auth/status": {"result": {"state": "authenticated"}},
        "quota/status": {"result": {"pools": []}},
    });
    let offers = json!({"auth": {"status": {}}, "quota": {}});
    for agent in both(json!({}), offers, on).await {
        let shown = |key| meta(&agent, CustomAgent::SESSION, key);
        eventually(|| shown("acpAuth").is_some() && shown("acpQuota").is_some()).await;
        // As Labby's accounts launch an agent that brings its own login.
        let same = AccountLaunch {
            account_id: AccountId::new("default"),
            env: BTreeMap::new(),
        };
        start_for(&agent, "someone-else", same).await;
        assert_eq!(agent.sent("initialize").len(), 1, "it is the same process");
        eventually(|| shown("acpAuth").is_none() && shown("acpQuota").is_none()).await;
        assert_eq!(agent.sent("auth/status").len(), 1);
        assert_eq!(agent.sent("quota/status").len(), 1);
    }
}

#[tokio::test]
async fn a_fork_has_its_instructions_from_the_history_or_gets_them() {
    let shows = |turn: usize| {
        let mut point = cursor(&format!("c{turn}"), json!({"fork": {}}));
        point["anchor"]["messageId"] = json!(format!("u{turn}"));
        json!([
            ["answer", format!("u{turn}")],
            ["update", {"sessionUpdate": "state_update", "state": "running"}],
            ["update", {"sessionUpdate": "user_message", "messageId": format!("u{turn}"),
                "content": [{"type": "text", "text": "hi"}]}],
            ["update", point],
            ["update", {"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"}],
        ])
    };
    for (point, again) in [(Some("c1"), true), (Some("c2"), false), (None, false)] {
        let profile = json!({
            "capabilities": {"session": {"fork": {}}},
            "prompts": [shows(1), shows(2), shows(3)],
            "on": {"session/fork": {"result": {"sessionId": "s-2"}}},
        });
        let acp = json!({"systemPrompt": {"mode": "append",
            "content": [{"type": "text", "text": "Be brief."}]}});
        let limit = Duration::from_mins(1);
        let mut agent = CustomAgent::start_v2(MOCK_V2_AGENT, profile, acp, limit).await;
        let chat = agent.chat.clone();
        for (count, id) in ["t1", "t2"].into_iter().enumerate() {
            say(&mut agent, &chat, id).await;
            let dispatcher = agent.dispatcher.clone();
            eventually(|| dispatcher.chat_state(&chat).unwrap().turns.len() == count + 1).await;
        }
        let mut source = json!({"session": CustomAgent::SESSION});
        if let Some(id) = point {
            source["cursorId"] = json!(id);
        }
        let answer = fork(&mut agent, source, json!({})).await;
        assert!(answer.get("error").is_none(), "{answer}");
        let copy = ready_copy(&agent).await;
        agent.call("subscribe", json!({"channel": copy})).await;
        say(&mut agent, &copy, "t3").await;
        eventually(|| agent.sent("session/prompt").len() == 3).await;
        let sent = agent.sent("session/prompt");
        assert_eq!(sent[0]["prompt"][0]["text"], "Be brief.");
        assert_eq!(sent[2]["sessionId"], "s-2");
        let first = &sent[2]["prompt"][0]["text"];
        assert_eq!(first == "Be brief.", again, "{point:?}: {first}");
    }
}

async fn say(agent: &mut CustomAgent, chat: &str, id: &str) {
    let turn = json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}}});
    assert_eq!(agent.dispatch(chat, turn).await, None);
}

/// The chat of the fork once it takes messages.
async fn ready_copy(agent: &CustomAgent) -> String {
    let state = || agent.dispatcher.session_state(COPY).unwrap();
    eventually(|| state().lifecycle == ahp_types::state::SessionLifecycle::Ready).await;
    state().default_chat.unwrap()
}

/// The agent has copied its history, whether or not it can tell it to us.
#[tokio::test]
async fn a_fork_whose_history_does_not_load_still_goes_on() {
    let profile = json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {
            "loadSession": true, "sessionCapabilities": {"fork": {}}}},
        "on": {
            "session/fork": {"result": {"sessionId": "s-2"}},
            "session/load": {"error": {"code": -32603, "message": "disk full"}},
        },
    });
    let mut agent = CustomAgent::start_as(MOCK_AGENT, profile, false).await;
    let source = json!({"session": CustomAgent::SESSION});
    let answer = fork(&mut agent, source, json!({})).await;
    assert!(answer.get("error").is_none(), "{answer}");
    let copy = ready_copy(&agent).await;
    let said = || meta(&agent, COPY, "acp").unwrap_or_default();
    eventually(|| said()["method"] == "session/load").await;
    assert_eq!(said()["params"]["sessionId"], "s-2");
    assert!(said()["params"]["error"].to_string().contains("disk full"));
    say(&mut agent, &copy, "t1").await;
    eventually(|| !agent.sent("session/prompt").is_empty()).await;
    assert_eq!(agent.sent("session/prompt")[0]["sessionId"], "s-2");
}

#[tokio::test]
async fn a_fork_gets_the_settings_of_its_session() {
    let mut profile = agent_with_settings();
    let mut copied = profile["session"].clone();
    copied["sessionId"] = json!("s-2");
    profile["initialize"] = json!({"protocolVersion": 1,
        "agentCapabilities": {"sessionCapabilities": {"fork": {}}}});
    profile["on"] = json!({"session/fork": {"result": copied}});
    let mut agent = CustomAgent::start_as(MOCK_AGENT, profile, false).await;
    assert_eq!(agent.set(json!({"mode": "code"})).await, None);
    eventually(|| agent.sent("session/set_mode").len() == 1).await;
    let kept = || agent.dispatcher.kept_settings(CustomAgent::SESSION);
    eventually(|| kept().get("mode") == Some(&json!("code"))).await;
    let source = json!({"session": CustomAgent::SESSION});
    let answer = fork(&mut agent, source, json!({})).await;
    assert!(answer.get("error").is_none(), "{answer}");
    ready_copy(&agent).await;
    assert_eq!(
        agent.sent("session/set_mode")[1],
        json!({"sessionId": "s-2", "modeId": "code"})
    );
}

fn titled(title: &str) -> Value {
    json!(["update", {"sessionUpdate": "session_info_update", "title": title}])
}

fn title_of(agent: &CustomAgent) -> String {
    let state = agent.dispatcher.session_state(CustomAgent::SESSION);
    state.unwrap().title
}

async fn rename(agent: &mut CustomAgent, title: &str) {
    let action = json!({"type": "session/titleChanged", "title": title});
    assert_eq!(agent.dispatch(CustomAgent::SESSION, action).await, None);
}

/// The answer to a request overtakes the updates that came before it.
#[tokio::test(flavor = "multi_thread")]
async fn a_title_still_on_its_way_does_not_undo_a_newer_one() {
    let steps: Vec<Value> = (0..500).map(|n| titled(&format!("Draft {n}"))).collect();
    let profile = json!({
        "capabilities": {"session": {"title": {}}},
        "prompt": plain_answer(),
        "on": {"session/set_title": {"steps": steps, "result": {"title": "Mine"}}},
    });
    let mut agent = CustomAgent::start_as(MOCK_V2_AGENT, profile, true).await;
    rename(&mut agent, "Mine").await;
    eventually(|| !agent.sent("session/set_title").is_empty()).await;
    eventually(|| !agent.dispatcher.is_renaming(CustomAgent::SESSION)).await;
    let chat = agent.chat.clone();
    say(&mut agent, &chat, "t1").await;
    eventually(|| {
        let turns = agent.dispatcher.chat_state(&chat).unwrap().turns;
        turns.iter().any(|turn| turn.id == "t1")
    })
    .await;
    assert_eq!(title_of(&agent), "Mine");
}

/// It does not know the client's title, and says its own at each start.
#[tokio::test]
async fn an_agent_without_titles_does_not_bring_its_old_one_back() {
    let answers = |title: &str| {
        let mut steps = plain_answer();
        steps.as_array_mut().unwrap().insert(1, titled(title));
        steps
    };
    // Each run of the agent goes through these from the start.
    let files = tempfile::tempdir().unwrap();
    let mut second = answers("Another");
    let exit = json!(["once", files.path().join("exit"), [["exit"]]]);
    second.as_array_mut().unwrap().insert(0, exit);
    let profile = json!({
        "prompts": [answers("Its own"), second],
        "resumed": [titled("Older"), titled("Its own"),
            ["update", {"sessionUpdate": "replay_complete"}]],
    });
    let mut agent = CustomAgent::start_as(MOCK_V2_AGENT, profile, true).await;
    let chat = agent.chat.clone();
    let mut expected = Vec::new();
    for (id, title) in [
        ("t1", "Its own"),
        ("t2", "Mine"),
        ("t3", "Mine"),
        ("t4", "Another"),
    ] {
        say(&mut agent, &chat, id).await;
        expected.push(id);
        eventually(|| {
            let turns = agent.dispatcher.chat_state(&chat).unwrap().turns;
            turns
                .iter()
                .map(|turn| turn.id.as_str())
                .eq(expected.iter().copied())
        })
        .await;
        assert_eq!(title_of(&agent), title, "{id}");
        if id == "t1" {
            rename(&mut agent, "Mine").await;
        }
    }
    assert_eq!(agent.sent("session/resume").len(), 1);
}

/// The agent named the session long ago, but the host hears of it only from a
/// replay, after a client gave it another name.
#[tokio::test]
async fn a_title_first_told_in_a_replay_does_not_undo_a_clients() {
    let files = tempfile::tempdir().unwrap();
    let mut later = plain_answer();
    let steps = later.as_array_mut().unwrap();
    steps.insert(0, json!(["once", files.path().join("exit"), [["exit"]]]));
    let mut named = plain_answer();
    named.as_array_mut().unwrap().insert(1, titled("Newer"));
    let profile = json!({
        "prompts": [plain_answer(), later, named],
        "resumed": [titled("Old"), ["update", {"sessionUpdate": "replay_complete"}]],
    });
    let mut agent = CustomAgent::start_as(MOCK_V2_AGENT, profile, true).await;
    let chat = agent.chat.clone();
    let ended = |agent: &CustomAgent| agent.dispatcher.chat_state(&chat).unwrap().turns.len();
    say(&mut agent, &chat, "t1").await;
    eventually(|| ended(&agent) == 1).await;
    rename(&mut agent, "Mine").await;
    for (count, id, title) in [
        (2, "t2", "Mine"),
        (3, "t3", "Mine"),
        (4, "t4", "Mine"),
        // One that it gives now is news.
        (5, "t5", "Newer"),
    ] {
        say(&mut agent, &chat, id).await;
        eventually(|| ended(&agent) == count).await;
        assert_eq!(title_of(&agent), title, "{id}");
    }
    assert_eq!(agent.sent("session/resume").len(), 1);
}

#[tokio::test]
async fn a_late_answer_on_who_is_signed_in_is_not_shown_to_two_people() {
    let profile = json!({
        "capabilities": {"session": {}, "auth": {"status": {}}},
        "prompt": plain_answer(),
        "on": {"auth/status": {
            "steps": [["wait_for", "session/prompt"]],
            "result": {"state": "authenticated"},
        }},
    });
    let mut agent = CustomAgent::start_as(MOCK_V2_AGENT, profile, true).await;
    eventually(|| agent.sent("auth/status").len() == 1).await;
    let same = AccountLaunch {
        account_id: AccountId::new("default"),
        env: BTreeMap::new(),
    };
    start_for(&agent, "someone-else", same).await;
    let chat = agent.chat.clone();
    for (count, id) in ["t1", "t2"].into_iter().enumerate() {
        say(&mut agent, &chat, id).await;
        eventually(|| agent.dispatcher.chat_state(&chat).unwrap().turns.len() == count + 1).await;
    }
    assert_eq!(meta(&agent, CustomAgent::SESSION, "acpAuth"), None);
}

/// A session that brings its own login says nothing about the others' one, but
/// its owner may not see theirs either.
#[tokio::test]
async fn who_is_signed_in_goes_when_another_person_brings_a_login() {
    let dir = tempfile::tempdir().unwrap();
    let profile = json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {"auth": {"status": {}}}},
        "on": {"auth/status": {"result": {"state": "authenticated"}}},
    });
    let (spec, _) = conformance_tests::scripted_agent(dir.path(), MOCK_AGENT, &profile);
    let config = ProviderConfig {
        claude: spec,
        ..ProviderConfig::default()
    };
    let (sink, mut events) = tokio::sync::mpsc::channel(64);
    let runtime = AcpProviderRuntime::new(config, sink);
    let own = BTreeMap::from([(
        CLAUDE_SESSION_ENV[0].to_owned(),
        crate::SecretValue::new("made-up"),
    )]);
    for (owner, env, told) in [
        ("one", BTreeMap::new(), json!({"state": "authenticated"})),
        ("two", own, Value::Null),
    ] {
        let request = StartSession {
            session_id: SessionId::new(owner),
            owner: OwnerId::new(owner),
            provider: ProviderKind::Claude,
            account: AccountLaunch {
                account_id: AccountId::new("default"),
                env,
            },
            cwd: "/tmp".into(),
            additional_directories: Vec::new(),
            mcp_servers: Vec::new(),
            resume: None,
            fork: None,
            extras: crate::SessionExtras::default(),
        };
        runtime.start(request).await.unwrap();
        let next = async {
            loop {
                if let Some(ProviderEvent::Notification { method, params, .. }) =
                    events.recv().await
                    && method == AUTH_STATUS_METHOD
                {
                    return params;
                }
            }
        };
        let seen = tokio::time::timeout(Duration::from_secs(10), next).await;
        assert_eq!(seen.unwrap(), told, "{owner}");
    }
    runtime.shutdown().await;
}

/// Nothing that the agent sends after a prompt's end is told before whoever
/// asked has put the answer in line.
#[tokio::test]
async fn the_reader_waits_until_a_v2_answer_is_in_line() {
    let state = |state: &str| json!(["update", {"sessionUpdate": "state_update", "state": state}]);
    let user = json!(["update", {"sessionUpdate": "user_message", "messageId": "u1",
        "content": [{"type": "text", "text": "hi"}]}]);
    let answer = json!(["answer", "u1"]);
    let (running, idle) = (state("running"), state("idle"));
    for steps in [
        [&answer, &running, &user, &idle],
        // The work can end before the prompt is answered.
        [&running, &user, &idle, &answer],
    ] {
        let mut steps: Vec<Value> = steps.into_iter().cloned().collect();
        steps.push(titled("After"));
        let dir = tempfile::tempdir().unwrap();
        let profile = json!({"prompt": steps});
        let (spec, _) = conformance_tests::scripted_agent(dir.path(), MOCK_V2_AGENT, &profile);
        let config = ProviderConfig {
            claude: spec,
            acp_v2: true,
            ..ProviderConfig::default()
        };
        let (sink, mut events) = tokio::sync::mpsc::channel(64);
        let runtime = AcpProviderRuntime::new(config, sink);
        let session = SessionId::new("s1");
        let request = StartSession {
            session_id: session.clone(),
            owner: OwnerId::new("one"),
            provider: ProviderKind::Claude,
            account: AccountLaunch {
                account_id: AccountId::new("default"),
                env: BTreeMap::new(),
            },
            cwd: "/tmp".into(),
            additional_directories: Vec::new(),
            mcp_servers: Vec::new(),
            resume: None,
            fork: None,
            extras: crate::SessionExtras::default(),
        };
        runtime.start(request).await.unwrap();
        let prompt = json!({"prompt": [{"type": "text", "text": "hi"}]});
        let (outcome, turnstile) = runtime
            .request_in_order(&session, "session/prompt", prompt)
            .await;
        assert_eq!(outcome.unwrap()["stopReason"], "end_turn");
        let mut after = async || {
            while let Some(event) = events.recv().await {
                if let ProviderEvent::Notification { params, .. } = event
                    && params["update"]["title"] == "After"
                {
                    return;
                }
            }
        };
        let early = tokio::time::timeout(Duration::from_millis(300), after()).await;
        assert!(early.is_err(), "told before the answer was in line");
        drop(turnstile);
        tokio::time::timeout(Duration::from_secs(10), after())
            .await
            .unwrap();
        runtime.shutdown().await;
    }
}

/// Once the agent has the client's title, another one is newer, wherever the
/// host hears of it.
#[tokio::test]
async fn a_title_the_agent_got_after_a_clients_shows_from_a_replay_too() {
    for takes in [true, false] {
        let files = tempfile::tempdir().unwrap();
        let mut later = plain_answer();
        if !takes {
            // It heard of the title in some other way.
            later.as_array_mut().unwrap().insert(1, titled("Mine"));
        }
        let steps = later.as_array_mut().unwrap();
        steps.push(json!(["wait_file", files.path().join("go")]));
        steps.push(json!(["once", files.path().join("exit"), [["exit"]]]));
        let session = if takes {
            json!({"title": {}})
        } else {
            json!({})
        };
        let profile = json!({
            "capabilities": {"session": session},
            "prompts": [plain_answer(), later, plain_answer()],
            "resumed": [titled("Newer"), ["update", {"sessionUpdate": "replay_complete"}]],
            "on": {"session/set_title": {"result": {}}},
        });
        let mut agent = CustomAgent::start_as(MOCK_V2_AGENT, profile, true).await;
        let chat = agent.chat.clone();
        let ended = |agent: &CustomAgent| agent.dispatcher.chat_state(&chat).unwrap().turns.len();
        say(&mut agent, &chat, "t1").await;
        eventually(|| ended(&agent) == 1).await;
        rename(&mut agent, "Mine").await;
        eventually(|| !agent.dispatcher.is_renaming(CustomAgent::SESSION)).await;
        say(&mut agent, &chat, "t2").await;
        eventually(|| ended(&agent) == 2).await;
        assert_eq!(title_of(&agent), "Mine");
        std::fs::write(files.path().join("go"), "").unwrap();
        // It exits while idle, and the next message starts it again.
        eventually(|| files.path().join("exit").exists()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        say(&mut agent, &chat, "t3").await;
        eventually(|| ended(&agent) == 3).await;
        assert_eq!(agent.sent("session/resume").len(), 1);
        assert_eq!(title_of(&agent), "Newer", "{takes}");
    }
}
