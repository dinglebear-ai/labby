use super::*;

const ROOM: usize = 24 * 1024;

fn call(seq: u64, tool: &str, state: StoredCallState) -> StoredCall {
    StoredCall {
        seq,
        tool: tool.to_owned(),
        params: Some(json!({ "n": seq }).to_string()),
        read_only: tool.ends_with("read"),
        state,
        error_kind: None,
        result: (state == StoredCallState::Ok).then(|| json!({"id": seq}).to_string()),
        artifact: None,
        task: None,
    }
}

fn interrupted(calls: Vec<StoredCall>) -> Recovered {
    Recovered {
        run: StoredRun {
            run_id: "r".into(),
            state: StoredRunState::Interrupted,
            execution_id: Some("exec_1".into()),
            read_only: false,
            created_ms: 1_798_800_000_000,
            updated_ms: 1_798_800_005_000,
            expires_ms: Some(1_798_886_400_000),
            calls,
        },
        left: HashMap::new(),
        withhold_results: false,
    }
}

fn error_of(recovered: &Recovered, room: usize) -> Value {
    let result = recovered.report(room);
    assert_eq!(result.is_error, Some(true));
    result.structured_content.unwrap()["error"].clone()
}

#[test]
fn the_report_tells_finished_from_uncertain_and_unanswered() {
    let mut stopped = interrupted(vec![
        call(1, "a::write", StoredCallState::Ok),
        call(2, "a::write", StoredCallState::Started),
        call(3, "a::write", StoredCallState::Uncertain),
        call(4, "a::ask", StoredCallState::Waiting),
        call(5, "b::task", StoredCallState::Started),
        call(6, "a::read", StoredCallState::Started),
    ]);
    let asking = &mut stopped.run.calls[4];
    asking.state = StoredCallState::Waiting;
    asking.task = Some(("b".into(), "native".into()));
    stopped.left.insert(5, LeftTask::Asks);
    let error = error_of(&stopped, ROOM);
    assert_eq!(error["kind"], INTERRUPTED);
    assert_eq!(error["side_effects"], "possible");
    assert_eq!(error["recovery"]["same_arguments"], "discouraged");
    let run = &error["run"];
    assert_eq!(
        run["finished_calls"],
        json!([{"tool": "a::write", "params": {"n": 1}, "ok": true, "result": {"id": 1}}])
    );
    let of = |list: &str| {
        let rows = run[list].as_array().unwrap().iter();
        rows.map(|row| row["params"]["n"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(of("uncertain_calls"), [2, 3, 5]);
    assert_eq!(run["uncertain_calls"][2]["asked_a_question"], true);
    assert_eq!(of("unanswered_calls"), [4]);
    assert_eq!(of("unfinished_reads"), [6]);
}

#[test]
fn a_run_that_changed_nothing_may_run_again() {
    let mut refused = call(2, "a::write", StoredCallState::Refused);
    refused.error_kind = Some("invalid_param".into());
    let stopped = interrupted(vec![call(1, "a::read", StoredCallState::Started), refused]);
    let error = error_of(&stopped, ROOM);
    assert_eq!(error["side_effects"], "none_expected");
    assert_eq!(error["recovery"]["same_arguments"], "safe");

    // A tool that ran and failed may have done half of its work, whatever
    // kind its server gives.
    let mut failed = call(1, "a::write", StoredCallState::Failed);
    failed.error_kind = Some("conflict".into());
    let error = error_of(&interrupted(vec![failed]), ROOM);
    assert_eq!(error["side_effects"], "possible");
    assert_eq!(error["recovery"]["same_arguments"], "discouraged");
}

#[test]
fn a_large_report_keeps_the_uncertain_calls_longest() {
    let mut calls: Vec<_> = (0..500)
        .map(|seq| call(seq, "a::write", StoredCallState::Ok))
        .collect();
    calls.push(call(500, "a::last", StoredCallState::Started));
    let stopped = interrupted(calls);
    let size = json!(stopped.report(ROOM)).to_string().len();
    assert!(size <= ROOM + 2048, "{size}");
    let run = &error_of(&stopped, ROOM)["run"];
    assert_eq!(run["finished_calls_count"], 500);
    assert_eq!(run["finished_calls_by_tool"]["a::write"], 500);
    assert_eq!(run["uncertain_calls"][0]["params"]["n"], 500);

    let many = (0..600).map(|seq| call(seq, "a::write", StoredCallState::Started));
    let run = &error_of(&interrupted(many.collect()), ROOM)["run"];
    assert_eq!(run["uncertain_calls_count"], 600);
    assert_eq!(run["uncertain_calls"].as_array().unwrap().len(), SHORT_LIST);
}

#[test]
fn a_task_shows_the_stored_end_and_waits_for_servers_still_at_work() {
    let status = |recovered: Recovered| recovered.into_task("t", ROOM).status();
    let stopped = || {
        let mut call = call(1, "b::task", StoredCallState::Started);
        call.task = Some(("b".into(), "native".into()));
        interrupted(vec![call])
    };
    assert_eq!(status(stopped()), TaskStatus::Completed);
    let mut working = stopped();
    working
        .left
        .insert(1, LeftTask::Working(std::time::Duration::from_secs(60)));
    assert_eq!(status(working), TaskStatus::Working);
    for (state, expected) in [
        (StoredRunState::Cancelled, TaskStatus::Cancelled),
        (
            StoredRunState::Failed(json!({"code": -32603, "message": "x"})),
            TaskStatus::Failed,
        ),
        (StoredRunState::Finished(None), TaskStatus::Completed),
        (
            StoredRunState::Working { elsewhere: true },
            TaskStatus::Working,
        ),
    ] {
        let mut run = stopped();
        run.run.state = state;
        assert_eq!(status(run), expected);
    }
}

/// Nobody put the kept answers before the interceptors that are on now, and the
/// caller asks the server that still works no sooner than it wants.
#[test]
fn a_report_keeps_to_interceptors_labels_and_the_servers_pace() {
    let mut stopped = interrupted(vec![call(1, "a::read", StoredCallState::Ok)]);
    stopped.run.calls[0].result = Some(r#"{"word":"walrus"}"#.into());
    assert!(json!(stopped.report(ROOM)).to_string().contains("walrus"));
    stopped.withhold_results = true;
    let report = json!(stopped.report(ROOM)).to_string();
    assert!(!report.contains("walrus") && report.contains("a::read"));

    let mut stopped = interrupted(vec![call(1, "b::task", StoredCallState::Started)]);
    stopped
        .left
        .insert(1, LeftTask::Working(std::time::Duration::from_secs(60)));
    let task = json!(stopped.into_task("t", ROOM));
    assert_eq!(task["pollIntervalMs"], 60_000);
}
