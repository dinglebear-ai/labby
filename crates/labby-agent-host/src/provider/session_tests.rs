//! What a client does with a whole session through its agent, on ACP v1 and
//! v2: fork, delete and rename it, and see who is signed in.

use serde_json::{Value, json};

use super::conformance_tests::{CustomAgent, MOCK_AGENT, eventually};
use super::*;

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
    let second = json!({"capabilities": v2, "on": steps});
    [
        CustomAgent::start_as(MOCK_AGENT, first, false).await,
        CustomAgent::start_as(MOCK_V2_AGENT, second, true).await,
    ]
}

fn meta(agent: &CustomAgent, session: &str, key: &str) -> Option<Value> {
    let state = agent.dispatcher.session_state(session)?;
    state.meta?.get(key).cloned()
}

async fn dispose(agent: &mut CustomAgent, acp: Value) -> Value {
    let params = json!({"channel": CustomAgent::SESSION, "_meta": {"acp": acp}});
    agent.call("disposeSession", params).await
}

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
        tokio::time::sleep(Duration::from_millis(100)).await;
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
    for agent in both(json!({}), json!({}), on).await {
        tokio::time::sleep(Duration::from_millis(100)).await;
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
