#![allow(clippy::panic)]

use super::*;
use serde_json::json;

#[test]
fn recorded_text_is_redacted_and_bounded() {
    let text = recorded_text(&json!({"password": "hunter2", "q": "x"}), 512).unwrap();
    assert!(!text.contains("hunter2"), "{text}");
    assert!(text.contains("\"q\":\"x\""), "{text}");
    assert_eq!(recorded_text(&json!("x".repeat(600)), 512), None);
}

#[test]
fn a_failure_keeps_whether_it_may_have_changed_something() {
    let end = |error| match call_end(&Err(error)) {
        CallEnd::Failed {
            no_effects,
            answered,
            ..
        } => (no_effects, answered),
        CallEnd::Ok { .. } => panic!("an error is no success"),
    };
    let new = CodeModeCallError::new;
    assert_eq!(end(new("timeout", "no answer")), (false, false));
    assert_eq!(end(new("cancelled", "stopped")), (false, false));
    assert_eq!(end(new("invalid_param", "bad")), (true, false));
    assert_eq!(
        end(new("conflict", "row exists").answered_by_server()),
        (false, true)
    );
    // The server picks the kind; that a tool ran is what counts.
    let ran = end(CodeModeCallError::tool_execution(
        "a::b",
        "conflict",
        None,
        "the tool said no",
        Default::default(),
        Default::default(),
        None,
    ));
    assert_eq!(ran, (false, true));
}

#[derive(Default)]
struct Seen(std::sync::Mutex<Vec<bool>>);

impl CodeModeRunRecorder for Seen {
    fn call_started(&self, call: StartedCall) -> BoxFuture<'_, bool> {
        self.0.lock().unwrap().push(call.read_only);
        Box::pin(std::future::ready(call.read_only))
    }
    fn call_waits(&self, _: u64, _: bool) -> BoxFuture<'_, bool> {
        Box::pin(std::future::ready(true))
    }
    fn call_became_task(&self, _: u64, _: String, _: String) -> BoxFuture<'_, ()> {
        Box::pin(std::future::ready(()))
    }
    fn call_ended(&self, _: u64, _: CallEnd) {}
}

#[tokio::test]
async fn a_call_is_not_sent_when_its_tool_changed_and_that_is_not_recorded() {
    let seen = Arc::new(Seen::default());
    let reader = StartedCall {
        seq: 1,
        tool: "a::b".into(),
        params: None,
        read_only: true,
    };
    let error = start(seen.clone(), reader, may_change("a::b"))
        .await
        .unwrap_err();
    assert_eq!(error.side_effects, CodeModeSideEffectRisk::NoneExpected);
    assert_eq!(*seen.0.lock().unwrap(), [true, false]);
    assert!(may_change("a::b").await.is_ok(), "nothing is recorded here");
}
