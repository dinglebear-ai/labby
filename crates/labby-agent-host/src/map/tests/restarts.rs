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
    f.eventually(|f| ended_with(f, "settingsLost")).await;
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
    f.eventually(|f| ended_with(f, "will not be asked for again"))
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
    f.eventually(|f| ended_with(f, "mode could not go back to"))
        .await;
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
    assert!(ended_with(&f, "settingsLost"));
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
    f.eventually(|f| ended_with(f, "mode could not go back to"))
        .await;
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
    assert!(!ended_with(&f, "settingsLost"));
}

#[tokio::test]
async fn a_late_answer_means_the_next_slow_start_is_the_first_again() {
    let mut f = slow_exited_in_plan_mode().await;
    for id in ["t1", "t2"] {
        f.adapter.hold_config(true);
        f.dispatch(turn(id)).await;
        f.eventually(|f| f.chat_state().turns.iter().any(|turn| turn.id == id))
            .await;
        assert!(ended_with(&f, "settingsLost"));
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
    f.eventually(|f| ended_with(f, "a settings change before it failed"))
        .await;
    f.start_turn("t2").await;
    assert!(!ended_with(&f, "settingsLost"));
}

#[tokio::test]
async fn a_change_that_died_with_the_agent_does_not_hide_the_loss() {
    let mut f = changing_after_a_loss().await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    f.adapter.hold_config(false);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| ended_with(f, "mode could not go back to"))
        .await;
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
    f.eventually(|f| ended_with(f, "settingsLost")).await;
    f.adapter.hold_config(false);
    assert_eq!(f.setting("mode"), "default");
    f.dispatch_on(SESSION, change("default")).await;
    f.eventually(|f| kept(f)["mode"] == "default").await;
}

/// createSession names the value the agent starts with; the agent comes
/// back with another.
#[tokio::test]
async fn a_starting_setting_the_agent_already_has_is_kept() {
    let mut f = Fixture::build(Store::default()).await;
    f.pump();
    f.adapter.answer("start", agent_with_modes());
    f.call(
        "createSession",
        json!({"channel": SESSION, "provider": "claude", "workingDirectories": ["file:///tmp/work"],
            "config": {"mode": "default"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("start").len() == 1).await;
    f.watch().await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    let mut back = agent_with_modes();
    back["modes"]["currentModeId"] = json!("auto");
    f.adapter.answer("start", back);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    f.eventually(|f| f.setting("mode") == "default").await;
}

/// A change still on its way to the agent hides a loss.
#[tokio::test]
async fn a_change_queued_behind_a_message_does_not_hide_its_loss() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.pump();
    f.host.dispatcher().keep_settings(
        SESSION,
        json!({"mode": "plan", "model": "sonnet"})
            .as_object()
            .unwrap(),
    );
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    f.adapter.hold_config(true);
    f.adapter
        .answer("session/set_config_option", json!({"refuse": "no"}));
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    assert_eq!(f.setting("model"), "opus");
    // The person picks it again while the mode is still going back.
    f.dispatch_on(SESSION, changed(json!({"model": "sonnet"})))
        .await;
    f.eventually(|f| f.setting("model") == "sonnet").await;
    f.adapter.release_config();
    f.eventually(|f| {
        f.adapter.calls("session/set_config_option").len() == 2
            || f.adapter.calls("session/prompt").len() == 1
    })
    .await;
    f.eventually(|f| ended_with(f, "settingsLost")).await;
    assert_eq!(
        f.adapter.calls("session/prompt").len(),
        0,
        "the agent runs opus: {:?}",
        f.adapter.order()
    );
}

/// An agent that offers its mode both as `modes` and as an option of
/// category "mode" under another id.
#[tokio::test]
async fn a_mode_option_under_another_id_replaces_the_modes() {
    let result = |modes: &str, option: &str| {
        let mut select = select("permission_mode", option, &["ask", "plan", "yolo"]);
        select["category"] = json!("mode");
        json!({
            "modes": {"currentModeId": modes, "availableModes": [
                {"id": "ask", "name": "Ask"}, {"id": "plan", "name": "Plan"}, {"id": "yolo", "name": "Yolo"}]},
            "configOptions": [select],
        })
    };
    let mut f = Fixture::started_with(result("ask", "ask")).await;
    f.pump();
    // Two settings for one mode could go back to different values.
    assert_eq!(f.setting("mode"), Value::Null);
    f.dispatch_on(SESSION, change("yolo")).await;
    f.adapter.answer(
        "session/set_config_option",
        json!({"configOptions": result("plan", "plan")["configOptions"]}),
    );
    f.dispatch_on(SESSION, changed(json!({"permission_mode": "plan"})))
        .await;
    f.eventually(|f| kept(f).get("permission_mode") == Some(&json!("plan")))
        .await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    f.adapter.answer("start", result("ask", "ask"));
    f.start_turn("t1").await;
    assert_eq!(f.adapter.calls("session/set_mode").len(), 0);
    let sent = f.adapter.calls("session/set_config_option");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1]["value"], "plan");
}

/// An update of the stopped agent, read after the stop.
#[tokio::test]
async fn an_update_read_after_a_stop_is_not_the_next_agents() {
    let mut f = exited_in_plan_mode().await;
    // As an idle stop leaves it: the last update still in the channel.
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}))
        .await;
    f.start_turn("t1").await;
    // The new agent said "default", so it must be asked for plan.
    assert_eq!(
        f.adapter.calls("session/set_mode").len(),
        2,
        "shown {}, {:?}",
        f.setting("mode"),
        f.adapter.order()
    );
}

/// A change lost with its agent, of a setting it never gave a value for.
#[tokio::test]
async fn a_change_lost_with_the_agent_is_not_shown_as_set() {
    let mut f = Fixture::started_with(json!({"configOptions": [
        {"id": "fast", "name": "Fast", "type": "boolean"}]}))
    .await;
    f.pump();
    f.adapter.hold_config(true);
    f.dispatch_on(SESSION, changed(json!({"fast": true}))).await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    assert_eq!(f.setting("fast"), Value::Null);
}

/// Stopping a waiting message whose change of a lost setting failed: the
/// next message still says what was lost.
#[tokio::test]
async fn a_loss_told_to_a_message_that_was_stopped_still_shows() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.pump();
    f.host
        .dispatcher()
        .keep_settings(SESSION, json!({"mode": "plan"}).as_object().unwrap());
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    f.adapter
        .answer("session/set_mode", json!({"refuse": "not on this plan"}));
    // The start loses plan; then the mode is refused while the model waits.
    f.dispatch_on(SESSION, changed(json!({"model": "sonnet"})))
        .await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.adapter.hold_config(true);
    f.dispatch_on(SESSION, change("auto")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 2)
        .await;
    f.dispatch_on(SESSION, changed(json!({"model": "opus"})))
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 2)
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    f.adapter.hold_config(false);
    f.adapter.release_config();
    tokio::time::sleep(Duration::from_millis(150)).await;
    f.dispatch(turn("t2")).await;
    f.eventually(|f| ended_with(f, "mode")).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}

