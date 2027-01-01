//! Tests for inline Code Mode input delivery.
use super::*;
use rmcp::model::ContentBlock;
use serde_json::json;
use tokio::sync::oneshot;

fn form() -> serde_json::Value {
    json!({
        "method": "elicitation/create",
        "params": {"mode": "form", "message": "Proceed?",
            "requestedSchema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}}
    })
}

fn input(asks: mpsc::Receiver<InputAsk>, owner: &str, binding: &str) -> InlineInput {
    InlineInput {
        asks,
        first: None,
        owner: owner.into(),
        binding: binding.into(),
        wait: Duration::from_secs(60),
        progress: Default::default(),
    }
}

async fn ask(
    broker: &mpsc::Sender<InputAsk>,
    key: &str,
) -> Result<CodeModeInputResponses, CodeModeInputError> {
    let (reply, answer) = oneshot::channel();
    let mut requests = CodeModeInputRequests::new();
    requests.insert(key.to_string(), form());
    broker.send(InputAsk { requests, reply }).await.unwrap();
    answer.await.unwrap()
}

#[tokio::test]
async fn parks_resumes_and_finishes() {
    let (asks_tx, asks) = mpsc::channel(4);
    let run: RunFuture = Box::pin(async move {
        let answer = ask(&asks_tx, "k1").await.unwrap();
        Ok(CallToolResult::success(vec![ContentBlock::text(
            answer["k1"]["action"].as_str().unwrap().to_string(),
        )]))
    });
    let request_cancel = CancellationToken::new();
    let first = run_with_inline_input(
        &request_cancel,
        CancellationToken::new(),
        run,
        input(asks, "owner-a", "binding-a"),
    )
    .await
    .unwrap();
    let CallToolResponse::InputRequired(required) = first else {
        panic!("expected input_required");
    };
    let state = required.request_state.unwrap();
    assert!(required.input_requests.unwrap().contains_key("k1"));

    // Wrong owner never reaches the run and burns the state.
    let mut answers = CodeModeInputResponses::new();
    answers.insert("k1".into(), json!({"action": "accept"}));
    let refused = resume(
        &request_cancel,
        &state,
        answers.clone(),
        "owner-b",
        "binding-a",
        &Default::default(),
    )
    .await;
    assert!(refused.is_err());
    let replay = resume(
        &request_cancel,
        &state,
        answers,
        "owner-a",
        "binding-a",
        &Default::default(),
    )
    .await;
    assert!(replay.is_err(), "a consumed state cannot be replayed");
}

#[tokio::test]
async fn resume_delivers_answers_to_the_run() {
    let (asks_tx, asks) = mpsc::channel(4);
    let run: RunFuture = Box::pin(async move {
        let answer = ask(&asks_tx, "k1").await.unwrap();
        Ok(CallToolResult::success(vec![ContentBlock::text(
            answer["k1"]["action"].as_str().unwrap().to_string(),
        )]))
    });
    let request_cancel = CancellationToken::new();
    let CallToolResponse::InputRequired(required) = run_with_inline_input(
        &request_cancel,
        CancellationToken::new(),
        run,
        input(asks, "owner-c", "binding-c"),
    )
    .await
    .unwrap() else {
        panic!("expected input_required");
    };
    let mut answers = CodeModeInputResponses::new();
    answers.insert("k1".into(), json!({"action": "accept"}));
    let done = resume(
        &request_cancel,
        required.request_state.as_deref().unwrap(),
        answers,
        "owner-c",
        "binding-c",
        &Default::default(),
    )
    .await
    .unwrap();
    let CallToolResponse::Complete(result) = done else {
        panic!("expected completion");
    };
    assert_eq!(
        result.content[0].as_text().map(|text| text.text.as_str()),
        Some("accept")
    );
}

#[test]
fn outstanding_replies_only_when_every_key_is_answered() {
    let mut outstanding = Outstanding::default();
    let (reply, mut answer) = oneshot::channel();
    let mut requests = CodeModeInputRequests::new();
    requests.insert("a".into(), form());
    requests.insert("b".into(), form());
    outstanding.push(InputAsk { requests, reply });
    let mut partial = CodeModeInputResponses::new();
    partial.insert("a".into(), json!({"action": "accept"}));
    outstanding.deliver(partial);
    assert!(answer.try_recv().is_err());
    assert_eq!(outstanding.unanswered().len(), 1);
    let mut rest = CodeModeInputResponses::new();
    rest.insert("b".into(), json!({"action": "decline"}));
    outstanding.deliver(rest);
    assert_eq!(answer.try_recv().unwrap().unwrap().len(), 2);
}

#[tokio::test]
async fn parallel_asks_raised_by_the_run_share_one_round() {
    let (asks_tx, asks) = mpsc::channel(4);
    // The second ask is raised only after the run is polled again, as a
    // parallel upstream call would be.
    let run: RunFuture = Box::pin(async move {
        let first = ask(&asks_tx, "k1");
        let second = async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            ask(&asks_tx, "k2").await
        };
        let (first, second) = tokio::join!(first, second);
        first.unwrap();
        second.unwrap();
        Ok(CallToolResult::success(vec![ContentBlock::text("done")]))
    });
    let request_cancel = CancellationToken::new();
    let CallToolResponse::InputRequired(required) = run_with_inline_input(
        &request_cancel,
        CancellationToken::new(),
        run,
        input(asks, "owner-d", "binding-d"),
    )
    .await
    .unwrap() else {
        panic!("expected input_required");
    };
    let requests = required.input_requests.unwrap();
    assert!(requests.contains_key("k1") && requests.contains_key("k2"));
}

