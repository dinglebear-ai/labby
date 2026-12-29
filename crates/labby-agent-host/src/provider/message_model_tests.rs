//! A message that names a model: the whole host with one scripted agent, whose
//! only way to another model is a setting of its session.

use serde_json::{Value, json};

use std::collections::BTreeMap;
use std::sync::Arc;

use super::conformance_tests::{
    CustomAgent, FlakySealer, MOCK_AGENT, connect_over, create_folderless, eventually, open_chat,
    scripted_agent,
};
use crate::store::SqliteSessionStore;
use crate::{SessionId, SessionStore as _};

const SESSION: &str = CustomAgent::SESSION;

fn select(id: &str, now: &str, choices: &[&str]) -> Value {
    let options: Vec<Value> = choices
        .iter()
        .map(|one| json!({"value": one, "name": one}))
        .collect();
    json!({"id": id, "name": id, "type": "select", "currentValue": now, "options": options})
}

/// An agent with a model and how hard it thinks.
fn profile() -> Value {
    json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {"loadSession": true}},
        "session": {"configOptions": [
            select("effort", "low", &["low", "high"]),
            select("model", "small", &["small", "large"]),
        ]},
        "prompt_notifications": [{"method": "session/update", "params": {"update": {
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "All done."}}}}],
    })
}

async fn start(profile: Value) -> CustomAgent {
    CustomAgent::start_v1(MOCK_AGENT, profile, json!({})).await
}

fn message(model: Value) -> Value {
    let mut message = json!({"text": "hi", "origin": {"kind": "user"}});
    if !model.is_null() {
        message["model"] = model;
    }
    message
}

fn turn(id: &str, model: Value) -> Value {
    json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-28T00:00:00Z",
        "message": message(model)})
}

fn pending(kind: &str, id: &str, model: Value) -> Value {
    json!({"type": "chat/pendingMessageSet", "kind": kind, "id": id, "message": message(model)})
}

async fn send(agent: &mut CustomAgent, action: Value) -> Option<String> {
    let chat = agent.chat.clone();
    agent.dispatch(&chat, action).await
}

/// Wait until `count` turns are over, and return them.
async fn ended(agent: &CustomAgent, count: usize) -> Vec<Value> {
    let chat = || agent.dispatcher.chat_state(&agent.chat).unwrap();
    eventually(|| chat().active_turn.is_none() && chat().turns.len() == count).await;
    let turns = chat().turns;
    turns
        .iter()
        .map(|turn| serde_json::to_value(turn).unwrap())
        .collect()
}