/// The same through the idle stop: the agent's last update is written
/// while it is closed and read after.
#[tokio::test]
async fn the_last_update_of_an_idle_stopped_agent_is_not_the_next_agents() {
    let mut f = Fixture::build(Store::default()).await;
    f.adapter.answer("start", agent_with_modes());
    f.host = Host::new(
        Limits {
            idle_timeout: Duration::from_millis(100),
            reap_interval: Duration::from_millis(20),
            ..Limits::default()
        },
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
    f.call("createSession", json!({"channel": SESSION, "provider": "claude", "workingDirectories": ["file:///tmp/work"]})).await;
    f.eventually(|f| f.adapter.calls("start").len() == 1).await;
    f.watch().await;
    f.dispatch_on(SESSION, change("plan")).await;
    f.eventually(|f| kept(f).get("mode") == Some(&json!("plan")))
        .await;
    *f.adapter.last_words.lock().unwrap() = Some((
        f.mapper.events.clone(),
        ProviderEvent::Notification {
            session_id: f.session.clone(),
            method: "session/update".into(),
            params: json!({"update": {"sessionUpdate": "current_mode_update", "currentModeId": "plan"}}),
        },
    ));
    let chat = f.chat.clone();
    for channel in [SESSION, chat.as_str()] {
        f.conn
            .inbound
            .send(
                json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": channel}})
                    .to_string(),
            )
            .await
            .unwrap();
    }
    f.host.run_reaper();
    f.eventually(|f| f.adapter.calls("close").len() == 1).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    f.start_turn("t1").await;
    assert_eq!(
        f.adapter.calls("session/set_mode").len(),
        2,
        "shown {}, {:?}",
        f.setting("mode"),
        f.adapter.order()
    );
}

#[tokio::test]
async fn an_update_of_a_start_that_failed_is_not_the_next_agents() {
    let mut f = exited_in_plan_mode().await;
    let update = ProviderEvent::Notification {
        session_id: f.session.clone(),
        method: "session/update".into(),
        params: json!({"update": {"sessionUpdate": "current_mode_update", "currentModeId": "plan"}}),
    };
    *f.adapter.last_words.lock().unwrap() = Some((f.mapper.events.clone(), update));
    f.adapter.answer("start", json!({"refuse": "not now"}));
    f.dispatch(turn("t1")).await;
    f.eventually(|f| ended_with(f, "not now")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].early_mode.is_some())
        .await;
    f.adapter.answer("start", agent_with_modes());
    f.start_turn("t2").await;
    assert_eq!(f.adapter.calls("session/set_mode").len(), 2);
}

#[tokio::test]
async fn a_mode_update_sets_the_option_that_holds_the_mode() {
    let mut option = select("permission_mode", "ask", &["ask", "plan"]);
    option["category"] = json!("mode");
    let f = Fixture::started_with(json!({"configOptions": [option]})).await;
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}))
        .await;
    assert_eq!(f.setting("permission_mode"), "plan");
    assert_eq!(kept(&f)["permission_mode"], "plan");
}

/// A mode or option list the agent sends before its session result is newer
/// than the result, and the later of the two counts.
#[tokio::test]
async fn an_early_mode_update_sets_the_option_that_holds_the_mode() {
    let options = |mode: &str| {
        let mut option = select("permission_mode", mode, &["ask", "plan", "yolo"]);
        option["category"] = json!("mode");
        json!([option])
    };
    let mode = json!({"sessionUpdate": "current_mode_update", "currentModeId": "yolo"});
    let list = json!({"sessionUpdate": "config_option_update", "configOptions": options("plan")});
    for (updates, now) in [
        (vec![&mode], "yolo"),
        (vec![&list, &mode], "yolo"),
        (vec![&mode, &list], "plan"),
    ] {
        let f = Fixture::started_with(json!({"configOptions": options("ask")})).await;
        Mapper::<Adapter>::session_detached(&f.mapper, &f.host.dispatcher(), &f.session);
        for update in updates {
            f.update(update.clone()).await;
        }
        let start = json!({
            "modes": {"currentModeId": "ask", "availableModes": []},
            "configOptions": options("ask"),
        });
        let result = Mapper::<Adapter>::session_attached(&f.mapper, &f.session, start);
        assert_eq!(result["configOptions"][0]["currentValue"], now);
        let confirmed = Mapper::<Adapter>::confirmed(&f.mapper, &f.session);
        assert_eq!(confirmed["permission_mode"], now);
    }
}

fn settings(config: Value) -> Value {
    json!({"type": "session/configChanged", "config": config})
}

/// Neither change shows as set when the agent that never took it is gone.
#[tokio::test]
async fn changes_an_agent_that_cannot_start_never_took_go_back() {
    let mut f = exited_in_plan_mode().await;
    f.adapter.answer("start", json!({"refuse": "not now"}));
    f.dispatch_on(SESSION, change("auto")).await;
    f.dispatch_on(SESSION, settings(json!({"model": "sonnet"})))
        .await;
    f.eventually(|f| f.adapter.calls("start").len() == 3).await;
    f.eventually(|f| f.setting("mode") == "plan" && f.setting("model") == "opus")
        .await;
    f.dispatch_on(SESSION, change("auto")).await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| ended_with(f, "not now")).await;
    f.eventually(|f| f.setting("mode") == "plan").await;
}

/// The change came before the message, so the message runs under it.
#[tokio::test]
async fn a_change_lost_to_a_failed_start_is_made_on_the_next_one() {
    let mut f = exited_in_plan_mode().await;
    let before = f.adapter.calls("session/set_mode").len();
    f.adapter.answer(
        "start",
        json!({"refuse": "not now", "then": agent_with_modes()}),
    );
    f.dispatch_on(SESSION, change("auto")).await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    let set = f.adapter.calls("session/set_mode");
    // The first is the change that found no agent.
    assert_eq!(
        set.last().unwrap()["modeId"],
        "auto",
        "{:?}",
        &set[before..]
    );
    assert_eq!(f.setting("mode"), "auto");
}

