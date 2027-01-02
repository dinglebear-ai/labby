//! What a person allowed for good runs without a question, in no other case,
//! and can be allowed from any app.

use super::*;
use crate::approvals::{Approvals, NewRule};
use crate::host::Rights;

struct Rules {
    _keep: tempfile::TempDir,
    store: Approvals,
}

fn alice() -> OwnerId {
    OwnerId::new("alice")
}

fn claude_in(mode: &str) -> Value {
    json!({"options": [{"id": "mode", "category": "mode", "name": "Mode", "type": "select", "currentValue": mode,
        "options": [{"value": "default", "name": "D"}, {"value": "acceptEdits", "name": "A"}, {"value": "plan", "name": "P"},
            {"value": "bypassPermissions", "name": "B"}]}]})
}

/// Turn `t1` of a session in `mode`, whose owner has a rule for `git status`.
async fn build(mode: &str, create: Value) -> (Fixture, Rules) {
    let keep = tempfile::tempdir().unwrap();
    let root = keep.path().canonicalize().unwrap();
    let store = Approvals::new(root.join("labby/rules.sqlite3"), root.join("labby"));
    std::fs::create_dir(root.join("labby")).unwrap();
    store.add_rule(&alice(), git_status()).await.unwrap();
    let mut f = Fixture::build(Store::default()).await;
    f.host.set_approvals(store.clone());
    let options = claude_in(mode);
    f.adapter.answer(
        "start",
        json!({"sessionId": "acp-s1", "configOptions": options["options"]}),
    );
    f.adapter.answer("session/set_config_option", options);
    let mut params = json!({"channel": "ahp-session:/s1", "provider": "claude",
        "workingDirectories": ["file:///tmp/work"]});
    params
        .as_object_mut()
        .unwrap()
        .extend(create.as_object().unwrap().clone());
    let created = f.call("createSession", params).await;
    assert!(created.get("error").is_none(), "{created}");
    f.eventually(|f| f.setting("mode") == mode).await;
    f.watch().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    (f, Rules { _keep: keep, store })
}

async fn usual() -> (Fixture, Rules) {
    build("default", json!({})).await
}

/// Connect anew, as somebody who may answer for good or may not.
async fn connect(f: &mut Fixture, rights: Rights) {
    f.conn = f.host.connector()(alice(), None, rights);
    f.call(
        "initialize",
        json!({"channel": "ahp-root://", "protocolVersions": ["1.1.0"], "clientId": format!("{rights:?}")}),
    )
    .await;
    f.watch().await;
}

fn git_status() -> NewRule {
    NewRule {
        tool: "Bash".into(),
        matches: "git status".into(),
        ..NewRule::default()
    }
}

fn question(call: &str, command: &str) -> Value {
    json!({"sessionId": "acp-s1",
    "toolCall": {"toolCallId": call, "name": "Bash", "status": "pending", "title": command, "kind": "execute",
        "rawInput": {"command": command, "description": "made up"}},
    "options": [
        {"optionId": "allow-once", "name": "Yes", "kind": "allow_once"},
        {"optionId": "allow-with-updates", "name": "Yes, and don't ask again", "kind": "allow_always"},
        {"optionId": "reject", "name": "No", "kind": "reject_once"},
    ]})
}

/// As the agent does: it streams the call, its input last, then asks.
async fn asks(f: &Fixture, id: i64, params: Value) {
    let mut call = params["toolCall"].clone();
    call["sessionUpdate"] = json!("tool_call");
    call["rawInput"] = json!({});
    let on = &params["sessionId"];
    f.notify("session/update", json!({"sessionId": on, "update": call}))
        .await;
    call["sessionUpdate"] = json!("tool_call_update");
    call["rawInput"] = params["toolCall"]["rawInput"].clone();
    f.notify("session/update", json!({"sessionId": on, "update": call}))
        .await;
    asks_only(f, id, params).await;
}

async fn asks_only(f: &Fixture, id: i64, params: Value) {
    f.ask(id, "session/request_permission", params).await;
}

fn once(id: i64) -> Value {
    json!({"id": id, "outcome": {"outcome": {"outcome": "selected", "optionId": "allow-once"}}})
}

