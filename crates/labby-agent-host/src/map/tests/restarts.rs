//! What a session keeps when its agent stops, crashes or is slow.

use super::*;

const SESSION: &str = "ahp-session:/s1";

fn exit(f: &Fixture) -> ProviderEvent {
    ProviderEvent::Exited {
        session_id: f.session.clone(),
        reason: "crashed".into(),
    }
}

fn change(mode: &str) -> Value {
    json!({"type": "session/configChanged", "config": {"mode": mode}})
}

fn turn(id: &str) -> Value {
    json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "go", "origin": {"kind": "user"}}})
}

/// A pumped session whose agent confirmed the mode `plan` and then exited.
async fn exited_in_plan_mode() -> Fixture {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.pump();
    f.dispatch_on(SESSION, change("plan")).await;
    f.eventually(|f| kept(f).get("mode") == Some(&json!("plan")))
        .await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    f
}

#[tokio::test]
async fn an_agent_that_dies_on_a_starting_setting_is_started_again_by_the_next_message() {
    let mut f = Fixture::build(Store::default()).await;
    f.pump();
    f.adapter.answer("start", agent_with_modes());
    f.adapter.hold_config(true);
    f.call(
        "createSession",
        json!({"channel": SESSION, "provider": "claude", "workingDirectories": ["file:///tmp/work"],
            "config": {"mode": "plan"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| {
        f.host
            .dispatcher()
            .session_state(SESSION)
            .is_some_and(|state| state.lifecycle == ahp_types::state::SessionLifecycle::Ready)
    })
    .await;
    f.adapter.hold_config(false);
    f.watch().await;
    f.start_turn("t1").await;
    assert_eq!(f.adapter.calls("start").len(), 2);
}

#[tokio::test]
async fn a_crash_while_settings_go_back_does_not_forget_them() {
    let mut f = exited_in_plan_mode().await;
    f.adapter.hold_config(true);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    assert_eq!(kept(&f)["mode"], "plan");

    f.adapter.hold_config(false);
    f.start_turn("t2").await;
    assert_eq!(f.adapter.calls("session/set_mode").len(), 3);
    assert_eq!(f.adapter.calls("session/set_mode")[2]["modeId"], "plan");
    assert_eq!(f.setting("mode"), "plan");
    assert_eq!(f.adapter.calls("session/prompt").len(), 1);
}

#[tokio::test]
async fn a_slow_answer_while_settings_go_back_does_not_forget_them() {
    let mut f = Fixture::build(Store::default()).await;
    f.adapter.answer("start", agent_with_modes());
    f.mapper.config_timeout = Duration::from_millis(100);
    f.host = Host::new(
        Limits::default(),
        Store::default(),
        f.adapter.clone(),
        Accounts,
        f.mapper.clone(),
    );
    f.conn = f.host.connect(OwnerId::new("alice"));
    f.pump();
    f.call(
        "initialize",
        json!({"channel": "ahp-root://", "protocolVersions": ["1.1.0"], "clientId": "c2"}),
    )
    .await;
    f.call(
        "createSession",
        json!({"channel": SESSION, "provider": "claude", "workingDirectories": ["file:///tmp/work"]}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("start").len() == 1).await;
    f.watch().await;
    f.dispatch_on(SESSION, change("plan")).await;
    f.eventually(|f| kept(f).get("mode") == Some(&json!("plan")))
        .await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;

    f.adapter.hold_config(true);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| {
        serde_json::to_string(&f.chat_state().turns)
            .unwrap()
            .contains("settingsLost")
    })
    .await;
    assert_eq!(kept(&f)["mode"], "plan");
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}

#[tokio::test]
async fn a_setting_that_another_one_resets_goes_back_too() {
    let options = |model: &str, effort: &str| {
        json!({"configOptions": [
            select("effort", effort, &["low", "high"]), select("model", model, &["big", "small"]),
        ]})
    };
    let mut f = Fixture::started_with(options("big", "low")).await;
    f.pump();
    f.host.dispatcher().keep_settings(
        SESSION,
        json!({"effort": "high", "model": "small"})
            .as_object()
            .unwrap(),
    );
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    // It comes back with the effort already right, and the model change
    // resets that.
    f.adapter.answer("start", options("big", "high"));
    f.adapter
        .answer("session/set_config_option", options("small", "low"));
    f.adapter.hold_config(true);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 2)
        .await;
    f.adapter
        .answer("session/set_config_option", options("small", "high"));
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    let sent = f.adapter.calls("session/set_config_option");
    assert_eq!(sent[1]["configId"], "effort");
    assert_eq!(sent[1]["value"], "high");
    assert_eq!(f.setting("effort"), "high");
    assert_eq!(
        Value::Object(kept(&f)),
        json!({"effort": "high", "model": "small"})
    );
}

#[tokio::test]
async fn a_change_a_restarted_agent_refuses_goes_back_to_the_confirmed_value() {
    let mut f = exited_in_plan_mode().await;
    f.adapter.hold_config(true);
    f.dispatch_on(SESSION, change("auto")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    assert_eq!(f.adapter.calls("session/set_mode")[1]["modeId"], "plan");
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 3)
        .await;
    assert_eq!(f.adapter.calls("session/set_mode")[2]["modeId"], "auto");
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not on this plan"}));
    f.adapter.release_config();
    f.eventually(|f| {
        f.acp_meta()["error"]
            .to_string()
            .contains("not on this plan")
    })
    .await;
    assert_eq!(f.setting("mode"), "plan");
    assert_eq!(kept(&f)["mode"], "plan");
}

#[tokio::test]
async fn a_message_stopped_while_settings_go_back_never_reaches_the_agent() {
    let mut f = exited_in_plan_mode().await;
    f.adapter.hold_config(true);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    f.adapter.hold_config(false);
    f.adapter.release_config();
    f.start_turn("t2").await;
    let prompts = f.adapter.calls("session/prompt");
    assert_eq!(prompts.len(), 1);
    assert_eq!(f.chat_state().turns[0].id, "t1");
    assert_eq!(f.setting("mode"), "plan");
}

#[tokio::test]
async fn a_steering_message_whose_agent_lost_a_setting_says_why_it_did_not_go() {
    let mut f = exited_in_plan_mode().await;
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not on this plan"}));
    f.dispatch(
        json!({"type": "chat/pendingMessageSet", "kind": "steering", "id": "p1",
        "message": {"text": "go", "origin": {"kind": "user"}}}),
    )
    .await;
    f.eventually(|f| f.acp_meta()["pendingId"] == "p1").await;
    let meta = f.acp_meta();
    assert_eq!(meta["method"], "_session/steering");
    assert!(
        meta["error"].to_string().contains("mode could not go back"),
        "{meta}"
    );
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}

#[tokio::test]
async fn a_replayed_settings_update_is_not_the_current_setting() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.change(json!({"mode": "plan"})).await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "auto"}))
        .await;
    f.update(
        json!({"sessionUpdate": "config_option_update", "configOptions": [
        select("model", "sonnet", &["opus", "sonnet"])]}),
    )
    .await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.setting("mode"), "plan");
    assert_eq!(f.setting("model"), "opus");
    assert_eq!(Value::Object(kept(&f)), json!({"mode": "plan"}));
}

