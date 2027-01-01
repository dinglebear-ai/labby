use rmcp::model::CallToolResponse;
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// A server whose search never answers.
struct Hung(Arc<AtomicUsize>);

impl ServerHandler for Hung {
    async fn call_tool(
        &self,
        _: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.0.fetch_add(1, Ordering::SeqCst);
        std::future::pending().await
    }
}

#[tokio::test]
async fn a_hung_server_is_asked_by_few_searches_and_then_left_out() {
    let asked = Arc::new(AtomicUsize::new(0));
    let pool = UpstreamPool::new();
    pool.install_tool_server_for_tests("hung", Hung(Arc::clone(&asked)))
        .await;
    let search = || {
        pool.search_mentions(
            "hung",
            CallToolRequestParams::new("search"),
            Duration::from_millis(200),
        )
    };
    let typed = futures::future::join_all((0..6).map(|_| search())).await;
    assert!(typed.iter().all(Option::is_none));
    assert_eq!(asked.load(Ordering::SeqCst), SEARCHES_PER_SERVER);

    let started = Instant::now();
    assert!(search().await.is_none());
    assert!(started.elapsed() < Duration::from_millis(100));
    assert_eq!(asked.load(Ordering::SeqCst), SEARCHES_PER_SERVER);
}

#[test]
fn typing_contacts_unreached_servers_once_in_a_while_per_route() {
    let pool = UpstreamPool::new();
    let route = |name: &str| BTreeSet::from([name.to_owned()]);
    assert!(pool.mention_warm_up_due(&route("a")));
    assert!(!pool.mention_warm_up_due(&route("a")));
    assert!(pool.mention_warm_up_due(&route("b")));
}