fn calls_in(chat: &ChatState) -> Vec<Value> {
    let turn = chat.active_turn.as_ref().unwrap();
    tool_states(&turn.response_parts)
        .iter()
        .map(|state| serde_json::to_value(state).unwrap())
        .collect()
}

/// The last call of the chat waits for a person, and the agent for its answer.
fn waits(f: &Fixture) {
    let calls = calls_in(&f.chat_state());
    assert_eq!(calls.last().unwrap()["status"], "pending-confirmation");
    assert_eq!(f.adapter.calls("respond"), Vec::<Value>::new());
}

async fn answer(f: &mut Fixture, action: Value) -> Option<String> {
    f.dispatch(action).await;
    let seq = f.seq;
    loop {
        let text = tokio::time::timeout(Duration::from_secs(5), f.conn.outbound.recv())
            .await
            .expect("an echo in time")
            .expect("connection open");
        let message: Value = serde_json::from_str(&text).unwrap();
        if message["params"]["origin"]["clientSeq"] == seq {
            let reason = message["params"].get("rejectionReason");
            return reason.and_then(Value::as_str).map(str::to_owned);
        }
    }
}

fn pick(call: &Value, option: usize) -> Value {
    json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": call["toolCallId"],
        "approved": true, "confirmed": "user-action", "selectedOptionId": call["options"][option]["id"]})
}

#[tokio::test]
async fn a_rule_answers_with_no_app_connected_and_the_chat_shows_it() {
    let (mut f, rules) = usual().await;
    // Nobody is there to answer.
    f.conn = f.host.connect(alice());
    f.update(json!({"sessionUpdate": "tool_call", "toolCallId": "c", "name": "Bash", "title": "git status",
        "kind": "execute", "status": "pending", "rawInput": {}}))
        .await;
    asks(&f, 7, question("c", "git status -s")).await;
    assert_eq!(f.adapter.calls("respond"), [once(7)]);
    let id = rules.store.list(&alice()).await.unwrap().rules[0]
        .id
        .clone();
    for status in ["running", "completed"] {
        let call = calls_in(&f.chat_state()).remove(0);
        assert_eq!(call["status"], status);
        assert_eq!(call["confirmed"], "setting");
        assert_eq!(
            call["_meta"]["labby"]["approvedBy"],
            json!({"rule": {"id": id, "label": "git status"}})
        );
        assert!(
            call["toolInput"]
                .as_str()
                .unwrap()
                .contains("git status -s"),
            "{call}"
        );
        f.update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "completed"}),
        )
        .await;
    }
}

#[tokio::test]
async fn what_no_rule_covers_waits_for_the_person() {
    let (f, rules) = usual().await;
    asks(&f, 1, question("c", "git log")).await;
    waits(&f);
    let id = rules.store.list(&alice()).await.unwrap().rules[0]
        .id
        .clone();
    rules.store.set_rule(&alice(), &id, false).await.unwrap();
    asks(&f, 2, question("d", "git status")).await;
    waits(&f);
}

#[tokio::test]
async fn a_rule_answers_only_its_owners_chats() {
    let (f, rules) = usual().await;
    let id = rules.store.list(&alice()).await.unwrap().rules[0]
        .id
        .clone();
    rules.store.remove_rule(&alice(), &id).await.unwrap();
    let bob = OwnerId::new("bob");
    rules.store.add_rule(&bob, git_status()).await.unwrap();
    asks(&f, 1, question("c", "git status")).await;
    waits(&f);
}

#[tokio::test]
async fn no_rule_answers_in_plan_mode() {
    let (f, _rules) = build("plan", json!({})).await;
    asks(&f, 1, question("c", "git status")).await;
    waits(&f);
}

#[tokio::test]
async fn no_rule_answers_once_the_person_chose_plan_mode() {
    let (mut f, _rules) = usual().await;
    // The agent has yet to take it.
    f.adapter.hold_config(true);
    f.dispatch_on(
        "ahp-session:/s1",
        json!({"type": "session/configChanged", "config": {"mode": "plan"}}),
    )
    .await;
    f.eventually(|f| f.setting("mode") == "plan").await;
    asks(&f, 1, question("c", "git status")).await;
    waits(&f);
}

#[tokio::test]
async fn no_rule_answers_once_the_agent_went_to_plan_mode() {
    let (f, _rules) = usual().await;
    f.update(json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}))
        .await;
    asks(&f, 1, question("c", "git status")).await;
    waits(&f);
}