#[tokio::test]
async fn a_value_for_no_setting_or_of_the_wrong_type_is_not_kept() {
    let f = Fixture::started_with(json!({"configOptions": [
        select("model", "opus", &["opus", "sonnet"])]}))
    .await;
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}))
        .await;
    assert_eq!(f.setting("mode"), Value::Null);
    assert_eq!(Value::Object(kept(&f)), json!({}));
    // Clients still get it.
    assert!(f.acp_meta().to_string().contains("current_mode_update"));

    let f = Fixture::started_with(agent_with_modes()).await;
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": null}))
        .await;
    assert_eq!(f.setting("mode"), "default");
    assert_eq!(Value::Object(kept(&f)), json!({}));
}

#[tokio::test]
async fn a_notice_after_a_failed_turn_leaves_that_turn_resumable() {
    let mut f = Fixture::started_with(Value::Null).await;
    f.start_turn("t1").await;
    f.host
        .dispatcher()
        .dispatch(
            &f.chat,
            serde_json::from_value(json!({"type": "chat/error", "turnId": "t1", "duration": 1,
                "part": {"kind": "error", "error": {"errorType": "providerExited", "message": "gone"}, "resumable": true}}))
            .unwrap(),
        )
        .unwrap();
    f.mapper.lock().get_mut(&f.session).unwrap().stop();
    f.update(json!({"sessionUpdate": "notice", "severity": "warning", "title": "Low credit"}))
        .await;
    assert_eq!(f.chat_state().turns.last().unwrap().id, "t1");
    f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
        .await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    f.eventually(|f| {
        serde_json::to_string(&f.chat_state().active_turn)
            .unwrap()
            .contains("Low credit")
    })
    .await;
}