/// The person changed the mode before the message, and was not told that the
/// agent never took it.
#[tokio::test]
async fn a_change_lost_to_a_crash_is_made_before_the_message_goes() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.pump();
    f.adapter.hold_config(true);
    f.dispatch_on(SESSION, change("plan")).await;
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    assert_eq!(f.setting("mode"), "default");
    f.adapter.hold_config(false);

    // A start that fails in between does not lose it either.
    f.adapter.answer(
        "start",
        json!({"refuse": "not now", "then": agent_with_modes()}),
    );
    let resume = json!({"type": "chat/turnResume", "turnId": "t1"});
    f.dispatch(resume.clone()).await;
    f.eventually(|f| ended_with(f, "not now")).await;
    f.dispatch(resume).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert_eq!(
        f.adapter.order(),
        [
            "start",
            "session/set_mode",
            "start",
            "start",
            "session/set_mode",
            "session/prompt"
        ]
    );
    assert_eq!(f.adapter.calls("session/set_mode")[1]["modeId"], "plan");
    assert_eq!(f.setting("mode"), "plan");
}

/// One part of a change can remove the setting another part set.
#[tokio::test]
async fn a_message_behind_a_change_that_removes_its_own_setting_is_not_sent() {
    let both = |effort: &str, model: &str| {
        json!({"configOptions": [
            select("effort", effort, &["low", "high"]),
            select("model", model, &["big", "small"]),
        ]})
    };
    let mut f = Fixture::started_with(both("low", "big")).await;
    f.pump();
    f.adapter.hold_config(true);
    f.dispatch_on(
        SESSION,
        settings(json!({"effort": "high", "model": "small"})),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    f.adapter
        .answer("session/set_config_option", both("high", "big"));
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 2)
        .await;
    f.adapter.answer(
        "session/set_config_option",
        json!({"configOptions": [select("model", "small", &["big", "small"])]}),
    );
    f.adapter.hold_config(false);
    f.adapter.release_config();
    f.eventually(|f| ended_with(f, "was not sent")).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}

/// Stop on the first message does not make the change behind it whole.
#[tokio::test]
async fn a_message_after_a_stopped_one_still_waits_for_the_whole_change() {
    let mut f = Fixture::started_with(agent_with_modes()).await;
    f.pump();
    f.adapter.hold_config(true);
    f.adapter
        .answer("session/set_config_option", json!({"refuse": "no"}));
    f.dispatch_on(
        SESSION,
        settings(json!({"mode": "plan", "model": "sonnet"})),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    f.adapter.release_config();
    f.eventually(|f| f.adapter.calls("session/set_mode").len() == 1)
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_none())
        .await;
    f.dispatch(turn("t2")).await;
    f.eventually(|f| f.mapper.lock()[&f.session].deferred.is_some())
        .await;
    f.adapter.release_config();
    f.eventually(|f| ended_with(f, "was not sent")).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);
}

/// A chat removed while its history is read lets go of its agent, and of its
/// turn to be read.
#[tokio::test]
async fn a_chat_removed_while_it_is_read_lets_its_agent_go() {
    let mut f = Fixture::restored().await;
    let chat = f.chat.clone();
    // Nothing reads the agent's events yet, as when a long replay is queued.
    f.call("subscribe", json!({"channel": chat})).await;
    f.eventually(|f| f.adapter.calls("start").len() == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let gone = f.call("disposeSession", json!({"channel": SESSION})).await;
    assert!(gone.get("error").is_none(), "{gone}");
    f.pump();
    f.eventually(|f| f.adapter.calls("close").len() == 1).await;
}

/// A message sent while a chat is read never got to the agent that read it, so
/// it does not end with that agent.
#[tokio::test]
async fn a_message_outlives_the_agent_that_only_read_the_chat() {
    let mut f = Fixture::restored().await;
    let chat = f.chat.clone();
    f.call("subscribe", json!({"channel": chat})).await;
    f.eventually(|f| f.adapter.calls("start").len() == 1).await;
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.chat_state().active_turn.is_some()).await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.pump();
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
}

/// Each agent ends, the copy's too, though nobody waits for its history.
#[tokio::test]
async fn a_session_removed_while_a_chat_is_copied_lets_both_agents_go() {
    let mut f = Fixture::restored().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    for (kind, id, text) in [
        ("user_message_chunk", "u1", "hello"),
        ("agent_message_chunk", "m1", "hi"),
    ] {
        let content = json!({"type": "text", "text": text});
        f.update(json!({"sessionUpdate": kind, "messageId": id, "content": content}))
            .await;
    }
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let last = f.chat_state().turns[0].id.clone();
    let source = json!({"kind": "fork", "chat": f.chat, "turnId": last});
    let copy = json!({"channel": SESSION, "chat": "ahp-chat:/copy", "source": source});
    let ask = json!({"jsonrpc": "2.0", "id": 900, "method": "createChat", "params": copy});
    f.conn.inbound.send(ask.to_string()).await.unwrap();
    f.eventually(|f| f.adapter.calls("start").len() + f.adapter.calls("fork").len() > 0)
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let gone = f.call("disposeSession", json!({"channel": SESSION})).await;
    assert!(gone.get("error").is_none(), "{gone}");
    f.pump();
    f.eventually(|f| f.adapter.calls("close").len() == 2).await;
}

#[tokio::test]
async fn a_labby_that_stops_says_so_in_the_replies_it_cuts_off() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(text_chunk("agent_message_chunk", "once upon"))
        .await;
    f.host.dispatcher().end_sessions().await;
    // The agent goes with Labby, and what it says last changes nothing.
    f.update(text_chunk("agent_message_chunk", " a time")).await;
    f.feed(exit(&f)).await;
    let turns = serde_json::to_value(&f.chat_state().turns).unwrap();
    let parts = &turns[0]["responseParts"];
    assert_eq!(turns[0]["state"], "error");
    assert_eq!(parts[0]["content"], "once upon");
    assert_eq!(parts[1]["error"]["errorType"], "hostStopped");
    let message = parts[1]["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("Labby stopped"), "{message}");
    assert!(!turns.to_string().contains("crashed"));
}

/// A message can still come in while Labby stops its agents.
#[tokio::test]
async fn a_reply_that_starts_while_labby_stops_says_so_too() {
    let mut f = Fixture::new().await;
    f.pump();
    f.adapter.hold_prompts();
    f.host.dispatcher().end_sessions().await;
    f.start_turn("t1").await;
    f.mapper.events.send(exit(&f)).await.unwrap();
    f.eventually(|f| f.chat_state().turns.len() == 1).await;
    let turn = format!("{:?}", f.chat_state().turns[0]);
    assert!(turn.contains("hostStopped"), "{turn}");
}

/// One message of a replay, as an agent names it.
fn said(kind: &str, id: &str, text: &str) -> Value {
    json!({"sessionUpdate": kind, "messageId": id, "content": {"type": "text", "text": text}})
}

