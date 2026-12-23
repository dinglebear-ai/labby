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

/// [`exited_in_plan_mode`], with an agent given 100 ms to take a setting.
async fn slow_exited_in_plan_mode() -> Fixture {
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
    f
}

#[tokio::test]
async fn a_slow_answer_while_settings_go_back_does_not_forget_them() {
    let mut f = slow_exited_in_plan_mode().await;
    f.adapter.hold_config(true);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| told(f, "settingsLost")).await;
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

/// Whether a turn that ended says `words`.
fn told(f: &Fixture, words: &str) -> bool {
    serde_json::to_string(&f.chat_state().turns)
        .unwrap()
        .contains(words)
}

#[tokio::test]
async fn a_setting_that_stops_the_agent_twice_is_not_asked_for_again() {
    let mut f = exited_in_plan_mode().await;
    f.adapter.hold_config(true);
    for (nth, id) in [(2, "t1"), (3, "t2")] {
        assert_eq!(kept(&f)["mode"], "plan");
        f.dispatch(turn(id)).await;
        f.eventually(|f| f.adapter.calls("session/set_mode").len() == nth)
            .await;
        f.mapper.events.send(exit(&f)).await.unwrap();
        f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    }
    // The turn ended with its agent, so the next message says what was lost.
    f.eventually(|f| kept(f).is_empty()).await;
    f.dispatch(turn("t3")).await;
    f.eventually(|f| told(f, "will not be asked for again"))
        .await;
    f.start_turn("t4").await;
    assert_eq!(f.adapter.calls("session/set_mode").len(), 3);
    assert_eq!(f.adapter.calls("session/prompt").len(), 1);
}

#[tokio::test]
async fn a_setting_that_goes_back_after_one_crash_starts_with_a_clean_slate() {
    let mut f = exited_in_plan_mode().await;
    for (nth, id) in [(2, "t1"), (4, "t3")] {
        f.adapter.hold_config(true);
        f.dispatch(turn(id)).await;
        f.eventually(|f| f.adapter.calls("session/set_mode").len() == nth)
            .await;
        f.mapper.events.send(exit(&f)).await.unwrap();
        f.eventually(|f| f.chat_state().active_turn.is_none()).await;
        assert_eq!(kept(&f)["mode"], "plan");
        f.adapter.hold_config(false);
        f.start_turn(&format!("{id}-again")).await;
        assert_eq!(f.setting("mode"), "plan");
        f.mapper.events.send(exit(&f)).await.unwrap();
        f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    }
}

#[tokio::test]
async fn a_setting_the_agent_runs_with_but_does_not_list_is_no_loss() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.pump();
    f.host
        .dispatcher()
        .keep_settings(SESSION, json!({"model": "preview"}).as_object().unwrap());
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    let mut result = agent_with_modes();
    result["configOptions"][0]["currentValue"] = json!("preview");
    f.adapter.answer("start", result);
    f.start_turn("t1").await;
    assert_eq!(f.adapter.calls("session/set_config_option").len(), 0);
    assert_eq!(kept(&f)["model"], "preview");
}

#[tokio::test]
async fn a_value_that_only_another_setting_brings_goes_back_after_it() {
    let options = |model: &str, efforts: &[&str]| {
        json!({"configOptions": [
            select("effort", "low", efforts), select("model", model, &["big", "small"]),
        ]})
    };
    let wanted = json!({"effort": "high", "model": "small"});
    let mut f = Fixture::started_with(options("big", &["low"])).await;
    f.pump();
    f.host
        .dispatcher()
        .keep_settings(SESSION, wanted.as_object().unwrap());
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;

    // The agent dies on the model, so its effort levels never come: neither
    // is forgotten.
    f.adapter.hold_config(true);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    assert_eq!(Value::Object(kept(&f)), wanted);

    f.adapter.answer(
        "session/set_config_option",
        options("small", &["low", "high"]),
    );
    f.adapter.hold_config(false);
    f.dispatch(turn("t2")).await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 3)
        .await;
    let sent = f.adapter.calls("session/set_config_option");
    assert_eq!(sent[1]["configId"], "model");
    assert_eq!(sent[2]["configId"], "effort");
    assert_eq!(sent[2]["value"], "high");
}

