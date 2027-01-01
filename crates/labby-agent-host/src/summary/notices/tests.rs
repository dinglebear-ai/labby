//! Which messages are notices. All of them are made up.

use serde_json::{Map, Value, json};

use super::{Level, Notice, add, of, reading, signed_in, signed_out};

fn update(update: Value) -> Value {
    json!({"method": "session/update", "params": {"sessionId": "s", "update": update}})
}

fn told(acp: &Value) -> Option<(Level, String)> {
    of(acp).map(|notice| (notice.level, notice.text))
}

#[test]
fn what_comes_with_every_message_is_no_notice() {
    for acp in [
        update(
            json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "Hi"}}),
        ),
        update(
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hi"}}),
        ),
        update(
            json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Hm"}}),
        ),
        update(json!({"sessionUpdate": "available_commands_update",
            "availableCommands": [{"name": "plan", "description": "Plan."}]})),
        update(json!({"sessionUpdate": "session_info_update", "title": "Pong"})),
        update(json!({"sessionUpdate": "usage_update", "used": 1, "size": 2})),
        update(json!({"sessionUpdate": "tool_call", "toolCallId": "c", "title": "Terminal"})),
        update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "failed"})),
        update(json!({"sessionUpdate": "config_option_update", "configOptions": []})),
        update(json!({"sessionUpdate": "made_up"})),
        update(json!({"sessionUpdate": "made_up", "status": "completed"})),
        update(json!({"sessionUpdate": "made_up", "status": "unlimited"})),
        // The chat shows this one itself.
        update(json!({"sessionUpdate": "notice", "severity": "warning", "title": "Low credit"})),
        json!({"method": "session/prompt", "result": {"_meta": {"quota": {}}}}),
        json!({"method": "createSession", "workingDirectory": "/x", "note": "none was sent"}),
        json!({"method": "session/status", "params": {"status": "saved"}}),
        // The process's login, which need not be this session's.
        json!({"method": "auth/status_update", "params": {"state": "unauthenticated"}}),
        json!({"method": "_session/steering", "answer": {"result": {"outcome": "injected"}}}),
        json!({"method": "_auth/status_update", "params": {"authStatus": {"kind": "account"}}}),
        json!({"method": "_labby/provider_stderr", "params": {"line": "error: phase=register"}}),
        json!({"method": "_labby/request_settled", "params": {"requestId": 1,
            "method": "elicitation/create", "answer": {"result": {"action": "cancel"}}}}),
        json!({"exited": "the agent stopped"}),
        json!({"unmapped": {"type": "chat/odd"}}),
        Value::Null,
    ] {
        assert_eq!(told(&acp), None, "{acp}");
    }
}

#[test]
fn what_a_person_should_know_is_a_notice() {
    let info = Level::Info;
    let warning = Level::Warning;
    for (acp, level, text) in [
        (
            json!({"method": "session/configChanged", "configId": "model", "error": "no such model"}),
            warning,
            "Labby could not apply the model setting: no such model",
        ),
        (
            json!({"method": "_session/steering",
                "answer": {"pendingId": "p", "error": {"message": "busy"}}}),
            warning,
            "The agent did not take a message sent while it worked: busy",
        ),
        (
            json!({"method": "_session/steering", "answer": {"result": {"outcome": "notRunning"}}}),
            warning,
            "The agent did not take a message sent while it worked: not running",
        ),
        (
            json!({"method": "session/load", "error": "it is open elsewhere"}),
            warning,
            "Labby could not read the earlier messages: it is open elsewhere",
        ),
        (
            json!({"method": "x/y", "error": {"message": "boom"}}),
            warning,
            "Labby could not apply x/y: boom",
        ),
        (
            json!({"method": "session/status", "params": {"status": "open"}}),
            info,
            "Another program has this session open too.",
        ),
        (
            update(
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "image", "data": "x"}}),
            ),
            info,
            "The agent sent a picture that this chat cannot show.",
        ),
        (
            update(json!({"sessionUpdate": "made_up_update", "status": "failed"})),
            warning,
            "session/update made up update: failed",
        ),
        (
            update(json!({"sessionUpdate": "made_up", "status": "rateLimited"})),
            warning,
            "session/update made up: rate limited",
        ),
        (
            json!({"method": "made/up", "params": {"message": "First line\nsecond"}}),
            info,
            "made/up: First line",
        ),
        (
            json!({"method": "made/up", "params": {"run": {"status": "blocked", "statusMessage": "No"}}}),
            warning,
            "made/up: No",
        ),
        (
            json!({"method": "_labby/agent_state",
                "params": {"stopReason": "error", "error": {"message": "Out of credit"}}}),
            warning,
            "agent: Out of credit",
        ),
    ] {
        assert_eq!(told(&acp), Some((level, text.to_owned())), "{acp}");
    }
    assert!(
        of(&json!({"method": "_labby/instructions_in_prompt", "params": {"chars": 9}})).is_some()
    );
    for field in [
        "reason",
        "details",
        "description",
        "title",
        "warning",
        "errorMessage",
    ] {
        let acp = json!({"method": "made/up", "params": {field: "Words"}});
        assert_eq!(of(&acp).unwrap().text, "made/up: Words", "{field}");
    }
}