#[tokio::test]
async fn a_run_that_finishes_while_parked_returns_its_result_on_retry() {
    let (asks_tx, asks) = mpsc::channel(4);
    let run: RunFuture = Box::pin(async move {
        // Ask, then give up on its own (as a run timeout would) without an answer.
        let (reply, _answer) = oneshot::channel();
        let mut requests = CodeModeInputRequests::new();
        requests.insert("k1".into(), form());
        asks_tx.send(InputAsk { requests, reply }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(CallToolResult::success(vec![ContentBlock::text(
            "timed out",
        )]))
    });
    let request_cancel = CancellationToken::new();
    let CallToolResponse::InputRequired(required) = run_with_inline_input(
        &request_cancel,
        CancellationToken::new(),
        run,
        input(asks, "owner-e", "binding-e"),
    )
    .await
    .unwrap() else {
        panic!("expected input_required");
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut answers = CodeModeInputResponses::new();
    answers.insert("k1".into(), json!({"action": "accept"}));
    let CallToolResponse::Complete(result) = resume(
        &request_cancel,
        required.request_state.as_deref().unwrap(),
        answers,
        "owner-e",
        "binding-e",
        &Default::default(),
    )
    .await
    .unwrap() else {
        panic!("expected the run's own result");
    };
    assert_eq!(
        result.content[0].as_text().map(|text| text.text.as_str()),
        Some("timed out")
    );
}

#[tokio::test(start_paused = true)]
async fn an_abandoned_prompt_cancels_the_run() {
    let (asks_tx, asks) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let observed = cancel.clone();
    let run: RunFuture = Box::pin(async move {
        // Like a script that catches input_timeout and asks again: it never
        // stops asking on its own.
        loop {
            let (reply, answer) = oneshot::channel();
            let mut requests = CodeModeInputRequests::new();
            requests.insert(format!("k{}", rand_key()), form());
            if asks_tx.send(InputAsk { requests, reply }).await.is_err() {
                break;
            }
            tokio::select! {
                _ = answer => {}
                () = observed.cancelled() => break,
            }
        }
        Ok(CallToolResult::success(vec![ContentBlock::text("stopped")]))
    });
    let request_cancel = CancellationToken::new();
    let first = run_with_inline_input(
        &request_cancel,
        cancel.clone(),
        run,
        input(asks, "owner-f", "binding-f"),
    )
    .await
    .unwrap();
    assert!(matches!(first, CallToolResponse::InputRequired(_)));
    // Nobody answers: past the wait, the run is cancelled.
    tokio::time::sleep(Duration::from_secs(61)).await;
    assert!(cancel.is_cancelled());
}

fn rand_key() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The retry that answers a parked run's question hears about that run, not
/// about the empty one its own request started with.
#[tokio::test]
async fn the_answering_retry_reports_the_parked_run() {
    let (asks_tx, asks) = mpsc::channel(4);
    let run_progress = RunProgress::default();
    let parked_progress = run_progress.clone();
    use std::sync::Arc;
    let merging = Arc::new(tokio::sync::Notify::new());
    let looked = Arc::new(tokio::sync::Notify::new());
    let (run_merging, run_looked) = (Arc::clone(&merging), Arc::clone(&looked));
    let run: RunFuture = Box::pin(async move {
        ask(&asks_tx, "k1").await.unwrap();
        let _call = labby_codemode::CallProgress::for_test(&run_progress, "github::merge");
        run_merging.notify_one();
        run_looked.notified().await;
        Ok(CallToolResult::success(vec![]))
    });
    let request_cancel = CancellationToken::new();
    let first = run_with_inline_input(
        &request_cancel,
        CancellationToken::new(),
        run,
        InlineInput {
            progress: parked_progress,
            ..input(asks, "owner-p", "binding-p")
        },
    )
    .await
    .unwrap();
    let CallToolResponse::InputRequired(required) = first else {
        panic!("expected input_required");
    };
    let retry = RunProgress::default();
    let answers = CodeModeInputResponses::from_iter([("k1".into(), json!({"action": "accept"}))]);
    let state = required.request_state.unwrap();
    let (done, shown) = tokio::join!(
        resume(
            &request_cancel,
            &state,
            answers,
            "owner-p",
            "binding-p",
            &retry
        ),
        async {
            merging.notified().await;
            let shown = retry.status();
            looked.notify_one();
            shown
        }
    );
    assert!(matches!(done, Ok(CallToolResponse::Complete(_))));
    assert_eq!(shown, "github::merge");
}
