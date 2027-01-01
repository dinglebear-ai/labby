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
        outside: Arc::default(),
        record: None,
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
    assert!(refused.unwrap().is_err());
    let replay = resume(
        &request_cancel,
        &state,
        answers,
        "owner-a",
        "binding-a",
        &Default::default(),
    )
    .await;
    assert!(replay.is_none(), "a consumed state cannot be replayed");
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
    .unwrap()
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
    .unwrap()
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
    assert!(matches!(done, Some(Ok(CallToolResponse::Complete(_)))));
    assert_eq!(shown, "github::merge");
}

/// A sign-in in the browser takes longer than one request should.
#[tokio::test(start_paused = true)]
async fn a_long_sign_in_does_not_hold_one_request() {
    let (asks_tx, asks) = mpsc::channel(4);
    let mut input = input(asks, "owner-out", "binding-out");
    let outside = Arc::clone(&input.outside);
    let run: RunFuture = Box::pin(async move {
        ask(&asks_tx, "k1").await.unwrap();
        outside.finishing(true);
        tokio::time::sleep(SIGN_IN_ROUND * 3 / 2).await;
        outside.finishing(false);
        // Another question comes up while the client is between two requests
        // or waits: it is asked once.
        let second = ask(&asks_tx, "k2").await.unwrap();
        Ok(CallToolResult::success(vec![ContentBlock::text(
            second["k2"]["action"].as_str().unwrap().to_string(),
        )]))
    });
    input.wait = Duration::from_secs(600);
    let request_cancel = CancellationToken::new();
    let first = run_with_inline_input(&request_cancel, CancellationToken::new(), run, input)
        .await
        .unwrap();
    let CallToolResponse::InputRequired(mut asked) = first else {
        panic!("expected input_required");
    };
    let answer = |key: &str| {
        CodeModeInputResponses::from_iter([(key.to_owned(), json!({"action": "accept"}))])
    };
    let mut rounds = Vec::new();
    let mut answers = answer("k1");
    let text = loop {
        let state = asked.request_state.as_deref().unwrap();
        let response = resume(
            &request_cancel,
            state,
            answers,
            "owner-out",
            "binding-out",
            &RunProgress::default(),
        )
        .await
        .unwrap()
        .unwrap();
        match response {
            CallToolResponse::InputRequired(next) => asked = next,
            CallToolResponse::Complete(result) => break serde_json::to_string(&result).unwrap(),
            other => panic!("unexpected {other:?}"),
        }
        let questions = asked
            .input_requests
            .as_ref()
            .is_some_and(|it| !it.is_empty());
        rounds.push(questions);
        answers = if questions {
            answer("k2")
        } else {
            CodeModeInputResponses::new()
        };
        // The client takes its time, and the run goes on meanwhile.
        tokio::time::sleep(Duration::from_secs(20)).await;
    };
    assert_eq!(rounds, [false, true]);
    assert!(text.contains("accept"), "{text}");
}