#[tokio::test]
async fn no_rule_answers_in_a_session_that_only_reads() {
    let (f, _rules) = usual().await;
    f.host.dispatcher().set_read_only(&f.session);
    asks(&f, 1, question("c", "git status")).await;
    waits(&f);
    let call = calls_in(&f.chat_state()).remove(0);
    assert_eq!(call["_meta"]["labby"]["request"]["rule"], Value::Null);
}

#[tokio::test]
async fn a_subagents_question_goes_by_its_own_mode() {
    let (f, _rules) = usual().await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    let of_child = |call: &str| {
        let mut asked = question(call, "git status");
        asked["sessionId"] = json!("sub-1");
        asked
    };
    // Its mode is not known yet.
    asks(&f, 1, of_child("c1")).await;
    assert_eq!(f.adapter.calls("respond"), Vec::<Value>::new());
    for (id, mode) in [(2, "plan"), (3, "default")] {
        let options = &claude_in(mode)["options"];
        from_child(
            &f,
            "sub-1",
            json!({"sessionUpdate": "config_option_update", "configOptions": options}),
        )
        .await;
        asks(&f, id, of_child(&format!("c{id}"))).await;
    }
    assert_eq!(f.adapter.calls("respond"), [once(3)]);
    // One that the agent shows in the session's own chat tells no mode.
    let mut asked = question("c4", "git status");
    asked["toolCall"]["_meta"] =
        json!({"claudeCode": {"toolName": "Bash", "parentToolUseId": "p"}});
    asks(&f, 4, asked).await;
    assert_eq!(f.adapter.calls("respond"), [once(3)]);
}

#[tokio::test]
async fn a_question_about_a_call_the_agent_did_not_report_goes_to_the_person() {
    let (f, _rules) = usual().await;
    // So does a subagent's come that the agent has not announced.
    asks_only(&f, 1, question("c", "git status")).await;
    waits(&f);
    // The report names the subagent, and the question does not.
    let mut call = question("d", "git status")["toolCall"].clone();
    call["sessionUpdate"] = json!("tool_call");
    call["_meta"] = json!({"claudeCode": {"toolName": "Bash", "parentToolUseId": "p"}});
    f.update(call.clone()).await;
    f.update(call).await;
    asks_only(&f, 2, question("d", "git status")).await;
    waits(&f);
    // A workflow's, which names no subagent, is reported only to be asked about.
    let mut call = question("e", "git status")["toolCall"].clone();
    call["sessionUpdate"] = json!("tool_call");
    f.update(call).await;
    asks_only(&f, 3, question("e", "git status")).await;
    waits(&f);
}

#[tokio::test]
async fn a_question_with_no_lasting_yes_or_a_special_reason_goes_to_the_person() {
    let (f, _rules) = usual().await;
    let mut asked = question("c1", "git status");
    asked["options"].as_array_mut().unwrap().remove(1);
    asks(&f, 1, asked).await;
    waits(&f);
    let mut asked = question("c2", "git status");
    asked["description"] = json!("Reason: a hook of yours asks");
    asked[crate::provider::MARK] = json!({});
    asks(&f, 2, asked).await;
    waits(&f);
    let card = calls_in(&f.chat_state()).pop().unwrap();
    assert_eq!(
        card["_meta"]["labby"]["request"],
        json!({"reason": "a hook of yours asks", "command": "git status", "folder": "/tmp/work"})
    );
}

#[tokio::test]
async fn a_second_question_about_a_call_goes_to_the_person() {
    let (f, _rules) = usual().await;
    asks(&f, 1, question("c", "git status")).await;
    assert_eq!(f.adapter.calls("respond"), [once(1)]);
    asks_only(&f, 2, question("c", "git status")).await;
    assert_eq!(f.adapter.calls("respond"), [once(1)]);
    let call = calls_in(&f.chat_state()).remove(0);
    assert_eq!(call["status"], "pending-confirmation");
    assert_eq!(call["_meta"]["labby"]["approvedBy"], Value::Null);
}

