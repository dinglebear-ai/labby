//! A client's answer goes to the question it was given for, and says no more
//! than the person did.

use super::*;

fn option(id: &str, kind: &str) -> Value {
    json!({"optionId": id, "name": id, "kind": kind})
}

fn usual() -> Vec<Value> {
    vec![
        option("always", "allow_always"),
        option("once", "allow_once"),
        option("no", "reject_once"),
    ]
}

/// A question about the call `c`.
async fn asks(f: &Fixture, id: i64, command: &str, options: Vec<Value>) {
    f.ask(
        id,
        "session/request_permission",
        json!({"sessionId": "acp-s1", "options": options,
            "toolCall": {"toolCallId": "c", "title": command, "rawInput": {"command": command}}}),
    )
    .await;
}

async fn withdraws(f: &Fixture, id: i64) {
    f.notify(
        crate::provider::REQUEST_SETTLED_METHOD,
        json!({"requestId": id, "method": "session/request_permission", "withdrawn": true}),
    )
    .await;
}

fn yes(pick: Option<&str>) -> Value {
    json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "c",
        "approved": true, "confirmed": "user-action", "selectedOptionId": pick})
}

fn no(pick: Option<&str>) -> Value {
    json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "c",
        "approved": false, "reason": "denied", "selectedOptionId": pick})
}

/// Send an answer. Returns why the host refused it, if it did.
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

/// The call as clients see it.
fn shown(f: &Fixture) -> Value {
    let turn = f.chat_state().active_turn.unwrap();
    serde_json::to_value(tool_states(&turn.response_parts)[0]).unwrap()
}

/// The id clients answer with to pick the option with this label.
fn pick(f: &Fixture, label: &str) -> String {
    let call = shown(f);
    let options = call["options"].as_array().unwrap();
    let option = options.iter().find(|option| option["label"] == label);
    option.unwrap()["id"].as_str().unwrap().to_owned()
}

fn told(id: i64, option: &str) -> Value {
    json!({"id": id, "outcome": {"outcome": {"outcome": "selected", "optionId": option}}})
}

async fn agent_got(f: &Fixture, answers: &[Value]) {
    f.eventually(|f| f.adapter.calls("respond").len() >= answers.len())
        .await;
    assert_eq!(f.adapter.calls("respond"), answers);
}

/// Both questions offer the same options, as an agent's questions do.
#[tokio::test]
async fn an_answer_to_an_earlier_question_does_not_answer_the_next() {
    for waited in [false, true] {
        let mut f = Fixture::new().await;
        f.start_turn("t1").await;
        asks(&f, 7, "npm test", usual()).await;
        let first = pick(&f, "once");
        assert_eq!(first, "once", "a first question has the agent's own ids");
        if waited {
            asks(&f, 8, "npm publish", usual()).await;
        }
        assert_eq!(answer(&mut f, yes(Some(&first))).await, None);
        agent_got(&f, &[told(7, "once")]).await;
        if !waited {
            asks(&f, 8, "npm publish", usual()).await;
        }
        f.eventually(|f| shown(f)["status"] == "pending-confirmation")
            .await;
        for late in [yes(Some(&first)), yes(None), no(Some("no"))] {
            let refused = answer(&mut f, late.clone()).await;
            assert!(refused.is_some(), "{late}");
        }
        assert_eq!(shown(&f)["status"], "pending-confirmation");
        assert_eq!(shown(&f)["confirmationTitle"], "npm publish");
        agent_got(&f, &[told(7, "once")]).await;

        // The agent gets its own id back.
        let always = pick(&f, "always");
        assert_eq!(answer(&mut f, yes(Some(&always))).await, None);
        agent_got(&f, &[told(7, "once"), told(8, "always")]).await;
    }
}

/// The agent takes its question back and asks another just as a person says yes
/// to the first. The answer to the second is with the host before the mapper
/// hears of either.
#[tokio::test]
async fn answers_to_two_questions_at_once_stay_with_their_own() {
    for (first, second, expected) in [
        (yes(Some("once")), no(Some("2#no")), "no"),
        (yes(Some("always")), yes(Some("2#once")), "once"),
        (yes(None), yes(Some("2#always")), "always"),
    ] {
        let mut f = Fixture::new().await;
        f.start_turn("t1").await;
        asks(&f, 7, "npm test", usual()).await;
        let first = f.answer_in_chat(&first);
        withdraws(&f, 7).await;
        asks(&f, 8, "npm publish", usual()).await;
        assert_eq!(shown(&f)["status"], "pending-confirmation");
        let second = f.answer_in_chat(&second);
        f.hear(&first).await;
        assert_eq!(f.adapter.calls("respond"), Vec::<Value>::new());
        f.hear(&second).await;
        agent_got(&f, &[told(8, expected)]).await;
    }
}