/// Codex leaves out what a stopped reply had written.
#[tokio::test]
async fn a_replayed_message_with_no_answer_is_not_joined_to_the_next() {
    let f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(said("user_message_chunk", "m1", "count ")).await;
    f.update(said("user_message_chunk", "m1", "to 400")).await;
    f.update(said("user_message_chunk", "m2", "say mango"))
        .await;
    f.update(said("agent_message_chunk", "m3", "mango")).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let turns = f.chat_state().turns;
    let asked: Vec<_> = turns
        .iter()
        .map(|turn| turn.message.text.as_str())
        .collect();
    assert_eq!(asked, ["count to 400", "say mango"]);
    let parts: Vec<_> = turns.iter().map(|turn| turn.response_parts.len()).collect();
    assert_eq!(parts, [0, 1]);
}

/// Claude notes a stop as a message of the person, alone or above the next one.
#[tokio::test]
async fn a_replayed_reply_that_the_person_stopped_shows_as_stopped() {
    for next in ["m3", "m4"] {
        let f = Fixture::new().await;
        f.notify(HISTORY_STARTED_METHOD, json!({})).await;
        f.update(said("user_message_chunk", "m1", "count")).await;
        f.update(said("agent_message_chunk", "m2", "one two")).await;
        let stopped = "[Request interrupted by user]";
        f.update(said("user_message_chunk", "m3", stopped)).await;
        f.update(said("user_message_chunk", next, "say mango"))
            .await;
        f.update(said("agent_message_chunk", "m5", "mango")).await;
        f.notify(HISTORY_LOADED_METHOD, json!({})).await;
        let turns = f.chat_state().turns;
        let shown: Vec<_> = turns
            .iter()
            .map(|turn| (turn.message.text.as_str(), turn.state))
            .collect();
        assert_eq!(
            shown,
            [
                ("count", TurnState::Cancelled),
                ("say mango", TurnState::Complete)
            ]
        );
    }
}

/// The newest reply that Labby keeps for `f`'s chat.
fn marked(f: &Fixture) -> Option<crate::KeptReply> {
    let extras = f.store.1.lock().unwrap();
    extras.get(&f.session)?.replies.last().cloned()
}

/// Another Labby on the same index, with no agent running yet.
async fn restarted(f: &Fixture) -> Fixture {
    let mut after = Fixture::build(f.store.clone()).await;
    after.find_chat().await;
    after
}

/// The conversation as the agent has it: each message, and what answers it.
async fn replay(f: &Fixture, messages: &[(&str, &str)]) {
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    for (at, (question, answer)) in messages.iter().enumerate() {
        let id = format!("m{at}");
        f.update(said("user_message_chunk", &id, question)).await;
        if !answer.is_empty() {
            let id = format!("a{at}");
            f.update(said("agent_message_chunk", &id, answer)).await;
        }
    }
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
}

/// The last turn's texts, and how it ended if that was an error.
fn last_turn(f: &Fixture) -> (Vec<String>, Option<String>) {
    let turn = f.chat_state().turns.pop().unwrap();
    let mut ended = None;
    let mut texts = Vec::new();
    for part in turn.response_parts {
        match part {
            ResponsePart::Markdown(part) => texts.push(part.content),
            ResponsePart::Error(part) => {
                assert_eq!(part.error.error_type, "hostStopped");
                assert_eq!(part.resumable, Some(true));
                ended = Some(part.error.message);
            }
            _ => {}
        }
    }
    assert_eq!(turn.state == TurnState::Error, ended.is_some());
    (texts, ended)
}

/// A session whose reply to "hi" says "once upon" and runs.
async fn telling() -> Fixture {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(text_chunk("agent_message_chunk", "once upon"))
        .await;
    f.eventually(|f| marked(f).is_some()).await;
    f
}

#[tokio::test]
async fn a_reply_is_marked_only_while_it_runs() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t1").await;
    f.eventually(|f| marked(f).is_some()).await;
    let mark = marked(&f).unwrap();
    assert_eq!((mark.turn_id.as_str(), mark.words.len()), ("t1", 0));
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| marked(f).is_none()).await;

    f.adapter.hold_prompts();
    f.start_turn("t2").await;
    f.eventually(|f| marked(f).is_some()).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t2", "duration": 1}))
        .await;
    f.eventually(|f| marked(f).is_none()).await;
}

#[tokio::test]
async fn a_reply_a_stopped_labby_cut_off_comes_back_with_its_words() {
    let f = telling().await;
    f.host.dispatcher().end_sessions().await;
    let before = f.chat_state().turns.pop().unwrap();
    assert_eq!(marked(&f).unwrap().words, ["once upon"], "already written");

    let mut f = restarted(&f).await;
    replay(&f, &[("earlier", "fine"), ("hi", "")]).await;
    let stopped = Some("Labby stopped before this reply was finished".to_owned());
    let once = vec!["once upon".to_owned()];
    assert_eq!(last_turn(&f), (once.clone(), stopped.clone()));
    let turns = f.chat_state().turns;
    assert_eq!(turns[0].state, TurnState::Complete);
    assert_eq!(turns[1].started_at, before.started_at);
    assert_eq!(turns[1].duration, before.duration);

    // Another restart shows it again.
    let again = restarted(&f).await;
    replay(&again, &[("earlier", "fine"), ("hi", "")]).await;
    assert_eq!(last_turn(&again), (once.clone(), stopped));

    // It can go on. Killed before the next word, it still has the first ones.
    f.adapter.hold_prompts();
    let id = f.chat_state().turns[1].id.clone();
    f.dispatch(json!({"type": "chat/turnResume", "turnId": id}))
        .await;
    f.eventually(|f| marked(f).is_some_and(|mark| mark.duration.is_none()))
        .await;
    let killed = restarted(&f).await;
    replay(&killed, &[("earlier", "fine"), ("hi", "")]).await;
    let (texts, ended) = last_turn(&killed);
    assert_eq!(texts, once);
    assert!(ended.unwrap().contains("last words are lost"));
}

#[tokio::test]
async fn a_reply_a_killed_labby_cut_off_says_its_words_are_lost() {
    let f = telling().await;
    let mut f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    let (texts, ended) = last_turn(&f);
    assert_eq!(texts.len(), 0);
    assert!(ended.unwrap().contains("last words are lost"));
    assert_eq!(f.chat_state().turns[0].duration, None);

    // The next message leaves it as it is.
    let id = f.chat_state().turns[0].id.clone();
    f.eventually(|f| marked(f).is_some_and(|kept| kept.turn_id == id))
        .await;
    let mut kept = marked(&f).unwrap();
    // The next one asks the same.
    kept.later = 1;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t2").await;
    f.eventually(|f| marked(f).is_some_and(|mark| mark.turn_id == "t2"))
        .await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| marked(f).is_some_and(|mark| mark == kept))
        .await;
}

