//! What an agent asks that no chat can show: the host answers it, since no
//! client can and the agent waits.

use super::*;
use crate::provider::REQUEST_SETTLED_METHOD;

fn form(schema: Value) -> Value {
    json!({"sessionId": "acp-s1", "mode": "form", "message": "Delete 3 files?",
        "requestedSchema": schema})
}

fn link(url: &str) -> Value {
    json!({"sessionId": "acp-s1", "mode": "url", "elicitationId": "l1",
        "message": "Open me", "url": url})
}

fn cancel() -> Value {
    json!({"action": "cancel"})
}

fn cancelled() -> Value {
    json!({"outcome": {"outcome": "cancelled"}})
}

fn not_found() -> Value {
    json!({"error": {"code": -32601, "message": "Method not found"}})
}

/// Requests no chat can show, with the answer the agent gets.
fn unshown() -> Vec<(&'static str, Value, Value)> {
    vec![
        (
            "elicitation/create",
            form(json!({"type": "object", "properties": {"x": {"title": "X"}}})),
            cancel(),
        ),
        (
            "elicitation/create",
            form(json!({"type": "object", "properties": ["x"]})),
            cancel(),
        ),
        (
            "elicitation/create",
            json!({"sessionId": "acp-s1", "mode": "form", "message": " ",
                "requestedSchema": {"type": "object", "properties": {}}}),
            cancel(),
        ),
        ("elicitation/create", link("vscode://file/a"), cancel()),
        (
            "elicitation/create",
            link("javascript://x/%0aalert(1)"),
            cancel(),
        ),
        (
            "session/request_permission",
            json!({"sessionId": "acp-s1", "toolCall": {"title": "Write file"},
                "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}),
            cancelled(),
        ),
        (
            "_vendor/pick_branch",
            json!({"sessionId": "acp-s1", "branches": ["main"]}),
            not_found(),
        ),
        ("_vendor/bare", Value::Null, not_found()),
    ]
}

/// What the client heard under `_meta.acp`, up to the settlement of `id`.
async fn heard(f: &mut Fixture, id: i64) -> Vec<Value> {
    let mut heard = Vec::new();
    loop {
        let text = tokio::time::timeout(Duration::from_secs(5), f.conn.outbound.recv())
            .await
            .expect("told in time")
            .expect("connection open");
        let frame: Value = serde_json::from_str(&text).unwrap();
        let action = &frame["params"]["action"];
        if action["type"] != "session/metaChanged" || action["_meta"]["acp"].is_null() {
            continue;
        }
        let acp = action["_meta"]["acp"].clone();
        let over = acp["method"] == REQUEST_SETTLED_METHOD && acp["params"]["requestId"] == id;
        if heard.last() != Some(&acp) {
            heard.push(acp);
        }
        if over {
            return heard;
        }
    }
}

#[tokio::test]
async fn a_form_with_no_questions_is_a_message_to_accept_or_decline() {
    let answers = [
        ("accept", json!({"action": "accept", "content": {}})),
        ("decline", json!({"action": "decline"})),
    ];
    for schema in [
        json!({"type": "object", "properties": {}}),
        json!({"type": "object"}),
    ] {
        for (response, expected) in &answers {
            let mut f = Fixture::new().await;
            f.start_turn("t1").await;
            f.ask(9, "elicitation/create", form(schema.clone())).await;
            assert_eq!(
                asked(&f),
                [json!({"id": "elicitation-9", "message": "Delete 3 files?"})]
            );
            assert_eq!(f.adapter.calls("respond"), Vec::<Value>::new());
            f.dispatch(
                json!({"type": "chat/inputCompleted", "requestId": "elicitation-9",
                "response": response}),
            )
            .await;
            f.eventually(|f| f.adapter.calls("respond").len() == 1)
                .await;
            assert_eq!(
                f.adapter.calls("respond"),
                [json!({"id": 9, "outcome": expected})]
            );
        }
    }
}

#[tokio::test]
async fn what_no_chat_can_show_is_answered_and_the_turn_goes_on() {
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    for (id, (method, params, answer)) in (20..).zip(unshown()) {
        let before = f.adapter.calls("respond").len();
        f.ask(id, method, params.clone()).await;
        f.eventually(|f| f.adapter.calls("respond").len() > before)
            .await;
        assert_eq!(
            f.adapter.calls("respond")[before..],
            [json!({"id": id, "outcome": answer})],
            "{method} {params}"
        );
        // Clients hear of the request, then of its answer.
        let settled = if answer.get("error").is_some() {
            answer
        } else {
            json!({"result": answer})
        };
        assert_eq!(
            heard(&mut f, id).await,
            [
                json!({"method": method, "params": params, "requestId": id}),
                json!({"method": REQUEST_SETTLED_METHOD,
                    "params": {"requestId": id, "method": method, "answer": settled}}),
            ]
        );
    }
    assert_eq!(asked(&f), Vec::<Value>::new());
    f.update(text_chunk("agent_message_chunk", "went on")).await;
    let turn = json!(f.chat_state().active_turn.unwrap());
    assert_eq!(turn["id"], "t1");
    assert!(turn.to_string().contains("went on"), "{turn}");
}

#[tokio::test]
async fn what_no_chat_can_show_starts_no_turn() {
    let f = Fixture::new().await;
    for (id, (method, params, _)) in (20..).zip(unshown()) {
        f.ask(id, method, params).await;
    }
    f.eventually(|f| f.adapter.calls("respond").len() == unshown().len())
        .await;
    let chat = f.chat_state();
    assert!(chat.active_turn.is_none());
    assert_eq!(chat.turns.len(), 0);
}

/// The agent may not finish the replay without its answers.
#[tokio::test]
async fn what_no_chat_can_show_is_answered_during_the_replay() {
    let mut f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "before")).await;
    for (id, (method, params, _)) in (20..).zip(unshown()) {
        f.ask(id, method, params).await;
    }
    f.eventually(|f| f.adapter.calls("respond").len() == unshown().len())
        .await;
    // One that a chat can show waits for the replay.
    f.ask(9, "elicitation/create", link("https://example.com/"))
        .await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.chat_state().turns.len(), 1);
    assert_eq!(asked(&f).len(), 1);
    assert_eq!(f.adapter.calls("respond").len(), unshown().len());
    f.dispatch(json!({"type": "chat/inputCompleted", "requestId": "l1", "response": "accept"}))
        .await;
    f.eventually(|f| f.adapter.calls("respond").len() == unshown().len() + 1)
        .await;
}

