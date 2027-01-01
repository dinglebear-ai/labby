//! Progress on a shared pooled connection reaches the call it belongs to.

use std::sync::Arc;
use std::time::Duration;

use labby_codemode::{CallProgress, RunProgress};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, NumberOrString,
    ProgressNotificationParam, ProgressToken, ServerCapabilities, ServerConfig,
};
use rmcp::service::{ClientServiceExt as _, PeerRequestOptions, RequestContext};
use rmcp::{ErrorData, RoleClient, RoleServer, ServerHandler, ServiceExt as _};
use tokio::sync::{Barrier, Notify};

use super::super::connect::OrderedRelayNotificationTransport;
use super::super::tool_call_cancel::call_tool_once_with_options_cancel_aware;
use super::{PooledProgress, ProgressRoute};

fn token(number: i64) -> ProgressToken {
    ProgressToken(NumberOrString::Number(number))
}

/// Reports its own tool name, then waits to be let go.
#[derive(Clone)]
struct Reporter {
    release: Arc<Notify>,
    both_in: Arc<Barrier>,
}

impl ServerHandler for Reporter {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let token = context.meta.get_progress_token().expect("a token");
        self.both_in.wait().await;
        context
            .peer
            .notify_progress(
                ProgressNotificationParam::new(token, 2.0)
                    .with_total(5.0)
                    .with_message(format!("from {}", request.name)),
            )
            .await
            .expect("sent");
        self.release.notified().await;
        Ok(CallToolResult::success(vec![ContentBlock::text("ok")]).into())
    }
}

async fn eventually(run: &RunProgress, want: &str) {
    for _ in 0..200 {
        if run.status().contains(want) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never saw {want:?}, last: {:?}", run.status());
}

#[tokio::test]
async fn each_call_on_a_shared_connection_hears_only_its_own_progress() {
    let release = Arc::new(Notify::new());
    let server = Reporter {
        release: Arc::clone(&release),
        both_in: Arc::new(Barrier::new(2)),
    };
    let (server_io, client_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let running = server.serve(server_io).await.expect("server");
        running.waiting().await.ok();
    });
    let routes = PooledProgress::default();
    let transport = OrderedRelayNotificationTransport::new(
        rmcp::transport::IntoTransport::<RoleClient, _, _>::into_transport(client_io),
        Some(routes.interceptor()),
    );
    let client = ()
        .serve_with_lifecycle(
            transport,
            rmcp::service::ClientLifecycleMode::Discover {
                preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("client");

    let runs = [RunProgress::default(), RunProgress::default()];
    let calls = ["one", "two"].map(|name| {
        let run = &runs[usize::from(name == "two")];
        let (call, guard) = CallProgress::for_test(run, name);
        let route = ProgressRoute {
            connection: routes.clone(),
            call,
        };
        let peer = client.peer().clone();
        tokio::spawn(async move {
            let _guard = guard;
            call_tool_once_with_options_cancel_aware(
                &peer,
                "up",
                CallToolRequestParams::new(name),
                PeerRequestOptions::no_options(),
                Some(&route),
            )
            .await
        })
    });
    eventually(&runs[0], "one 2/5 (from one)").await;
    eventually(&runs[1], "two 2/5 (from two)").await;
    release.notify_waiters();
    for call in calls {
        call.await.expect("joined").expect("answered");
    }
    assert!(
        routes.lock().calls.is_empty(),
        "a finished call must not stay registered"
    );
    drop(client);
    server.abort();
}

#[test]
fn a_report_that_beats_its_registration_is_kept_for_it_alone() {
    let routes = PooledProgress::default();
    for number in 0..20 {
        routes.deliver(
            ProgressNotificationParam::new(token(number), 1.0).with_message(format!("n{number}")),
        );
    }
    assert_eq!(routes.lock().early.len(), super::MAX_EARLY);
    let run = RunProgress::default();
    let (call, _guard) = CallProgress::for_test(&run, "a::b");
    let _route = routes.register(token(19), &call);
    assert_eq!(run.status(), "a::b (n19)");
    assert_eq!(routes.lock().early.len(), super::MAX_EARLY - 1);
}

#[test]
fn an_early_report_that_is_huge_or_cannot_match_is_not_kept() {
    let routes = PooledProgress::default();
    routes.deliver(ProgressNotificationParam::new(
        ProgressToken(NumberOrString::String("t".into())),
        1.0,
    ));
    routes.deliver(
        ProgressNotificationParam::new(token(1), 1.0)
            .with_message("x".repeat(super::MAX_EARLY_MESSAGE_BYTES + 1)),
    );
    assert!(routes.lock().early.is_empty());
}