/// The agent never got the message, or the person went on with the session in
/// a terminal.
#[tokio::test]
async fn a_finished_reply_is_not_shown_as_cut_off() {
    let f = telling().await;
    f.host.dispatcher().end_sessions().await;
    let f = restarted(&f).await;
    replay(&f, &[("something else", "done")]).await;
    assert_eq!(last_turn(&f), (vec!["done".to_owned()], None));
    f.eventually(|f| marked(f).is_none()).await;
}

#[tokio::test]
async fn what_the_agent_wrote_down_is_not_shown_twice() {
    for (has, shows) in [
        ("once", "once upon"),
        ("once upon", "once upon"),
        // It went on without Labby, so it may be whole.
        ("once upon a time", "once upon a time"),
    ] {
        let f = telling().await;
        f.host.dispatcher().end_sessions().await;
        let f = restarted(&f).await;
        replay(&f, &[("hi", has)]).await;
        let (texts, ended) = last_turn(&f);
        assert_eq!(texts, [shows]);
        assert_eq!(ended.is_some(), shows == "once upon");
    }
}

#[tokio::test]
async fn deleting_a_session_removes_what_was_kept_of_its_reply() {
    let mut f = telling().await;
    f.host.dispatcher().end_sessions().await;
    assert!(marked(&f).is_some());
    f.call("disposeSession", json!({"channel": SESSION})).await;
    f.eventually(|f| f.store.0.lock().unwrap().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(f.store.1.lock().unwrap().is_empty());
}

/// Its agent could not start, or lost its settings.
#[tokio::test]
async fn a_reply_that_could_not_go_on_keeps_its_words() {
    let f = telling().await;
    f.host.dispatcher().end_sessions().await;
    let mut f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    f.adapter.hold_prompts();
    let id = f.chat_state().turns[0].id.clone();
    f.dispatch(json!({"type": "chat/turnResume", "turnId": id}))
        .await;
    f.eventually(|f| marked(f).is_some_and(|mark| mark.duration.is_none()))
        .await;
    fail(&f, &id);
    f.eventually(|f| marked(f).is_some_and(|mark| mark.duration.is_some()))
        .await;
    let f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    assert_eq!(last_turn(&f).0, ["once upon"]);
}

/// Clients stay connected for a moment, with no agent left to answer them.
#[tokio::test]
async fn what_a_client_does_after_the_stop_leaves_the_mark_alone() {
    let mut f = telling().await;
    f.host.dispatcher().end_sessions().await;
    let kept = marked(&f).unwrap();
    f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
        .await;
    f.eventually(|f| f.chat_state().active_turn.is_some()).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    f.host.dispatcher().end_sessions().await;
    assert!(marked(&f).unwrap() == kept);
}

/// Clients put a session at the time its last reply ended.
#[tokio::test]
async fn a_resumed_reply_ends_when_it_ends() {
    let f = telling().await;
    f.host.dispatcher().end_sessions().await;
    let earlier = "2026-01-01T00:00:00Z";
    {
        let mut extras = f.store.1.lock().unwrap();
        let mark = extras.get_mut(&f.session).unwrap().replies.last_mut();
        mark.unwrap().started_at = earlier.to_owned();
    }
    let mut f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    let id = f.chat_state().turns[0].id.clone();
    f.dispatch(json!({"type": "chat/turnResume", "turnId": id}))
        .await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| f.chat_state().active_turn.is_none()).await;
    let turn = f.chat_state().turns.pop().unwrap();
    let start: jiff::Timestamp = earlier.parse().unwrap();
    let ran = jiff::Timestamp::now().as_millisecond() - start.as_millisecond();
    assert_eq!(turn.started_at.as_deref(), Some(earlier));
    assert!((ran - turn.duration.unwrap()).abs() < 60_000);
}

fn texts(parts: &[ResponsePart]) -> Vec<String> {
    let text = |part: &ResponsePart| match part {
        ResponsePart::Markdown(part) => Some(part.content.clone()),
        _ => None,
    };
    parts.iter().filter_map(text).collect()
}

/// Codex leaves the words of a reply that the person stopped out of its replay,
/// and the chat goes on below it.
#[tokio::test]
async fn a_reply_the_person_stopped_comes_back_with_its_words() {
    let f = Fixture::restored().await;
    let record = f.store.0.lock().unwrap().values_mut().next().map(|record| {
        record.provider = ProviderKind::Codex;
    });
    assert!(record.is_some());
    let mut f = restarted(&f).await;
    // "hi" was asked once before, and is asked again below.
    replay(&f, &[("hi", "hello")]).await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.update(text_chunk("agent_message_chunk", "once upon"))
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 7}))
        .await;
    f.eventually(|f| marked(f).is_some_and(|kept| kept.stopped))
        .await;
    let mut f = restarted(&f).await;
    replay(&f, &[("hi", "hello"), ("hi", "")]).await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t2").await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| marked(f).is_some_and(|kept| kept.stopped && kept.later == 1))
        .await;

    for has in ["", "", "once upon a time"] {
        let f = restarted(&f).await;
        replay(&f, &[("hi", "hello"), ("hi", has), ("hi", "bye")]).await;
        let shown: Vec<_> = f
            .chat_state()
            .turns
            .into_iter()
            .map(|turn| (texts(&turn.response_parts), turn.state))
            .collect();
        let own = if has.is_empty() { "once upon" } else { has };
        let expected = [
            (vec!["hello".to_owned()], TurnState::Complete),
            (vec![own.to_owned()], TurnState::Cancelled),
            (vec!["bye".to_owned()], TurnState::Complete),
        ];
        assert_eq!(shown, expected);
        if !has.is_empty() {
            // The agent has them, so nothing is left to keep.
            f.eventually(|f| marked(f).is_none()).await;
        }
    }
}

/// The same message twice, and the agent stopped before it wrote down the
/// second one.
#[tokio::test]
async fn an_earlier_reply_to_the_same_message_is_not_shown_as_cut_off() {
    let f = Fixture::restored().await;
    let mut f = restarted(&f).await;
    replay(&f, &[("hi", "hello")]).await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f.eventually(|f| marked(f).is_some()).await;
    f.host.dispatcher().end_sessions().await;
    let f = restarted(&f).await;
    replay(&f, &[("hi", "hello")]).await;
    assert_eq!(last_turn(&f), (vec!["hello".to_owned()], None));
}