/// The settings and prompts the agent was sent, in order.
fn asked(agent: &CustomAgent) -> Vec<String> {
    let set = |params: &Value| {
        format!(
            "{}={}",
            params["configId"].as_str().unwrap(),
            params["value"].as_str().unwrap()
        )
    };
    agent
        .messages()
        .iter()
        .filter_map(|message| match message["method"].as_str()? {
            "session/set_config_option" => Some(set(&message["params"])),
            "session/prompt" => Some("prompt".to_owned()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_message_sets_its_model_first_and_the_chat_keeps_it() {
    let mut agent = start(profile()).await;
    assert_eq!(
        send(&mut agent, turn("t1", json!({"id": "large"}))).await,
        None
    );
    let turns = ended(&agent, 1).await;
    assert_eq!(asked(&agent), ["model=large", "prompt"]);
    assert_eq!(turns[0]["message"]["model"], json!({"id": "large"}));
    assert_eq!(agent.setting("model"), Some(json!("large")));

    // One that names none goes to the chat's model, and says which that was.
    assert_eq!(send(&mut agent, turn("t2", Value::Null)).await, None);
    let turns = ended(&agent, 2).await;
    assert_eq!(turns[1]["message"]["model"], json!({"id": "large"}));
    assert_eq!(asked(&agent), ["model=large", "prompt", "prompt"]);

    // A client that has changed the model since sends a copy of the message: it
    // asks for the model in it.
    assert_eq!(agent.set(json!({"model": "small"})).await, None);
    let mut again = turn("t3", Value::Null);
    again["message"] = turns[1]["message"].clone();
    assert_eq!(send(&mut agent, again).await, None);
    let turns = ended(&agent, 3).await;
    assert_eq!(asked(&agent)[3..], ["model=small", "model=large", "prompt"]);
    assert_eq!(turns[2]["message"]["model"], json!({"id": "large"}));
}

#[tokio::test]
async fn clients_see_the_change_as_one_of_their_own() {
    let mut agent = start(profile()).await;
    let chat = agent.chat.clone();
    let shown = agent.call("subscribe", json!({"channel": chat})).await;
    assert_eq!(
        shown["result"]["snapshot"]["state"]["config"]["values"]["model"], "small",
        "{shown}"
    );
    assert_eq!(
        send(&mut agent, turn("t1", json!({"id": "large"}))).await,
        None
    );
    let mut seen = Vec::new();
    while !seen.contains(&"chat/turnComplete".to_owned()) {
        let action = agent.next_action().await;
        let changed = action["config"]["model"] == "large";
        if action["type"] != "session/configChanged" && action["type"] != "chat/configChanged"
            || changed
        {
            seen.push(action["type"].as_str().unwrap().to_owned());
        }
    }
    let place = |kind: &str| seen.iter().position(|one| one == kind);
    assert!(
        place("session/configChanged") < place("chat/turnComplete"),
        "{seen:?}"
    );
    assert!(place("session/configChanged").is_some(), "{seen:?}");
    assert!(place("chat/configChanged").is_some(), "{seen:?}");
}

#[tokio::test]
async fn a_model_s_settings_go_to_the_agent_with_it() {
    let mut agent = start(profile()).await;
    let model = |config: Value| json!({"id": "large", "config": config});
    let hard = model(json!({"effort": "high"}));
    assert_eq!(send(&mut agent, turn("t1", hard.clone())).await, None);
    ended(&agent, 1).await;
    // The model first: it can bring or reset the others.
    assert_eq!(asked(&agent), ["model=large", "effort=high", "prompt"]);
    assert_eq!(send(&mut agent, turn("t2", hard)).await, None);
    ended(&agent, 2).await;
    assert_eq!(asked(&agent)[3..], ["prompt"]);
    assert_eq!(
        send(&mut agent, turn("t3", model(json!({"effort": "low"})))).await,
        None
    );
    ended(&agent, 3).await;
    assert_eq!(asked(&agent)[4..], ["effort=low", "prompt"]);

    for (config, why) in [
        (json!({"speed": "fast"}), "no setting \"speed\""),
        (json!({"effort": "most"}), "not one of the choices"),
        (json!({"effort": 3}), "takes a string"),
        (json!({"model": "small"}), "\"small\" in its settings"),
    ] {
        let refused = send(&mut agent, turn("t4", model(config))).await;
        assert!(
            refused.as_ref().is_some_and(|said| said.contains(why)),
            "{refused:?}"
        );
    }
    // Only the agent knows whether another model has it.
    let other = json!({"id": "small", "config": {"speed": "fast"}});
    assert_eq!(send(&mut agent, turn("t4", other)).await, None);
    let failed = ended(&agent, 4).await[3].to_string();
    assert!(
        failed.contains("speed (the agent has no such setting)"),
        "{failed}"
    );
    assert_eq!(agent.sent("session/prompt").len(), 3);
}

#[tokio::test]
async fn a_message_does_not_go_out_when_the_agent_will_not_have_its_model() {
    // It says no, or stays with the model it has.
    let refuses = json!({"session/set_config_option": {"error": {"code": -32000, "message": "not on your plan"}}});
    for (key, how, why) in [
        ("on", refuses, "not on your plan"),
        (
            "settles_on",
            json!({"large": "small"}),
            "the agent set it to \\\"small\\\" instead",
        ),
    ] {
        let mut profile = profile();
        profile[key] = how;
        let mut agent = start(profile).await;
        assert_eq!(
            send(&mut agent, turn("t1", json!({"id": "large"}))).await,
            None
        );
        let failed = ended(&agent, 1).await[0].clone();
        assert_eq!(failed["state"], "error", "{failed}");
        assert!(failed.to_string().contains(why), "{failed}");
        assert_eq!(agent.sent("session/prompt"), Vec::<Value>::new());
        assert_eq!(agent.setting("model"), Some(json!("small")));
        // The next one is not held back by that.
        assert_eq!(send(&mut agent, turn("t2", Value::Null)).await, None);
        ended(&agent, 2).await;
        assert_eq!(agent.sent("session/prompt").len(), 1);
    }
}

/// Codex takes `gpt` and says that it has `gpt-5`.
#[tokio::test]
async fn an_agents_own_name_for_the_model_will_do() {
    let mut profile = profile();
    profile["settles_on"] = json!({"large": "large-2026"});
    let mut agent = start(profile).await;
    assert_eq!(
        send(&mut agent, turn("t1", json!({"id": "large"}))).await,
        None
    );
    ended(&agent, 1).await;
    assert_eq!(asked(&agent), ["model=large", "prompt"]);
    assert_eq!(agent.setting("model"), Some(json!("large-2026")));
}

/// One that falls back to another model it offers does not have the one asked
/// for, the first time or later.
#[tokio::test]
async fn a_message_does_not_go_to_another_offered_model_the_agent_falls_back_to() {
    for config in [Value::Null, json!({"effort": "high"})] {
        let mut profile = profile();
        profile["session"]["configOptions"][1] =
            select("model", "small", &["small", "medium", "large"]);
        profile["settles_on"] = json!({"large": "medium"});
        let mut agent = start(profile).await;
        let mut large = json!({"id": "large"});
        if !config.is_null() {
            large["config"] = config;
        }
        for (count, id) in [(1, "t1"), (2, "t2")] {
            assert_eq!(send(&mut agent, turn(id, large.clone())).await, None);
            let failed = ended(&agent, count).await[count - 1].clone();
            assert_eq!(failed["state"], "error", "{failed}");
            let why = "the agent set it to \\\"medium\\\" instead";
            assert!(failed.to_string().contains(why), "{failed}");
            assert_eq!(agent.sent("session/prompt"), Vec::<Value>::new());
            assert_eq!(agent.setting("model"), Some(json!("medium")));
        }
        // One that names none goes to what the chat shows.
        assert_eq!(send(&mut agent, turn("t3", Value::Null)).await, None);
        ended(&agent, 3).await;
        assert_eq!(agent.sent("session/prompt").len(), 1);
    }
}

/// The agent has a model under its own name: one that asks for it again gets it.
#[tokio::test]
async fn a_model_the_agent_has_under_its_own_name_can_be_asked_for_again() {
    let mut profile = profile();
    profile["settles_on"] = json!({"large": "large-2026"});
    profile["hold_turn"] = json!(true);
    let mut agent = start(profile).await;
    let large = || json!({"id": "large"});
    let ends = |id: &str| json!({"type": "chat/turnCancelled", "turnId": id, "duration": 1});
    // One that names a setting too has both checked once the agent has them.
    let hard = json!({"id": "large", "config": {"effort": "high"}});
    assert_eq!(send(&mut agent, turn("t1", hard)).await, None);
    eventually(|| agent.sent("session/prompt").len() == 1).await;
    assert_eq!(send(&mut agent, ends("t1")).await, None);
    ended(&agent, 1).await;
    assert_eq!(send(&mut agent, turn("t2", large())).await, None);
    eventually(|| agent.sent("session/prompt").len() == 2).await;
    assert_eq!(send(&mut agent, ends("t2")).await, None);
    ended(&agent, 2).await;
    // Nor is that another model for a steer, also into a turn that named none.
    assert_eq!(send(&mut agent, turn("t3", Value::Null)).await, None);
    eventually(|| agent.sent("session/prompt").len() == 3).await;
    let steer = pending("steering", "p1", large());
    assert_eq!(send(&mut agent, steer).await, None);
    eventually(|| agent.sent("_session/steering").len() == 1).await;
    assert_eq!(
        asked(&agent),
        ["model=large", "effort=high", "prompt", "prompt", "prompt"]
    );
    // The person asks for it in the settings.
    assert_eq!(agent.set(json!({"model": "large"})).await, None);
    eventually(|| asked(&agent).len() == 6).await;
    eventually(|| agent.setting("model") == Some(json!("large-2026"))).await;
    let state = agent.dispatcher.session_state(SESSION).unwrap();
    let told = serde_json::to_value(state.meta).unwrap()["acp"]["error"].clone();
    assert_eq!(told, Value::Null);
}

/// Also once Labby and the agent have started again, which then has its first
/// model and no such choice.
#[tokio::test]
async fn an_agents_own_name_for_a_model_outlives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteSessionStore::memory()
        .unwrap()
        .with_sealer(Arc::new(FlakySealer(Arc::default())));
    let mut profile = profile();
    profile["settles_on"] = json!({"large": "large-2026"});
    profile["on"] = json!({"session/load": {"result": profile["session"]}});
    let agent = || {
        let (spec, _) = scripted_agent(dir.path(), MOCK_AGENT, &profile);
        BTreeMap::from([("helper".to_owned(), spec)])
    };
    let mut first = connect_over(dir.path(), store.clone(), agent(), "helper").await;
    create_folderless(&mut first, json!({})).await;
    open_chat(&mut first).await;
    let large = json!({"id": "large"});
    assert_eq!(send(&mut first, turn("t1", large.clone())).await, None);
    ended(&first, 1).await;
    let id = SessionId::new("e2e");
    for _ in 0..200 {
        let kept = store.get_extras(&id).await.unwrap();
        if kept.settings.get("model") == Some(&json!("large-2026"))
            && kept.own_names != crate::OwnNames::default()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    first.runtime.shutdown().await;

    let mut again = connect_over(dir.path(), store.clone(), agent(), "helper").await;
    open_chat(&mut again).await;
    let before = serde_json::to_value(again.dispatcher.chat_state(&again.chat).unwrap()).unwrap();
    let before = before["turns"].as_array().unwrap().len();
    assert_eq!(send(&mut again, turn("t2", large)).await, None);
    let turns = ended(&again, before + 1).await;
    let last = turns.last().unwrap();
    assert_eq!(last["state"], "complete", "{last}");
    assert_eq!(again.setting("model"), Some(json!("large-2026")));
    let asked = asked(&again);
    let now = asked.iter().rposition(|one| one == "model=large");
    assert_eq!(
        asked[now.unwrap()..],
        ["model=large", "prompt"],
        "{asked:?}"
    );
}

#[tokio::test]
async fn messages_sent_in_one_go_each_get_their_model() {
    let mut agent = start(profile()).await;
    assert_eq!(
        send(&mut agent, turn("t1", json!({"id": "large"}))).await,
        None
    );
    for (id, model) in [("q1", "small"), ("q2", "large"), ("q3", "large")] {
        assert_eq!(
            send(&mut agent, pending("queued", id, json!({"id": model}))).await,
            None
        );
    }
    let turns = ended(&agent, 4).await;
    assert_eq!(
        asked(&agent),
        [
            "model=large",
            "prompt",
            "model=small",
            "prompt",
            "model=large",
            "prompt",
            "prompt"
        ]
    );
    let models: Vec<_> = turns
        .iter()
        .map(|turn| &turn["message"]["model"]["id"])
        .collect();
    assert_eq!(models, ["large", "small", "large", "large"]);
}

#[tokio::test]
async fn a_running_turn_takes_no_steer_to_another_model() {
    let mut profile = profile();
    profile["hold_turn"] = json!(true);
    let mut agent = start(profile).await;
    assert_eq!(
        send(&mut agent, turn("t1", json!({"id": "large"}))).await,
        None
    );
    // Right behind it: the agent may not have the turn's model yet.
    let same = pending("steering", "p1", json!({"id": "large"}));
    assert_eq!(send(&mut agent, same).await, None);
    eventually(|| agent.sent("session/prompt").len() == 1).await;
    for model in [
        json!({"id": "small"}),
        json!({"id": "large", "config": {"effort": "high"}}),
    ] {
        let refused = send(&mut agent, pending("steering", "p2", model)).await;
        assert!(refused.unwrap().contains("in the middle of a turn"));
    }
    eventually(|| agent.sent("_session/steering").len() == 1).await;
    // It is for when the turn is over.
    let queued = pending("queued", "q1", json!({"id": "small"}));
    assert_eq!(send(&mut agent, queued).await, None);
    assert_eq!(asked(&agent), ["model=large", "prompt"]);
}

#[tokio::test]
async fn a_steer_with_no_turn_to_go_into_brings_its_model() {
    let mut agent = start(profile()).await;
    let steer = pending("steering", "p1", json!({"id": "large"}));
    assert_eq!(send(&mut agent, steer).await, None);
    ended(&agent, 1).await;
    assert_eq!(asked(&agent), ["model=large", "prompt"]);
}

/// Nobody asks an agent of one's own what it offers, so its last session says.
#[tokio::test]
async fn an_agent_with_no_accounts_lists_the_models_of_its_last_session() {
    let mut profile = profile();
    profile["session"]["configOptions"][1]["options"][0]["description"] = json!("Quick");
    let mut agent = start(profile).await;
    let root = agent
        .call("subscribe", json!({"channel": "ahp-root://"}))
        .await;
    assert_eq!(
        root["result"]["snapshot"]["state"]["agents"][0]["models"],
        json!([
            {"id": "small", "provider": "helper", "name": "small", "_meta": {"description": "Quick"}},
            {"id": "large", "provider": "helper", "name": "large"},
        ]),
        "{root}"
    );
}

/// Its first session is also when it first says what it offers.
#[tokio::test]
async fn clients_are_told_the_first_models_of_an_agent_with_no_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteSessionStore::memory().unwrap();
    let (spec, _) = scripted_agent(dir.path(), MOCK_AGENT, &profile());
    let agents = BTreeMap::from([("helper".to_owned(), spec)]);
    let mut agent = connect_over(dir.path(), store, agents, "helper").await;
    create_folderless(&mut agent, json!({})).await;
    loop {
        let action = agent.next_action().await;
        if action["type"] == "root/agentsChanged" {
            let models = &action["agents"][0]["models"];
            assert_eq!(models[1]["id"], "large", "{action}");
            break;
        }
    }
}

/// A restarted agent has its own model again until it is set back.
#[tokio::test]
async fn a_message_s_model_outlives_its_agent() {
    let mut agent = start(profile()).await;
    assert_eq!(
        send(&mut agent, turn("t1", json!({"id": "large"}))).await,
        None
    );
    ended(&agent, 1).await;
    let state = agent.dispatcher.session_state(SESSION).unwrap();
    assert_eq!(state.config.unwrap().values["model"], "large");
    let kept = agent.dispatcher.kept_settings(SESSION);
    assert_eq!(kept.get("model"), Some(&json!("large")));
}