/// A fork goes on without its history when that does not load.
#[tokio::test]
async fn a_question_of_a_replay_that_failed_is_answered() {
    let f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.ask(9, "elicitation/create", link("https://example.com/"))
        .await;
    f.notify(HISTORY_LOADED_METHOD, json!({"failed": true}))
        .await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    assert_eq!(
        f.adapter.calls("respond"),
        [json!({"id": 9, "outcome": cancel()})]
    );
    assert_eq!(asked(&f), Vec::<Value>::new());
}

#[tokio::test]
async fn questions_past_the_limit_are_answered_and_the_others_stay() {
    let limit = i64::try_from(super::super::MAX_HELD_REQUESTS).unwrap();
    // About one tool call: one shows and the limit waits behind it.
    let mut f = Fixture::new().await;
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    for id in 0..limit + 3 {
        f.ask(id, "session/request_permission", command_question("one"))
            .await;
    }
    f.eventually(|f| f.adapter.calls("respond").len() == 2)
        .await;
    let answer = |id: i64, outcome: Value| json!({"id": id, "outcome": outcome});
    assert_eq!(
        f.adapter.calls("respond"),
        [
            answer(limit + 1, cancelled()),
            answer(limit + 2, cancelled())
        ]
    );
    f.dispatch(command_answer(true)).await;
    f.eventually(|f| f.adapter.calls("respond").len() == 3)
        .await;
    assert_eq!(f.adapter.calls("respond")[2]["id"], 0);

    // During a replay.
    let f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    for id in 0..=limit {
        f.ask(id, "elicitation/create", link("https://example.com/"))
            .await;
    }
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    assert_eq!(f.adapter.calls("respond"), [answer(limit, cancel())]);
}

#[tokio::test]
async fn a_subagents_request_that_no_chat_can_show_is_answered() {
    let f = Fixture::new().await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    for (id, (method, mut params, _)) in (20..).zip(unshown()) {
        if params.is_object() {
            params["sessionId"] = json!("sub-1");
        }
        f.ask(id, method, params).await;
    }
    f.eventually(|f| f.adapter.calls("respond").len() == unshown().len())
        .await;
    let expected: Vec<Value> = (20..)
        .zip(unshown())
        .map(|(id, (_, _, answer))| json!({"id": id, "outcome": answer}))
        .collect();
    assert_eq!(f.adapter.calls("respond"), expected);
}

/// Every session's events go through one loop.
#[tokio::test]
async fn an_agent_that_takes_no_answers_holds_up_nothing() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.adapter.hold_answers();
    let asks = async {
        for (id, (method, params, _)) in (20..).zip(unshown()) {
            f.ask(id, method, params).await;
        }
        f.update(text_chunk("agent_message_chunk", "went on")).await;
    };
    tokio::time::timeout(Duration::from_secs(5), asks)
        .await
        .expect("nothing waits for the agent");
}

/// The log says what the host answered by itself, with none of the agent's text.
#[tokio::test]
async fn the_log_has_each_answer_the_host_gave_itself() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let log = crate::test_log::TestLog::start();
    f.ask(9, "elicitation/create", link("vscode://file/a"))
        .await;
    let line = log.line(&["no chat can show"]);
    assert!(line.contains("elicitation/create"), "{line}");
    assert!(!line.contains("vscode"), "{line}");
    f.ask(10, "_vendor/made-up", json!({"sessionId": "acp-s1"}))
        .await;
    assert!(!log.text().contains("_vendor"), "{}", log.text());
}
