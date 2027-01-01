//! What a waiting caller hears about a Code Mode run.

use std::sync::{Arc, Mutex};

use rmcp::model::{CallToolResult, GetTaskParams, NumberOrString};
use rmcp::service::NotificationContext;
use rmcp::{ClientHandler, RoleClient, ServerHandler, ServiceExt as _};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::mcp::tasks_test_support::{context, server_fixture};

#[derive(Clone, Default)]
struct Listener(Arc<Mutex<Vec<ProgressNotificationParam>>>);

impl ClientHandler for Listener {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.0.lock().unwrap().push(params);
    }
}

fn token() -> ProgressToken {
    ProgressToken(NumberOrString::String("t".into()))
}

/// Run `work` for a caller that listens, and return what the caller heard.
async fn heard<F: Future<Output = ()>>(
    token: Option<ProgressToken>,
    work: impl FnOnce(RunProgress) -> F,
) -> Vec<ProgressNotificationParam> {
    let (_directory, server, _store, _owner) = server_fixture().await;
    let (server_io, client_io) = tokio::io::duplex(64 * 1024);
    let listener = Listener::default();
    let client = tokio::spawn(listener.clone().serve(client_io));
    let running = server.serve(server_io).await.expect("server");
    let _client = client.await.unwrap().expect("client");
    tokio::time::pause();
    let progress = RunProgress::default();
    report_while(running.peer(), token, &progress, work(progress.clone())).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let reports = listener.0.lock().unwrap().clone();
    reports
}

#[tokio::test]
async fn a_short_run_sends_nothing() {
    let short = heard(Some(token()), |_| {
        tokio::time::sleep(Duration::from_millis(900))
    });
    assert_eq!(short.await, []);
}

#[tokio::test]
async fn a_caller_without_a_token_hears_nothing() {
    let silent = heard(None, |_| tokio::time::sleep(Duration::from_secs(60)));
    assert_eq!(silent.await, []);
}

#[tokio::test]
async fn a_long_run_reports_changes_and_then_a_heartbeat() {
    let reports = heard(Some(token()), |progress| async move {
        let (_, call) = labby_codemode::CallProgress::for_test(&progress, "github::list_prs");
        tokio::time::sleep(Duration::from_secs(5)).await;
        drop(call);
        tokio::time::sleep(Duration::from_secs(15)).await;
    })
    .await;
    let texts: Vec<_> = reports
        .iter()
        .map(|report| report.message.as_deref().unwrap())
        .collect();
    assert_eq!(
        texts,
        [
            "github::list_prs",
            "Running the script · 1 call done",
            "Running the script · 1 call done",
        ],
        "one report per change, then one heartbeat"
    );
    assert!(
        reports
            .windows(2)
            .all(|pair| pair[1].progress > pair[0].progress),
        "progress must grow: {reports:?}"
    );
    assert!(
        reports
            .iter()
            .all(|report| report.progress_token == token())
    );
    assert!(reports.iter().all(|report| report.total.is_none()));
}

#[tokio::test]
async fn a_rapidly_changing_run_is_reported_at_most_twice_a_second() {
    let reports = heard(Some(token()), |progress| async move {
        for _ in 0..1_000 {
            drop(labby_codemode::CallProgress::for_test(&progress, "a::b"));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!((5..=10).contains(&reports.len()), "{}", reports.len());
}

#[tokio::test(start_paused = true)]
async fn a_promoted_run_shows_its_step_in_the_task_status() {
    let (_directory, server, _store, owner) = server_fixture().await;
    let (transport, _client) = tokio::io::duplex(4096);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let message = async |id: &str| {
        running
            .service()
            .get_task(
                GetTaskParams::new(id),
                context(running.peer().clone(), &owner, true),
            )
            .await
            .unwrap()
            .task
            .task
            .status_message
    };
    let ctx = context(running.peer().clone(), &owner, true);
    let response = reporting(ctx, |ctx| {
        let server = running.service().clone();
        let progress = of(&ctx);
        async move {
            let run = async move {
                let (_, first) = labby_codemode::CallProgress::for_test(&progress, "a::first");
                tokio::time::sleep(Duration::from_secs(5)).await;
                drop(first);
                let (_, _second) = labby_codemode::CallProgress::for_test(&progress, "a::second");
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(CallToolResult::success(vec![]))
            };
            server
                .complete_or_promote_to_task(
                    &ctx,
                    CancellationToken::new(),
                    Duration::from_secs(2),
                    run,
                    None,
                    None,
                )
                .await
        }
    })
    .await
    .unwrap();
    let CallToolResponse::Task(created) = response else {
        panic!("a slow run must become a task")
    };
    assert_eq!(created.task.status_message.as_deref(), Some("a::first"));
    let id = created.task.task_id;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(
        message(&id).await.as_deref(),
        Some("a::second · 1 call done")
    );
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(message(&id).await.as_deref(), Some("Finished"));
    running.cancel().await.unwrap();
}

/// A script that throws completes its task with an error result.
#[tokio::test(start_paused = true)]
async fn a_promoted_run_that_ends_in_an_error_does_not_say_finished() {
    let (_directory, server, _store, owner) = server_fixture().await;
    let (transport, _client) = tokio::io::duplex(4096);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let ctx = context(running.peer().clone(), &owner, true);
    let run = async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok(CallToolResult::error(vec![]))
    };
    let response = running
        .service()
        .complete_or_promote_to_task(
            &ctx,
            CancellationToken::new(),
            Duration::from_secs(2),
            run,
            None,
            None,
        )
        .await
        .unwrap();
    let CallToolResponse::Task(created) = response else {
        panic!("a slow run must become a task")
    };
    tokio::time::sleep(Duration::from_secs(5)).await;
    let task = running
        .service()
        .get_task(
            GetTaskParams::new(created.task.task_id),
            context(running.peer().clone(), &owner, true),
        )
        .await
        .unwrap()
        .task
        .task;
    assert_eq!(task.status, rmcp::model::TaskStatus::Completed);
    assert_eq!(task.status_message.as_deref(), Some("Failed"));
    running.cancel().await.unwrap();
}
