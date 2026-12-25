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

/// Hand the mapper an answer that the host accepted earlier.
async fn arrives(f: &Fixture, action: Value) {
    let dispatcher = f.host.dispatcher();
    let context = MapContext {
        provider: &f.adapter,
        dispatcher: &dispatcher,
        session: &f.session,
    };
    let action = serde_json::from_value(action).unwrap();
    f.mapper.client_action(context, &f.chat, &action).await;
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

/// The host takes an answer while the question it is for is on its way out.
#[tokio::test]
async fn an_accepted_answer_whose_question_is_gone_leaves_the_next_one_open() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    asks(&f, 7, "npm test", usual()).await;
    withdraws(&f, 7).await;
    asks(&f, 8, "npm publish", usual()).await;
    for late in [yes(Some("once")), yes(None)] {
        arrives(&f, late).await;
        assert_eq!(f.adapter.calls("respond"), Vec::<Value>::new());
        assert_eq!(shown(&f)["status"], "pending-confirmation");
    }
    let once = pick(&f, "once");
    assert_eq!(answer(&mut f, yes(Some(&once))).await, None);
    agent_got(&f, &[told(8, "once")]).await;
}

/// The same, but the chat shows the call as denied, where AHP has no way back
/// to a question.
#[tokio::test]
async fn a_denied_call_stays_denied_for_a_question_asked_meanwhile() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    asks(&f, 7, "npm test", usual()).await;
    withdraws(&f, 7).await;
    asks(&f, 8, "npm publish", usual()).await;
    arrives(&f, no(Some("no"))).await;
    agent_got(&f, &[told(8, "no")]).await;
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
    let option = |id: &str| Some(json!({"outcome": {"outcome": "selected", "optionId": id}}));
    assert_eq!(outcome(1, true, Some("always")), option("always"));
    assert_eq!(outcome(2, true, Some("2#always")), option("always"));
    assert_eq!(outcome(1, true, None), option("once"));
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
        assert_eq!(outcome(2, false, picked), option("no"));
    }
}
