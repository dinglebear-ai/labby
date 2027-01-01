use std::sync::Arc;
use std::time::Duration;

use labby_codemode::recorder::{CallEnd, CodeModeRunRecorder as _, StartedCall};
use serde_json::json;

use super::*;

const TTL: Duration = Duration::from_mins(10);

fn call(seq: u64, tool: &str) -> StartedCall {
    StartedCall {
        seq,
        tool: tool.to_owned(),
        params: Some(format!("{{\"n\":{seq}}}")),
        read_only: tool.ends_with("read"),
    }
}

fn ok(text: &str) -> CallEnd {
    CallEnd::Ok {
        result: Some(text.to_owned()),
        artifact: None,
    }
}

async fn store(dir: &tempfile::TempDir) -> Arc<RunStore> {
    RunStore::open(dir.path().join("runs.db")).await.unwrap()
}

#[tokio::test]
async fn a_killed_process_leaves_what_ended_and_what_may_have_happened() {
    let dir = tempfile::tempdir().unwrap();
    let first = store(&dir).await;
    let run = first.recorder("ann");
    run.describe("exec-1", false);
    run.call_started(call(1, "a::write")).await;
    run.call_ended(1, ok("\"done\""));
    run.call_started(call(2, "a::write")).await;
    run.keep("handle", "", TTL).await;
    run.call_started(call(3, "a::ask")).await;
    run.call_waits(3, true).await;
    run.call_started(call(4, "b::slow")).await;
    run.call_became_task(4, "b".into(), "t-4".into()).await;
    run.call_started(call(5, "a::write")).await;
    run.call_ended(
        5,
        CallEnd::Failed {
            kind: "timeout".into(),
            no_effects: false,
            answered: false,
        },
    );
    run.call_started(call(6, "a::write")).await;
    // Killed: nothing is dropped in order.
    first.die();
    std::mem::forget(run);

    let second = store(&dir).await;
    let found = second.find("handle", "", "ann").await.unwrap().unwrap();
    assert_eq!(found.state, StoredRunState::Interrupted);
    assert_eq!(found.execution_id.as_deref(), Some("exec-1"));
    use StoredCallState::{Ok, Started, Uncertain, Waiting};
    let states = found
        .calls
        .iter()
        .map(|call| call.state)
        .collect::<Vec<_>>();
    assert_eq!(states, [Ok, Started, Waiting, Started, Uncertain, Started]);
    assert_eq!(found.calls[0].result.as_deref(), Some("\"done\""));
    assert_eq!(found.calls[3].task, Some(("b".into(), "t-4".into())));

    second
        .settle_call(&found.run_id, 4, ok("\"late\""))
        .await
        .unwrap();
    let found = second.find("handle", "", "ann").await.unwrap().unwrap();
    assert_eq!(found.calls[3].result.as_deref(), Some("\"late\""));
}

#[tokio::test]
async fn a_finished_result_outlives_the_process_for_its_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let first = store(&dir).await;
    let run = first.recorder("ann");
    run.keep("handle", "code", TTL).await;
    run.keep("second", "code", TTL).await;
    run.finish(RunOutcome::Result(json!({"content": []}))).await;
    drop((run, first));

    let second = store(&dir).await;
    for handle in ["handle", "second"] {
        let found = second.find(handle, "code", "ann").await.unwrap().unwrap();
        let result = StoredRunState::Finished(Some(json!({"content": []})));
        assert_eq!(found.state, result);
    }
    for (handle, binding, owner) in [
        ("handle", "code", "bob"),
        ("handle", "other", "ann"),
        ("nope", "code", "ann"),
    ] {
        assert_eq!(second.find(handle, binding, owner).await.unwrap(), None);
    }
}

#[tokio::test]
async fn a_tool_that_became_more_than_a_reader_is_recorded_so() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir).await;
    let run = store.recorder("ann");
    run.keep("handle", "", TTL).await;
    let now = |seq| StartedCall {
        read_only: false,
        ..call(seq, "a::read")
    };
    assert!(run.call_started(call(1, "a::read")).await);
    assert!(run.call_started(now(1)).await);
    // It never goes back, and a lost first record is made up for.
    assert!(run.call_started(call(1, "a::read")).await);
    assert!(run.call_started(now(2)).await);
    let found = store.find("handle", "", "ann").await.unwrap().unwrap();
    let calls: Vec<_> = found.calls.iter().map(|c| (c.seq, c.read_only)).collect();
    assert_eq!(calls, [(1, false), (2, false)]);
}

