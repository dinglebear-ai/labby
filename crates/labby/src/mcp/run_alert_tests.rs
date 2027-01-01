use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::dispatch::agent_events::test_alerts;

/// A run of `ana`'s that started `seconds` ago.
fn run(events: &Arc<AgentEvents>, seconds: u64) -> RunAlert {
    RunAlert {
        owner: Some((Arc::clone(events), "ana".into())),
        started: Instant::now()
            .checked_sub(Duration::from_secs(seconds))
            .unwrap(),
    }
}

#[tokio::test]
async fn each_way_a_long_run_ends_is_told_once_and_a_short_run_never() {
    let (events, reader) = test_alerts::following_runs("ana").await;
    let good = || {
        let mut result = CallToolResult::success(vec![]);
        result.structured_content = Some(json!({"execution_id": "exec_1"}));
        Ok(result)
    };
    let cases: [(Result<CallToolResult, ErrorData>, bool, Value, Value); 4] = [
        (good(), false, json!("succeeded"), json!("exec_1")),
        (good(), true, json!("cancelled"), json!("exec_1")),
        (
            Ok(CallToolResult::error(vec![])),
            false,
            json!("failed"),
            Value::Null,
        ),
        (
            Err(ErrorData::internal_error("no runner", None)),
            false,
            json!("failed"),
            Value::Null,
        ),
    ];
    run(&events, 5).ended(&good(), false);
    drop(run(&events, 5));
    let mut expected = Vec::new();
    for (result, cancelled, outcome, id) in cases {
        run(&events, 31).ended(&result, cancelled);
        expected.push((outcome, id));
        reader.wait_for(expected.len()).await;
    }
    // As when a task ends with its lifetime.
    drop(run(&events, 31));
    expected.push((json!("cancelled"), Value::Null));
    let seen = reader.wait_for(expected.len()).await;
    let seen: Vec<_> = seen
        .iter()
        .map(|event| {
            let data = &event["data"];
            (data["outcome"].clone(), data["execution_id"].clone())
        })
        .collect();
    assert_eq!(seen, expected);
}