/// End turn `id` with an error that is not Labby's stop.
fn fail(f: &Fixture, id: &str) {
    let failed = json!({
        "type": "chat/error",
        "turnId": id,
        "duration": 1,
        "part": {
            "kind": "error",
            "error": {"errorType": "providerExited", "message": "gone"},
            "resumable": true,
        },
    });
    let failed = serde_json::from_value(failed).unwrap();
    f.host.dispatcher().dispatch(&f.chat, failed).unwrap();
}

/// Ask for the last turn to go on, and wait until that is noted.
async fn resume(f: &mut Fixture) -> String {
    f.adapter.hold_prompts();
    let id = f.chat_state().turns.pop().unwrap().id;
    f.dispatch(json!({"type": "chat/turnResume", "turnId": id}))
        .await;
    let noted =
        |f: &Fixture| marked(f).is_some_and(|kept| kept.duration.is_none() && kept.turn_id == id);
    f.eventually(noted).await;
    id
}

/// The agent has the message twice then, and only the last one was cut off.
#[tokio::test]
async fn a_reply_resumed_after_a_crash_is_cut_off_where_it_went_on() {
    let mut f = telling().await;
    fail(&f, "t1");
    f.eventually(|f| marked(f).is_none()).await;
    resume(&mut f).await;
    f.host.dispatcher().end_sessions().await;
    let f = restarted(&f).await;
    replay(&f, &[("hi", "once"), ("ok", "sure"), ("hi", "")]).await;
    let turns = f.chat_state().turns;
    let ends: Vec<_> = turns.iter().map(|turn| turn.state).collect();
    let [complete, error] = [TurnState::Complete, TurnState::Error];
    assert_eq!(ends, [complete, complete, error]);
}

#[tokio::test]
async fn a_killed_reply_that_could_not_go_on_is_still_cut_off() {
    let f = telling().await;
    let mut f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    let id = resume(&mut f).await;
    fail(&f, &id);
    f.host.dispatcher().end_sessions().await;
    let f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    assert!(last_turn(&f).1.is_some());
}

/// Claude has what the reply said since, but not what it had said before.
#[tokio::test]
async fn a_resumed_reply_that_the_person_stops_keeps_its_first_words() {
    let f = telling().await;
    f.host.dispatcher().end_sessions().await;
    let mut f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    let id = resume(&mut f).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": id, "duration": 7}))
        .await;
    f.eventually(|f| marked(f).is_some_and(|kept| kept.stopped))
        .await;
    let f = restarted(&f).await;
    replay(&f, &[("hi", ""), ("hi", "")]).await;
    let turn = f.chat_state().turns.pop().unwrap();
    assert_eq!(texts(&turn.response_parts), ["once upon"]);
    assert_eq!(turn.state, TurnState::Cancelled);
}

/// A finished reply to the same message must not get them.
#[tokio::test]
async fn words_that_the_person_took_back_are_forgotten() {
    let f = telling().await;
    f.host.dispatcher().end_sessions().await;
    let f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    let cut = serde_json::from_value(json!({"type": "chat/truncated"})).unwrap();
    f.host.dispatcher().dispatch(&f.chat, cut).unwrap();
    assert!(marked(&f).is_some(), "the agent can still refuse");
    f.host.dispatcher().rewind_over(SESSION);
    f.eventually(|f| marked(f).is_none()).await;
}

#[tokio::test]
async fn a_closed_chat_leaves_no_words() {
    let mut f = telling().await;
    f.host.dispatcher().end_sessions().await;
    let gone = f.call("disposeChat", json!({"channel": f.chat})).await;
    assert!(gone.get("error").is_none(), "{gone}");
    f.eventually(|f| marked(f).is_none()).await;
}

/// The next message waits for the end of the stopped turn, and an agent that
/// hangs never reports it.
#[tokio::test]
async fn an_agent_that_hangs_after_a_stop_is_started_again_for_the_next_message() {
    let log = crate::test_log::TestLog::start();
    let mut f = Fixture::build_with(Store::default(), Duration::from_millis(300))
        .await
        .start(Value::Null)
        .await;
    f.pump();
    f.adapter.hold_prompts();
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("close").len() == 1).await;
    f.eventually(|f| f.acp_meta().get("exited").is_some()).await;
    f.dispatch(turn("t2")).await;
    f.eventually(|f| f.adapter.calls("start").len() == 2).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    log.line(&["WARN", "did not end a stopped turn", "session=s1"]);
}

/// A stopped turn of an agent that hangs, whose close takes until it is let go.
async fn hanging() -> Fixture {
    let mut f = Fixture::build_with(Store::default(), Duration::from_millis(200))
        .await
        .start(Value::Null)
        .await;
    f.pump();
    f.adapter.hold_prompts();
    f.adapter
        .holding_close
        .store(true, std::sync::atomic::Ordering::SeqCst);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f
}

fn error_of(f: &Fixture, id: &str) -> Option<String> {
    let turns = f.chat_state().turns;
    let turn = turns.iter().find(|turn| turn.id == id)?;
    Some(serde_json::to_string(turn).unwrap())
}

/// Closing one that hangs takes seconds. Every session's events go through the
/// same loop, and a message must not go to a session that is being closed.
#[tokio::test]
async fn closing_an_agent_that_hangs_holds_up_nothing_else() {
    let mut f = hanging().await;
    f.eventually(|f| f.adapter.calls("close").len() == 1).await;
    f.dispatch(turn("t2")).await;
    // Its late answer to the stopped prompt starts nothing.
    f.adapter.release_prompt();
    let notice = ProviderEvent::Notification {
        session_id: SessionId::new("s1"),
        method: "_vendor/thing".into(),
        params: json!({}),
    };
    f.mapper.events.send(notice).await.unwrap();
    f.eventually(|f| f.acp_meta()["method"] == "_vendor/thing")
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 1);
    f.adapter.held_close.notify_one();
    // The waiting message was not sent, and says so.
    f.eventually(|f| error_of(f, "t2").is_some()).await;
    let said = error_of(&f, "t2").unwrap();
    assert!(said.contains("did not stop"), "{said}");
    assert!(said.contains("send a message to start it again"), "{said}");
    f.dispatch(turn("t3")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    assert_eq!(f.adapter.calls("start").len(), 2);
}