#[tokio::test]
async fn a_tool_by_two_names_goes_to_the_person() {
    let (f, _rules) = usual().await;
    let mut asked = question("c", "git status");
    asked["toolCall"]["_meta"] = json!({"claudeCode": {"toolName": "Other"}});
    asks(&f, 1, asked).await;
    waits(&f);
}

#[tokio::test]
async fn rules_that_cannot_be_read_leave_the_question_to_the_person() {
    let (f, rules) = usual().await;
    let file = rules._keep.path().join("labby/rules.sqlite3");
    std::fs::write(file, "no database").unwrap();
    asks(&f, 1, question("c", "git status")).await;
    waits(&f);
}

#[tokio::test]
async fn after_the_disk_hung_questions_go_to_the_person_for_a_while() {
    let (f, rules) = usual().await;
    rules.store.rest();
    asks(&f, 1, question("a", "git status")).await;
    waits(&f);
}

#[tokio::test]
async fn a_disk_that_hangs_holds_no_question_up() {
    let (f, rules) = usual().await;
    let mut slow = rules.store.clone();
    slow.hangs = Duration::from_secs(4);
    f.host.set_approvals(slow.clone());
    let started = std::time::Instant::now();
    asks(&f, 1, question("a", "git status")).await;
    assert!(started.elapsed() < Duration::from_secs(4));
    waits(&f);
    assert!(slow.rests());
}

#[tokio::test]
async fn a_rule_that_takes_too_long_to_save_does_not_hold_the_answer_up() {
    let (mut f, rules) = usual().await;
    connect(&mut f, Rights::ForGood).await;
    asks(&f, 1, question("c", "cargo test")).await;
    let mut slow = rules.store.clone();
    slow.hangs = Duration::from_secs(30);
    f.host.set_approvals(slow);
    let call = calls_in(&f.chat_state()).remove(0);
    assert_eq!(answer(&mut f, pick(&call, 1)).await, None);
    f.eventually(|f| f.adapter.calls("respond") == [once(1)])
        .await;
    assert!(rules.store.rests());
}

#[tokio::test]
async fn a_client_cannot_say_that_a_rule_allowed_a_call() {
    let (mut f, _rules) = usual().await;
    connect(&mut f, Rights::Once).await;
    asks(&f, 1, question("c", "cargo test")).await;
    let call = calls_in(&f.chat_state()).remove(0);
    let mut forged = pick(&call, 0);
    forged["_meta"] = json!({"labby": {"approvedBy": {"rule": {"id": "x", "label": "x"}}}});
    let why = answer(&mut f, forged).await.unwrap();
    assert!(why.contains("only the host"), "{why}");
    waits(&f);
}