/// The same with a client's tool. The client saw the first approval, so it ran
/// the tool with the first question's input.
#[tokio::test]
async fn a_result_for_an_earlier_question_is_not_the_later_ones() {
    let mut f = Fixture::new().await;
    let tool = asks_for_lent(&mut f, &[(7, "c", json!({"n": 1}))]).await;
    let first = f.answer_in_chat(&yes(Some("yes")));
    withdraws(&f, 7).await;
    let mut again = command_question("c");
    again["toolCall"] = json!({"toolCallId": "c", "rawInput": {"n": 2}});
    f.ask(8, "session/request_permission", again).await;
    let second = f.answer_in_chat(&yes(Some("2#yes")));
    f.hear(&first).await;
    f.hear(&second).await;
    agent_got(&f, &[told(8, "yes")]).await;
    f.ask(
        9,
        "mcp/message",
        json!({"sessionId": "acp-s1", "method": "tools/call", "toolCallId": "c",
            "params": {"name": tool, "arguments": {"n": 2}}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("respond").len() == 2)
        .await;
    let result = f.adapter.calls("respond")[1].to_string();
    assert!(result.contains("another input"), "{result}");
}

/// A question can come up just as the call is denied. The chat shows the call
/// as denied and takes no other answer, so the agent hears that.
#[tokio::test]
async fn a_denial_answers_the_question_that_came_up_with_it() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    asks(&f, 7, "npm test", usual()).await;
    withdraws(&f, 7).await;
    asks(&f, 8, "npm publish", usual()).await;
    let late = f.answer_in_chat(&no(Some("no")));
    assert_eq!(shown(&f)["status"], "cancelled");
    f.hear(&late).await;
    agent_got(&f, &[told(8, "no")]).await;
}

/// The turn goes on under its id after the agent failed, and the agent starts
/// its count over.
#[tokio::test]
async fn an_answer_from_before_a_turn_was_resumed_answers_nothing() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    asks(&f, 7, "npm test", usual()).await;
    let failed = json!({"type": "chat/error", "turnId": "t1", "duration": 1, "part": {
        "kind": "error", "resumable": true,
        "error": {"errorType": "providerExited", "message": "gone"}}});
    let failed = serde_json::from_value(failed).unwrap();
    f.host.dispatcher().dispatch(&f.chat, failed).unwrap();
    f.mapper.lock().get_mut(&f.session).unwrap().stop();
    f.dispatch(json!({"type": "chat/turnResume", "turnId": "t1"}))
        .await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 2)
        .await;
    asks(&f, 8, "npm publish", usual()).await;
    f.eventually(|f| calls_of(f).len() == 2).await;
    let open = calls_of(&f)[1].clone();
    assert_eq!(open["confirmationTitle"], "npm publish");
    for late in [yes(Some("once")), yes(None), no(None)] {
        assert!(answer(&mut f, late).await.is_some());
    }
    assert_eq!(calls_of(&f)[1], open);
    assert_eq!(f.adapter.calls("respond"), Vec::<Value>::new());
}

#[tokio::test]
async fn a_subagents_questions_have_ids_of_their_own_too() {
    let mut f = Fixture::new().await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    let question = |command: &str| {
        json!({"sessionId": "sub-1", "options": usual(),
            "toolCall": {"toolCallId": "c", "title": command}})
    };
    for (id, command) in [(7, "npm test"), (8, "npm publish")] {
        f.ask(id, "session/request_permission", question(command))
            .await;
    }
    let chat = worker(&f);
    let turn = chat.active_turn.unwrap().id;
    let approve = |pick: &str| {
        let mut approve = yes(Some(pick));
        approve["turnId"] = json!(turn);
        approve
    };
    f.dispatch_on(&chat.resource, approve("once")).await;
    agent_got(&f, &[told(7, "once")]).await;
    f.eventually(|f| {
        let turn = worker(f).active_turn.unwrap();
        matches!(
            tool_states(&turn.response_parts)[0],
            ToolCallState::PendingConfirmation(_)
        )
    })
    .await;
    f.dispatch_on(&chat.resource, approve("once")).await;
    f.dispatch_on(&chat.resource, approve("2#always")).await;
    agent_got(&f, &[told(7, "once"), told(8, "always")]).await;
}

/// The person approved a client's tool once. When the agent asks again and
/// takes only a lasting approval, that is for the person to say.
#[tokio::test]
async fn an_approval_given_once_is_not_told_as_a_lasting_one() {
    let mut f = Fixture::new().await;
    asks_for_lent(&mut f, &[(7, "c", json!({"n": 1}))]).await;
    f.dispatch(yes(Some("yes"))).await;
    f.dispatch(
        json!({"type": "chat/toolCallComplete", "turnId": "t1", "toolCallId": "c",
        "result": {"success": true, "pastTenseMessage": "looked"}}),
    )
    .await;
    f.eventually(|f| calls_of(f)[0]["status"] == "completed")
        .await;
    let mut again = command_question("c");
    again["toolCall"] = json!({"toolCallId": "c"});
    again["options"] = json!([
        option("always", "allow_always"),
        option("no", "reject_once")
    ]);
    f.ask(8, "session/request_permission", again).await;
    f.eventually(|f| calls_of(f).len() == 2).await;
    let open = calls_of(&f)[1].clone();
    assert_eq!(open["status"], "pending-confirmation");
    assert_eq!(f.adapter.calls("respond").len(), 1);
    let mut picked = yes(Some("always"));
    picked["toolCallId"] = open["toolCallId"].clone();
    assert_eq!(answer(&mut f, picked).await, None);
    agent_got(&f, &[told(7, "yes"), told(8, "always")]).await;
}