/// Its end must not be told again to the agent that came after it.
#[tokio::test]
async fn an_agent_that_exits_while_it_is_closed_ends_once() {
    let mut f = hanging().await;
    f.eventually(|f| f.adapter.calls("close").len() == 1).await;
    let exited = ProviderEvent::Exited {
        session_id: SessionId::new("s1"),
        reason: "crashed".into(),
    };
    f.mapper.events.send(exited).await.unwrap();
    f.eventually(|f| f.acp_meta()["exited"] == "crashed").await;
    f.dispatch(turn("t2")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    f.adapter.held_close.notify_one();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(f.chat_state().active_turn.is_some(), "the next one runs");
    assert_eq!(f.adapter.calls("close").len(), 1);
}

#[tokio::test]
async fn an_agent_that_cannot_be_closed_is_not_said_to_be() {
    let log = crate::test_log::TestLog::start();
    let f = hanging().await;
    f.adapter.answer("close", json!("still busy"));
    f.eventually(|f| f.adapter.calls("close").len() == 1).await;
    f.adapter.held_close.notify_one();
    f.eventually(|f| f.acp_meta().get("exited").is_some()).await;
    let said = f.acp_meta()["exited"].to_string();
    assert!(said.contains("may still be working"), "{said}");
    assert!(!said.contains("Labby closed it"), "{said}");
    log.line(&[
        "WARN",
        "did not end a stopped turn",
        "still busy",
        "session=s1",
    ]);
}

/// One that reads nothing at all does not even take the request to stop.
#[tokio::test]
async fn an_agent_that_takes_no_stop_is_closed_too() {
    let mut f = Fixture::build_with(Store::default(), Duration::from_millis(200))
        .await
        .start(Value::Null)
        .await;
    f.pump();
    f.adapter.hold_prompts();
    f.adapter
        .holding_cancel
        .store(true, std::sync::atomic::Ordering::SeqCst);
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.acp_meta().get("exited").is_some()).await;
    f.dispatch(turn("t2")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
}

/// A second load begins while the first is still open: only its turns show.
#[tokio::test]
async fn a_history_that_begins_again_replaces_the_first() {
    let mut f = Fixture::new().await;
    f.pump();
    let send = |method: &str, params: Value| ProviderEvent::Notification {
        session_id: SessionId::new("s1"),
        method: method.into(),
        params,
    };
    let said = |text: &str| {
        json!({"sessionId": "acp-s1", "update": {"sessionUpdate": "user_message_chunk",
            "content": {"type": "text", "text": text}}})
    };
    for (method, params) in [
        (HISTORY_STARTED_METHOD, json!({})),
        ("session/update", said("old")),
        (HISTORY_STARTED_METHOD, json!({})),
        ("session/update", said("new")),
        (HISTORY_LOADED_METHOD, json!({})),
    ] {
        f.mapper.events.send(send(method, params)).await.unwrap();
    }
    f.eventually(|f| !f.chat_state().turns.is_empty()).await;
    let turns = serde_json::to_string(&f.chat_state().turns).unwrap();
    assert!(turns.contains("new") && !turns.contains("old"), "{turns}");
}

/// One that ends it is left as it is.
#[tokio::test]
async fn an_agent_that_stops_when_asked_goes_on() {
    let mut f = Fixture::build_with(Store::default(), Duration::from_millis(300))
        .await
        .start(Value::Null)
        .await;
    f.pump();
    f.adapter.hold_prompts();
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    f.adapter.release_prompt();
    // The next one has its own time.
    f.dispatch(turn("t2")).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(f.adapter.calls("close").len(), 0);
}

/// The person sees why; so must who looks after the server.
#[tokio::test]
async fn a_failed_turn_is_in_the_log() {
    let log = crate::test_log::TestLog::start();
    let mut f = Fixture::new().await;
    f.pump();
    let why =
        r#"{"code":-32000,"message":"You've hit your limit","data":{"asked":"my secret plan"}}"#;
    f.adapter.answer("session/prompt", json!({"refuse": why}));
    f.dispatch(turn("t1")).await;
    f.eventually(|f| f.chat_state().turns.len() == 1).await;
    log.line(&["WARN", "a turn failed", "s1", "turn=\"t1\""]);
    log.line(&["WARN", "session/prompt", "session=s1", "hit your limit"]);
    assert!(!log.text().contains("secret plan"), "{}", log.text());
}

/// Which of two equal messages is gone cannot be told, so no reply gets words
/// that may be of the other.
#[tokio::test]
async fn words_go_when_the_agent_dropped_one_of_two_equal_messages() {
    let f = telling().await;
    f.host.dispatcher().end_sessions().await;
    let mut f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t2").await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    let both =
        |f: &Fixture| marked(f).is_some_and(|kept| kept.later == 1 && !kept.words.is_empty());
    f.eventually(both).await;
    let f = restarted(&f).await;
    replay(&f, &[("hi", ""), ("hi", "")]).await;
    let turns = f.chat_state().turns;
    assert_eq!(texts(&turns[0].response_parts), ["once upon"]);
    assert_eq!(turns[1].state, TurnState::Complete);
    let f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    assert_eq!(last_turn(&f), (vec![], None));
    f.eventually(|f| marked(f).is_none()).await;
}

/// The same message is sent again after the agent could not be started,
/// so the agent has it once and the chat twice.
#[tokio::test]
async fn a_message_the_agent_never_got_does_not_lose_the_next_ones_words() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t0").await;
    let failed = json!({"type": "chat/error", "turnId": "t0", "duration": 1, "part": {
        "kind": "error", "resumable": true,
        "error": {"errorType": "providerUnavailable", "message": "not signed in"}}});
    f.host
        .dispatcher()
        .dispatch(&f.chat, serde_json::from_value(failed).unwrap())
        .unwrap();
    f.start_turn("t1").await;
    f.eventually(|f| marked(f).is_some_and(|mark| mark.turn_id == "t1"))
        .await;
    f.update(text_chunk("agent_message_chunk", "once upon"))
        .await;
    f.host.dispatcher().end_sessions().await;
    let f = restarted(&f).await;
    replay(&f, &[("hi", "")]).await;
    assert_eq!(last_turn(&f).0, ["once upon"]);
}

async fn cut_after(updates: Vec<Value>, has: &str) -> (Vec<String>, Option<String>) {
    let f = telling().await;
    for update in updates {
        f.update(update).await;
    }
    f.host.dispatcher().end_sessions().await;
    let f = restarted(&f).await;
    replay(&f, &[("hi", has)]).await;
    let shown = last_turn(&f);
    shown
}

/// A tool ran when Labby stopped, and the agent has the text above it
/// but not the call.
#[tokio::test]
async fn a_reply_cut_off_in_a_tool_call_shows_that() {
    let call = json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Build",
        "kind": "execute", "status": "in_progress"});
    assert!(cut_after(vec![call], "once upon").await.1.is_some());
}

/// The agent's replay leaves out its thoughts.
#[tokio::test]
async fn words_below_a_thought_come_back() {
    let more = vec![
        text_chunk("agent_thought_chunk", "hmm"),
        text_chunk("agent_message_chunk", "a time"),
    ];
    assert_eq!(
        cut_after(more, "once upon").await.0,
        ["once upon", "a time"]
    );
}