#[tokio::test]
async fn a_change_that_cannot_be_recorded_is_not_made() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir).await;
    let run = store.recorder("ann");
    run.keep("handle", "", TTL).await;
    assert!(run.call_started(call(1, "a::write")).await);
    let conn = rusqlite::Connection::open(dir.path().join("runs.db")).unwrap();
    let fail = |change: &str| {
        conn.execute_batch(&format!(
            "CREATE TRIGGER t BEFORE {change} BEGIN SELECT RAISE(ABORT, 'full'); END"
        ))
        .unwrap();
    };
    let heal = || conn.execute_batch("DROP TRIGGER t").unwrap();
    fail("UPDATE ON calls");
    assert!(!run.call_waits(1, false).await);
    run.call_became_task(1, "a".into(), "native".into()).await;
    heal();
    // Its task is not on record, so the call must not look merely unanswered.
    assert!(run.call_waits(1, true).await);
    let found = store.find("handle", "", "ann").await.unwrap().unwrap();
    assert_eq!(found.calls[0].state, StoredCallState::Started);
    fail("INSERT ON calls");
    assert!(!run.call_started(call(2, "a::write")).await);
    assert!(run.call_started(call(3, "a::read")).await);
    heal();

    // A run that never got on disk has no report that could mislead.
    fail("INSERT ON runs");
    let run = store.recorder("ann");
    run.keep("other", "", TTL).await;
    assert!(run.call_started(call(1, "a::write")).await);
}

#[tokio::test]
async fn a_run_without_a_handle_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir).await;
    let run = store.recorder("ann");
    run.call_started(call(1, "a::write")).await;
    run.finish(RunOutcome::Result(json!({}))).await;
    drop(run);
    store.recorder("x").keep("x", "", TTL).await;
    let conn = rusqlite::Connection::open(dir.path().join("runs.db")).unwrap();
    let count = |table| {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        conn.query_row(&sql, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!((count("runs"), count("calls")), (1, 0));
}

#[tokio::test]
async fn a_run_that_ends_just_before_it_is_kept_is_finished() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir).await;
    let run = store.recorder("ann");
    run.finish(RunOutcome::Result(json!({}))).await;
    run.keep("handle", "", TTL).await;
    drop(run);
    let found = store.find("handle", "", "ann").await.unwrap().unwrap();
    assert_eq!(found.state, StoredRunState::Finished(Some(json!({}))));
}

#[tokio::test]
async fn a_run_of_another_live_process_is_working_until_that_one_ends() {
    let dir = tempfile::tempdir().unwrap();
    let first = store(&dir).await;
    let run = first.recorder("ann");
    run.keep("handle", "", TTL).await;
    let second = store(&dir).await;
    let state = async || {
        second
            .find("handle", "", "ann")
            .await
            .unwrap()
            .unwrap()
            .state
    };
    assert_eq!(state().await, StoredRunState::Working { elsewhere: true });
    first.die();
    assert_eq!(state().await, StoredRunState::Interrupted);
}

#[tokio::test]
async fn stopping_a_run_from_outside_interrupts_it_and_cancelling_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir).await;
    let run = store.recorder("ann");
    run.keep("dropped", "", TTL).await;
    drop(run);
    let run = store.recorder("ann");
    run.keep("cancelled", "", TTL).await;
    run.finish(RunOutcome::Cancelled).await;
    drop(run);
    let state = async |handle| store.find(handle, "", "ann").await.unwrap().unwrap().state;
    assert_eq!(state("dropped").await, StoredRunState::Interrupted);
    assert_eq!(state("cancelled").await, StoredRunState::Cancelled);
}

#[tokio::test]
async fn an_expired_run_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir).await;
    let run = store.recorder("ann");
    run.keep("short", "", Duration::from_millis(1)).await;
    run.finish(RunOutcome::Result(json!({}))).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(store.find("short", "", "ann").await.unwrap(), None);
    // Also from the disk, though nobody starts another run.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let file = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|end| end == "db" || end == "sqlite3")
        })
        .unwrap();
    let left: i64 = rusqlite::Connection::open(file)
        .unwrap()
        .query_row("SELECT count(*) FROM runs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn only_the_account_of_labby_can_read_the_files() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir).await;
    store.recorder("ann").keep("handle", "", TTL).await;
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let entry = entry.unwrap();
        let mode = entry.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{:?}", entry.path());
    }
}