/// A sign-in that nobody finishes ends with the rounds the client has for it.
#[tokio::test(start_paused = true)]
async fn the_last_round_of_a_sign_in_ends_in_time() {
    let (asks_tx, asks) = mpsc::channel(4);
    let input = input(asks, "owner-last", "binding-last");
    let outside = Arc::clone(&input.outside);
    let run: RunFuture = Box::pin(async move {
        ask(&asks_tx, "k1").await.unwrap();
        outside.finishing(true);
        outside.over.cancelled().await;
        outside.finishing(false);
        // The rest of the script has a whole request too.
        tokio::time::sleep(Duration::from_secs(20)).await;
        Ok(CallToolResult::success(vec![ContentBlock::text("went on")]))
    });
    let cancel = CancellationToken::new();
    let mut response = run_with_inline_input(&cancel, CancellationToken::new(), run, input)
        .await
        .unwrap();
    let mut answers =
        CodeModeInputResponses::from_iter([("k1".into(), json!({"action": "accept"}))]);
    let mut rounds = 0;
    while let CallToolResponse::InputRequired(asked) = response {
        let sent = tokio::time::Instant::now();
        let state = asked.request_state.unwrap();
        response = resume(
            &cancel,
            &state,
            answers,
            "owner-last",
            "binding-last",
            &RunProgress::default(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(sent.elapsed() <= SIGN_IN_ROUND + Duration::from_secs(1));
        answers = CodeModeInputResponses::new();
        rounds += 1;
    }
    assert_eq!(rounds, usize::from(MAX_RESTS) + 2);
}

/// Runs that wait for an answer do not take the room of one in a sign-in.
#[tokio::test(start_paused = true)]
async fn waiting_runs_do_not_crowd_out_a_sign_in() {
    let cancel = CancellationToken::new();
    let start = async |binding: &str| {
        let (asks_tx, asks) = mpsc::channel(4);
        let input = input(asks, "owner-full", binding);
        let outside = Arc::clone(&input.outside);
        let run: RunFuture = Box::pin(async move {
            drop(ask(&asks_tx, "k1").await);
            outside.finishing(true);
            std::future::pending().await
        });
        run_with_inline_input(&cancel, CancellationToken::new(), run, input).await
    };
    let Ok(CallToolResponse::InputRequired(asked)) = start("signs-in").await else {
        panic!("expected input_required");
    };
    let state = asked.request_state.unwrap();
    let answers = CodeModeInputResponses::from_iter([("k1".into(), json!({"action": "accept"}))]);
    let others = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        for number in 0..MAX_PARKED_PER_OWNER {
            start(&format!("other-{number}")).await.unwrap();
        }
        assert!(
            start("one-more").await.is_err(),
            "the fixture fills the room"
        );
    };
    let progress = RunProgress::default();
    let (rest, ()) = tokio::join!(
        resume(
            &cancel,
            &state,
            answers,
            "owner-full",
            "signs-in",
            &progress
        ),
        others
    );
    let CallToolResponse::InputRequired(rest) = rest.unwrap().unwrap() else {
        panic!("expected a rest");
    };
    assert!(rest.input_requests.is_none());
}

/// The call after a sign-in does not have to fit in what is left of a request.
#[tokio::test(start_paused = true)]
async fn a_call_after_a_late_sign_in_gets_a_request_of_its_own() {
    let (asks_tx, asks) = mpsc::channel(4);
    let input = input(asks, "owner-after", "binding-after");
    let outside = Arc::clone(&input.outside);
    let run: RunFuture = Box::pin(async move {
        ask(&asks_tx, "k1").await.unwrap();
        outside.finishing(true);
        tokio::time::sleep(Duration::from_secs(20)).await;
        outside.finishing(false);
        tokio::time::sleep(Duration::from_secs(15)).await;
        Ok(CallToolResult::success(vec![ContentBlock::text("called")]))
    });
    let cancel = CancellationToken::new();
    let mut response = run_with_inline_input(&cancel, CancellationToken::new(), run, input)
        .await
        .unwrap();
    let mut answers =
        CodeModeInputResponses::from_iter([("k1".into(), json!({"action": "accept"}))]);
    let mut took = Vec::new();
    while let CallToolResponse::InputRequired(asked) = response {
        let sent = tokio::time::Instant::now();
        let state = asked.request_state.unwrap();
        response = resume(
            &cancel,
            &state,
            answers,
            "owner-after",
            "binding-after",
            &RunProgress::default(),
        )
        .await
        .unwrap()
        .unwrap();
        took.push(sent.elapsed().as_secs());
        answers = CodeModeInputResponses::new();
    }
    assert_eq!(took, [25, 10]);
}

/// A client that leaves during a sign-in does not leave its script running.
#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_come_back_ends_the_run() {
    let (asks_tx, asks) = mpsc::channel(4);
    let input = input(asks, "owner-gone", "binding-gone");
    let outside = Arc::clone(&input.outside);
    let cancel = CancellationToken::new();
    let run: RunFuture = Box::pin(async move {
        ask(&asks_tx, "k1").await.unwrap();
        outside.finishing(true);
        std::future::pending().await
    });
    let request_cancel = CancellationToken::new();
    let first = run_with_inline_input(&request_cancel, cancel.clone(), run, input)
        .await
        .unwrap();
    let CallToolResponse::InputRequired(asked) = first else {
        panic!("expected input_required");
    };
    let answers = CodeModeInputResponses::from_iter([("k1".into(), json!({"action": "accept"}))]);
    let state = asked.request_state.unwrap();
    let rest = resume(
        &request_cancel,
        &state,
        answers,
        "owner-gone",
        "binding-gone",
        &RunProgress::default(),
    )
    .await
    .unwrap()
    .unwrap();
    let CallToolResponse::InputRequired(rest) = rest else {
        panic!("expected a rest");
    };
    assert!(rest.input_requests.is_none());
    assert!(!cancel.is_cancelled());
    tokio::time::timeout(REST_TTL * 2, cancel.cancelled())
        .await
        .unwrap();
}