/// An earlier message had a file whose text holds this one's words.
#[tokio::test]
async fn a_file_in_an_earlier_message_does_not_move_the_mark() {
    let f = Fixture::restored().await;
    let mut f = restarted(&f).await;
    // As the chat showed it while it ran: the text, without the file's.
    replay(&f, &[("look at this", "done")]).await;
    f.adapter.hold_prompts();
    let mut second = turn("t1");
    second["message"]["text"] = json!("fix");
    second["message"]["attachments"] = json!([{"type": "embeddedResource", "label": "a.md", "contentType": "text/plain", "data": "eA=="}]);
    f.dispatch(second).await;
    f.eventually(|f| marked(f).is_some()).await;
    assert!(marked(&f).unwrap().attached);
    // Killed.
    let f = restarted(&f).await;
    replay(
        &f,
        &[
            ("look at this File a.md: please fix it", "done"),
            ("fix File b.md: x", ""),
        ],
    )
    .await;
    let states: Vec<_> = f.chat_state().turns.iter().map(|t| t.state).collect();
    assert_eq!(states, [TurnState::Complete, TurnState::Error]);
}

/// The write at a reply's end failed, as on a full disk.
#[tokio::test]
async fn a_finished_reply_whose_end_was_not_stored() {
    let mut f = Fixture::new().await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t1").await;
    f.update(text_chunk("agent_message_chunk", "All done."))
        .await;
    f.eventually(|f| marked(f).is_some()).await;
    let old = f.store.1.lock().unwrap().clone();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.eventually(|f| marked(f).is_none()).await;
    *f.store.1.lock().unwrap() = old;
    let f = restarted(&f).await;
    replay(&f, &[("hi", "All done.")]).await;
    assert_eq!(last_turn(&f).1, None);
}

/// As on a full disk. The end of a reply is written once that is possible.
#[tokio::test]
async fn a_write_that_fails_is_told_once_and_done_later() {
    let mut f = telling().await;
    let full = f.store.2.clone();
    full.store(true, std::sync::atomic::Ordering::Relaxed);
    let told = |f: &Fixture| f.acp_meta()["error"].is_string();
    let dispatcher = f.host.dispatcher();
    fail(&f, "t1");
    f.eventually(told).await;
    crate::map::pass_through(&dispatcher, &f.session, json!({"method": "other"}));
    f.dispatch(turn("t2")).await;
    f.eventually(|f| f.chat_state().active_turn.is_some()).await;
    fail(&f, "t2");
    dispatcher.end_sessions().await;
    assert!(!told(&f));
    assert!(marked(&f).is_some());
    full.store(false, std::sync::atomic::Ordering::Relaxed);
    dispatcher.end_sessions().await;
    assert!(marked(&f).is_none());
}

/// The agent finished its reply while Labby stopped, so it has more of it than
/// Labby showed. Going on with it would do the work twice.
#[tokio::test]
async fn a_reply_the_agent_finished_while_labby_stopped_cannot_go_on() {
    let f = telling().await;
    f.host.dispatcher().end_sessions().await;
    let f = restarted(&f).await;
    replay(&f, &[("hi", "once upon a time. The end.")]).await;
    assert_eq!(last_turn(&f).1, None);
}

/// A reply can end with a tool call that did its work, and no words below it.
#[tokio::test]
async fn a_reply_that_ends_with_a_done_call_cannot_go_on() {
    for (stops, status, goes_on) in [
        (false, "completed", false),
        (true, "completed", false),
        (false, "failed", true),
    ] {
        let f = telling().await;
        if stops {
            f.host.dispatcher().end_sessions().await;
        }
        let f = restarted(&f).await;
        f.notify(HISTORY_STARTED_METHOD, json!({})).await;
        f.update(text_chunk("user_message_chunk", "hi")).await;
        f.update(text_chunk("agent_message_chunk", "once upon"))
            .await;
        f.update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Deploy",
            "kind": "execute", "status": status}),
        )
        .await;
        f.notify(HISTORY_LOADED_METHOD, json!({})).await;
        assert_eq!(last_turn(&f).1.is_some(), goes_on, "{stops} {status}");
    }
}

/// Opening a chat after a restart runs its agent only to read the history. The
/// agent says how full its context is just after that.
#[tokio::test]
async fn an_agent_that_read_a_history_out_can_say_how_full_its_context_is() {
    let mut f = Fixture::restored().await;
    f.pump();
    let send = |method: &str, params: Value| ProviderEvent::Notification {
        session_id: SessionId::new("s1"),
        method: method.into(),
        params,
    };
    let update = |update: Value| {
        let params = json!({"sessionId": "acp-s1", "update": update});
        send("session/update", params)
    };
    for event in [
        send(HISTORY_STARTED_METHOD, json!({})),
        update(text_chunk("user_message_chunk", "hi")),
        update(text_chunk("agent_message_chunk", "hello")),
        send(HISTORY_LOADED_METHOD, json!({})),
    ] {
        f.mapper.events.send(event).await.unwrap();
    }
    f.eventually(|f| !f.chat_state().turns.is_empty()).await;
    f.watch().await;
    f.eventually(|f| f.adapter.calls("start").len() == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.adapter.calls("close").len(), 0);
    let usage = json!({"sessionUpdate": "usage_update", "used": 100, "size": 1000});
    f.mapper.events.send(update(usage)).await.unwrap();
    f.eventually(|f| f.adapter.calls("close").len() == 1).await;
    let shown = super::super::meta_of(&f.host.dispatcher(), &f.session, super::super::CONTEXT_KEY);
    assert_eq!(shown, Some(json!({"used": 100, "size": 1000})));
}

/// A client can tell such a chat from a new one, also when its agent does not
/// start.
#[tokio::test]
async fn a_restored_session_says_that_it_has_messages_it_does_not_show_yet() {
    let unread = |f: &Fixture| {
        let meta = f.host.dispatcher().session_state(SESSION).unwrap().meta;
        meta.unwrap_or_default().get("historyUnread").cloned()
    };
    assert_eq!(unread(&Fixture::new().await), None);

    let f = Fixture::restored().await;
    assert_eq!(unread(&f), Some(json!(true)));
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.notify(HISTORY_LOADED_METHOD, json!({"failed": true}))
        .await;
    assert_eq!(unread(&f), Some(json!(true)));

    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "question")).await;
    f.update(text_chunk("agent_message_chunk", "answer")).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.chat_state().turns.len(), 1);
    assert_eq!(unread(&f), None);
}