#[tokio::test]
async fn a_loss_a_settings_change_ran_into_is_shown_before_the_next_message() {
    let mut f = exited_in_plan_mode().await;
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not on this plan"}));
    f.dispatch_on(
        SESSION,
        json!({"type": "session/configChanged", "config": {"model": "sonnet"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| told(f, "mode could not go back to")).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
    // Shown once: the next one goes.
    f.start_turn("t2").await;
}

#[tokio::test]
async fn a_lost_setting_chosen_again_holds_no_message_back() {
    let mut f = exited_in_plan_mode().await;
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not on this plan"}));
    f.dispatch_on(SESSION, change("auto")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 3)
        .await;
    f.eventually(|f| f.setting("mode") == "default").await;
    f.adapter.answer("session/set_mode", json!({}));
    f.dispatch_on(SESSION, change("auto")).await;
    f.start_turn("t1").await;
    assert_eq!(f.setting("mode"), "auto");
}

#[tokio::test]
async fn a_message_stopped_before_its_turn_came_never_reaches_the_agent() {
    let mut f = exited_in_plan_mode().await;
    f.adapter.hold_config(true);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    // Both are accepted while the agent is still getting its settings back.
    for id in ["t1", "t2"] {
        if id == "t2" {
            f.dispatch(turn("t2")).await;
            f.eventually(|f| {
                f.chat_state()
                    .active_turn
                    .is_some_and(|open| open.id == "t2")
            })
            .await;
        }
        f.dispatch(json!({"type": "chat/turnCancelled", "turnId": id, "duration": 1}))
            .await;
        f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    }
    f.adapter.hold_config(false);
    f.adapter.release_config();
    f.start_turn("t3").await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 1);
}

#[tokio::test]
async fn a_held_notice_outlives_a_stopped_agent() {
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
    f.mapper.lock().get_mut(&f.session).unwrap().stop();
    f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
        .await;
    f.eventually(|f| {
        serde_json::to_string(&f.chat_state().active_turn)
            .unwrap()
            .contains("Low credit")
    })
    .await;
}

#[tokio::test]
async fn a_steering_message_sent_before_a_message_was_held_back_is_held_too() {
    let mut f = exited_in_plan_mode().await;
    f.adapter.hold_config(true);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    f.dispatch(
        json!({"type": "chat/pendingMessageSet", "kind": "steering", "id": "p1",
        "message": {"text": "also", "origin": {"kind": "user"}}}),
    )
    .await;
    f.eventually(|f| f.chat_state().steering_message.is_some())
        .await;
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not on this plan"}));
    f.adapter.release_config();
    f.eventually(|f| f.acp_meta()["pendingId"] == "p1").await;
    assert!(told(&f, "settingsLost"));
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
    // The person has seen why, so the next one goes.
    f.start_turn("t2").await;
}

#[tokio::test]
async fn a_refused_change_of_a_lost_setting_still_shows_the_loss() {
    let mut f = exited_in_plan_mode().await;
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not on this plan"}));
    f.dispatch_on(SESSION, change("auto")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 3)
        .await;
    f.eventually(|f| f.setting("mode") == "default").await;
    f.eventually(|f| f.acp_meta()["method"] == "session/set_mode")
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| told(f, "mode could not go back to")).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
    f.start_turn("t2").await;
}

#[tokio::test]
async fn a_late_answer_that_brings_a_setting_back_leaves_no_loss() {
    let mut f = slow_exited_in_plan_mode().await;
    f.adapter.hold_config(true);
    f.dispatch_on(
        SESSION,
        json!({"type": "session/configChanged", "config": {"model": "sonnet"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    assert_eq!(f.setting("mode"), "default");
    f.adapter.hold_config(false);
    // One waits for the mode and one for the model.
    f.adapter.release_config();
    f.eventually(|f| f.setting("mode") == "plan").await;
    f.adapter.release_config();
    f.start_turn("t1").await;
    assert!(!told(&f, "settingsLost"));
}

#[tokio::test]
async fn a_late_answer_means_the_next_slow_start_is_the_first_again() {
    let mut f = slow_exited_in_plan_mode().await;
    for id in ["t1", "t2"] {
        f.adapter.hold_config(true);
        f.dispatch(turn(id)).await;
        f.eventually(|f| f.chat_state().turns.iter().any(|turn| turn.id == id))
            .await;
        assert!(told(&f, "settingsLost"));
        assert_eq!(kept(&f)["mode"], "plan");
        f.adapter.hold_config(false);
        f.adapter.release_config();
        f.eventually(|f| f.setting("mode") == "plan").await;
        f.mapper.events.send(exit(&f)).await.unwrap();
        f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    }
}

/// [`exited_in_plan_mode`], restarted by a change to `auto` that waits for the
/// agent, which has refused `plan`.
async fn changing_after_a_loss() -> Fixture {
    let mut f = exited_in_plan_mode().await;
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not on this plan"}));
    f.adapter.hold_config(true);
    f.dispatch_on(SESSION, change("auto")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 3)
        .await;
    f
}

fn waits_for_a_change(f: &Fixture) -> bool {
    f.mapper.lock()[&f.session].deferred.is_some()
}

#[tokio::test]
async fn a_message_that_failed_with_its_settings_change_is_not_held_again() {
    let mut f = changing_after_a_loss().await;
    f.dispatch(turn("t1")).await;
    f.eventually(waits_for_a_change).await;
    f.adapter.hold_config(false);
    f.adapter.release_config();
    f.eventually(|f| told(f, "a settings change before it failed"))
        .await;
    f.start_turn("t2").await;
    assert!(!told(&f, "settingsLost"));
}

#[tokio::test]
async fn a_change_that_died_with_the_agent_does_not_hide_the_loss() {
    let mut f = changing_after_a_loss().await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    f.adapter.hold_config(false);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| told(f, "mode could not go back to")).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}

#[tokio::test]
async fn a_refused_change_with_a_newer_one_behind_it_shows_no_loss_yet() {
    let mut f = changing_after_a_loss().await;
    f.dispatch_on(SESSION, change("plan")).await;
    f.eventually(|f| !f.mapper.lock()[&f.session].changes.is_empty())
        .await;
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 4)
        .await;
    f.adapter.answer("session/set_mode", json!({}));
    f.dispatch(turn("t1")).await;
    f.eventually(waits_for_a_change).await;
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert_eq!(f.setting("mode"), "plan");
}

fn steer(words: &str) -> Value {
    json!({"type": "chat/pendingMessageSet", "kind": "steering", "id": "p1",
        "message": {"text": words, "origin": {"kind": "user"}}})
}

/// What reached the agent as a prompt or a steering message.
fn sent(f: &Fixture) -> String {
    json!([
        f.adapter.calls("session/prompt"),
        f.adapter.calls("_session/steering")
    ])
    .to_string()
}

#[tokio::test]
async fn a_steering_message_taken_back_or_edited_while_the_agent_starts_does_not_go() {
    for edit in [false, true] {
        let mut f = exited_in_plan_mode().await;
        f.adapter.hold_config(true);
        f.dispatch(steer("first words")).await;
        f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
            .await;
        if edit {
            f.dispatch(steer("new words")).await;
        } else {
            f.dispatch(
                json!({"type": "chat/pendingMessageRemoved", "kind": "steering", "id": "p1"}),
            )
            .await;
        }
        f.eventually(|f| {
            f.chat_state()
                .steering_message
                .is_none_or(|now| now.message.text == "new words")
        })
        .await;
        f.adapter.hold_config(false);
        f.adapter.release_config();
        if edit {
            f.eventually(|f| sent(f).contains("new words")).await;
        } else {
            f.start_turn("t1").await;
        }
        assert!(!sent(&f).contains("first words"), "{}", sent(&f));
        assert_eq!(f.adapter.calls("session/prompt").len(), 1);
    }
}

#[tokio::test]
async fn two_steering_messages_sent_while_the_agent_starts_both_go() {
    let mut f = exited_in_plan_mode().await;
    f.adapter.hold_prompts();
    f.adapter.hold_config(true);
    f.dispatch(steer("first words")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    let mut second = steer("second words");
    second["id"] = json!("p2");
    f.dispatch(second).await;
    f.eventually(|f| {
        serde_json::to_string(&f.chat_state())
            .unwrap()
            .contains("second words")
    })
    .await;
    f.adapter.hold_config(false);
    f.adapter.release_config();
    f.eventually(|f| sent(f).contains("first words") && sent(f).contains("second words"))
        .await;
}

#[tokio::test]
async fn stop_also_stops_a_steering_message_sent_before_it() {
    let mut f = exited_in_plan_mode().await;
    f.adapter.hold_prompts();
    f.adapter.hold_config(true);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    f.dispatch(steer("instead")).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    f.adapter.hold_config(false);
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 1);
    assert!(sent(&f).contains("instead"));
    assert_eq!(f.adapter.order().last().unwrap(), "session/cancel");
}

#[tokio::test]
async fn choosing_the_value_the_agent_already_has_replaces_the_kept_one() {
    let mut f = slow_exited_in_plan_mode().await;
    f.adapter.hold_config(true);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| told(f, "settingsLost")).await;
    f.adapter.hold_config(false);
    assert_eq!(f.setting("mode"), "default");
    f.dispatch_on(SESSION, change("default")).await;
    f.eventually(|f| kept(f)["mode"] == "default").await;
}