#[tokio::test]
async fn an_agent_may_name_its_options_like_those_of_a_later_question() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    asks(
        &f,
        7,
        "npm test",
        vec![option("2#once", "allow_once"), option("#", "reject_once")],
    )
    .await;
    let first = pick(&f, "2#once");
    assert_eq!(answer(&mut f, yes(Some(&first))).await, None);
    agent_got(&f, &[told(7, "2#once")]).await;
    asks(&f, 8, "npm publish", vec![option("once", "allow_once")]).await;
    assert!(answer(&mut f, yes(Some(&first))).await.is_some());
    assert_ne!(pick(&f, "once"), first);
}

#[tokio::test]
async fn an_approval_without_a_pick_is_for_one_time() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    asks(&f, 7, "npm test", usual()).await;
    assert_eq!(answer(&mut f, yes(None)).await, None);
    agent_got(&f, &[told(7, "once")]).await;
}

#[tokio::test]
async fn a_lasting_approval_is_only_given_when_picked() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let lasting = vec![
        option("always", "allow_always"),
        option("no", "reject_once"),
    ];
    asks(&f, 7, "npm test", lasting).await;
    let refused = answer(&mut f, yes(None)).await.expect("refused");
    assert!(refused.contains("selectedOptionId"), "{refused}");
    assert_eq!(shown(&f)["status"], "pending-confirmation");
    assert_eq!(f.adapter.calls("respond"), Vec::<Value>::new());
    assert_eq!(answer(&mut f, yes(Some("always"))).await, None);
    agent_got(&f, &[told(7, "always")]).await;
}

/// The agent would be told that nobody answered, and the chat that the call
/// was approved.
#[tokio::test]
async fn a_question_with_no_way_to_approve_can_only_be_denied() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let plan = || vec![option("plan", "allow_plan")];
    asks(&f, 7, "npm test", plan()).await;
    assert_eq!(shown(&f)["options"], Value::Null);
    for approval in [yes(None), yes(Some("plan"))] {
        assert!(answer(&mut f, approval).await.is_some());
    }
    assert_eq!(shown(&f)["status"], "pending-confirmation");
    assert_eq!(answer(&mut f, no(None)).await, None);
    let cancelled = json!({"id": 7, "outcome": {"outcome": {"outcome": "cancelled"}}});
    agent_got(&f, &[cancelled]).await;
}

#[test]
fn an_answer_is_what_the_person_said() {
    let options = usual();
    let outcome = |question, approved, picked| {
        super::super::prompt::outcome(question, &options, approved, picked)
    };
    let chose = |id: &str| Some(json!({"outcome": {"outcome": "selected", "optionId": id}}));
    assert_eq!(outcome(1, true, Some("always")), chose("always"));
    assert_eq!(outcome(2, true, Some("2#always")), chose("always"));
    assert_eq!(outcome(1, true, None), chose("once"));
    for (question, picked) in [
        (1, Some("no")),
        (1, Some("other")),
        (2, Some("once")),
        (3, Some("2#once")),
        (2, None),
    ] {
        assert_eq!(
            outcome(question, true, picked),
            None,
            "{question} {picked:?}"
        );
    }
    // Nothing keeps a person from saying no.
    for picked in [None, Some("no"), Some("other")] {
        assert_eq!(outcome(2, false, picked), chose("no"));
    }
    let lasting = option("never", "reject_always");
    let refused = |options: &[Value]| super::super::prompt::outcome(1, options, false, None);
    let both = [lasting.clone(), option("no", "reject_once")];
    assert_eq!(refused(&both), chose("no"));
    assert_eq!(refused(&[lasting]), chose("never"));
}

/// The agent has not reported the call before it asks about it.
#[tokio::test]
async fn a_question_shows_a_clients_tool_as_the_clients() {
    let mut f = Fixture::new().await;
    let tool = asks_for_lent(&mut f, &[]).await;
    let mut question = command_question("c");
    question["toolCall"]["_meta"] =
        json!({"claudeCode": {"toolName": format!("mcp__client-tools__{tool}")}});
    f.ask(7, "session/request_permission", question).await;
    let call = shown(&f);
    assert_eq!(call["status"], "pending-confirmation");
    assert_eq!(
        call["contributor"],
        json!({"kind": "client", "clientId": "c1"})
    );
}