#[tokio::test]
async fn always_allow_makes_a_rule_that_the_next_question_gets() {
    let (mut f, rules) = usual().await;
    connect(&mut f, Rights::ForGood).await;
    asks(&f, 1, question("c", "cargo test -q")).await;
    let call = calls_in(&f.chat_state()).remove(0);
    assert_eq!(
        call["_meta"]["labby"]["request"],
        json!({"command": "cargo test -q", "folder": "/tmp/work", "rule": {"tool": "Bash", "match": "cargo test"}})
    );
    let labels: Vec<_> = (call["options"].as_array().unwrap().iter())
        .map(|option| option["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        ["Yes", "Always allow cargo test in every chat", "No"]
    );
    assert_eq!(answer(&mut f, pick(&call, 1)).await, None);
    f.eventually(|f| f.adapter.calls("respond") == [once(1)])
        .await;
    let list = rules.store.list(&alice()).await.unwrap().rules;
    assert_eq!(list[1].matches, "cargo test");
    asks(&f, 2, question("d", "cargo test --all")).await;
    assert_eq!(f.adapter.calls("respond"), [once(1), once(2)]);
}

#[tokio::test]
async fn a_yes_for_this_time_makes_no_rule() {
    let (mut f, rules) = usual().await;
    connect(&mut f, Rights::ForGood).await;
    asks(&f, 1, question("c", "cargo test")).await;
    let call = calls_in(&f.chat_state()).remove(0);
    assert_eq!(answer(&mut f, pick(&call, 0)).await, None);
    f.eventually(|f| f.adapter.calls("respond") == [once(1)])
        .await;
    assert_eq!(rules.store.list(&alice()).await.unwrap().rules.len(), 1);
}

#[tokio::test]
async fn a_connection_that_may_not_keep_rules_can_only_allow_once() {
    let (mut f, rules) = usual().await;
    connect(&mut f, Rights::Once).await;
    asks(&f, 1, question("c", "cargo test")).await;
    let call = calls_in(&f.chat_state()).remove(0);
    let why = answer(&mut f, pick(&call, 1)).await.unwrap();
    assert!(why.contains("signed in"), "{why}");
    waits(&f);
    assert_eq!(answer(&mut f, pick(&call, 0)).await, None);
    assert_eq!(rules.store.list(&alice()).await.unwrap().rules.len(), 1);
}

#[tokio::test]
async fn the_agents_own_lasting_yes_stays_where_no_rule_can_be_made() {
    let (f, _rules) = usual().await;
    asks(&f, 1, question("c", "make a && make b")).await;
    let call = calls_in(&f.chat_state()).remove(0);
    assert_eq!(call["options"][1]["id"], "allow-with-updates");
    assert_eq!(call["_meta"]["labby"]["request"]["rule"], Value::Null);
}

#[tokio::test]
async fn a_rule_that_cannot_be_saved_allows_this_time_and_says_so() {
    let (mut f, rules) = usual().await;
    connect(&mut f, Rights::ForGood).await;
    asks(&f, 1, question("c", "cargo test")).await;
    let call = calls_in(&f.chat_state()).remove(0);
    let file = rules._keep.path().join("labby/rules.sqlite3");
    std::fs::write(file, "no database").unwrap();
    assert_eq!(answer(&mut f, pick(&call, 1)).await, None);
    f.eventually(|f| f.adapter.calls("respond") == [once(1)])
        .await;
    let state = f
        .host
        .dispatcher()
        .session_state("ahp-session:/s1")
        .unwrap();
    let meta = json!(state.meta)["labby"]["notices"].to_string();
    assert!(
        meta.contains("allowed this time. The rule for it could not be saved"),
        "{meta}"
    );
}

fn plan(f: &Fixture) {
    let change = json!({"type": "session/configChanged", "config": {"mode": "plan"}});
    let change = serde_json::from_value(change).unwrap();
    let dispatcher = f.host.dispatcher();
    dispatcher.dispatch("ahp-session:/s1", change).unwrap();
}

#[tokio::test]
async fn no_rule_answers_once_apps_show_plan_mode() {
    let (f, _rules) = usual().await;
    // The mapper has yet to hear of it.
    plan(&f);
    asks(&f, 1, question("c", "git status")).await;
    waits(&f);
}

#[tokio::test(flavor = "multi_thread")]
async fn no_rule_answers_when_plan_mode_comes_while_the_rules_are_read() {
    let (f, rules) = usual().await;
    let file = rules._keep.path().join("labby/rules.sqlite3");
    let lock = rusqlite::Connection::open(file).unwrap();
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let change = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        plan(&f);
        lock.execute_batch("COMMIT").unwrap();
    };
    tokio::join!(asks(&f, 1, question("c", "git status")), change);
    waits(&f);
}

#[tokio::test]
async fn no_rule_answers_a_command_once_claude_went_to_a_worktree() {
    let (f, _rules) = usual().await;
    asks(&f, 1, question("a", "git status")).await;
    assert_eq!(f.adapter.calls("respond"), [once(1)]);
    f.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "w", "title": "Worktree",
        "_meta": {"claudeCode": {"toolName": "EnterWorktree"}}}),
    )
    .await;
    asks(&f, 2, question("b", "git status")).await;
    let calls = calls_in(&f.chat_state());
    assert_eq!(calls.last().unwrap()["status"], "pending-confirmation");
    assert_eq!(f.adapter.calls("respond"), [once(1)]);
}

#[tokio::test]
async fn a_question_that_names_its_subagent_goes_to_the_person() {
    let (f, _rules) = usual().await;
    let mut asked = question("c", "git status");
    let mut call = asked["toolCall"].clone();
    call["sessionUpdate"] = json!("tool_call");
    f.update(call.clone()).await;
    f.update(call).await;
    asked["toolCall"]["_meta"] =
        json!({"claudeCode": {"toolName": "Bash", "parentToolUseId": "p"}});
    asks_only(&f, 1, asked).await;
    waits(&f);
}