fn kept(meta: &Map<String, Value>) -> Vec<(&str, &str)> {
    let all = meta["labby"]["notices"].as_array().unwrap();
    all.iter()
        .map(|one| (one["text"].as_str().unwrap(), one["at"].as_str().unwrap()))
        .collect()
}

fn say(text: &str) -> Notice {
    Notice {
        level: Level::Warning,
        text: text.to_owned(),
    }
}

#[test]
fn a_notice_said_again_is_not_listed_twice() {
    let mut meta = Map::new();
    add(&mut meta, &say("a"), Some("t1"), "1");
    add(&mut meta, &say("a"), Some("t1"), "2");
    assert_eq!(kept(&meta), [("a", "1")]);
    add(&mut meta, &say("a"), Some("t2"), "3");
    add(&mut meta, &say("b"), None, "4");
    add(&mut meta, &say("c"), None, "5");
    // Between turns the newer one replaces it.
    add(&mut meta, &say("b"), None, "6");
    add(&mut meta, &say("  "), None, "7");
    assert_eq!(
        kept(&meta),
        [("a", "1"), ("a", "3"), ("c", "5"), ("b", "6")]
    );
    let first = &meta["labby"]["notices"][0];
    assert_eq!(
        (&first["turn"], &first["level"]),
        (&json!("t1"), &json!("warning"))
    );
    assert_eq!(meta["labby"]["notices"][3].get("turn"), None);
}

#[test]
fn the_list_and_each_text_have_a_limit() {
    let mut meta = Map::new();
    for at in 0..20 {
        add(&mut meta, &say(&format!("n{at}")), None, "1");
    }
    let all = kept(&meta);
    assert_eq!((all.len(), all[0].0, all[15].0), (16, "n4", "n19"));
    add(&mut meta, &say(&"é".repeat(5_000)), None, "1");
    assert_eq!(kept(&meta)[15].0.chars().count(), 2_000);
}

#[test]
fn a_secret_in_a_notice_is_taken_out() {
    let mut meta = Map::new();
    let secret = format!("sk-ant-{}", "a1B2".repeat(12));
    add(
        &mut meta,
        &say(&format!("Refused: Bearer {secret}")),
        None,
        "1",
    );
    let text = kept(&meta)[0].0;
    assert!(
        text.starts_with("Refused:") && !text.contains(&secret),
        "{text}"
    );
}

#[test]
fn a_new_read_takes_back_that_the_last_one_failed() {
    let mut meta = Map::new();
    let failed = of(&json!({"method": "session/load", "error": "busy"})).unwrap();
    add(&mut meta, &failed, None, "1");
    reading(&mut meta);
    assert!(meta.is_empty());
}

#[test]
fn a_sign_in_takes_back_that_the_agent_is_signed_out() {
    let mut meta = Map::new();
    let out = signed_out(&json!({"state": "unauthenticated"})).unwrap();
    assert_eq!(signed_out(&json!({"state": "authenticated"})), None);
    add(&mut meta, &out, None, "1");
    add(&mut meta, &say("b"), None, "2");
    signed_in(&mut meta);
    assert_eq!(kept(&meta), [("b", "2")]);
    let mut only = Map::new();
    add(&mut only, &out, None, "1");
    signed_in(&mut only);
    assert!(only.is_empty());
}
