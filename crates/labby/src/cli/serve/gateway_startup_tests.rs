use super::*;

fn local_config() -> LabConfig {
    LabConfig {
        gateway_import_mode: crate::config::GatewayImportMode::Off,
        ..LabConfig::default()
    }
}

#[test]
fn candidate_gateway_requires_locally_preparable_standalone_http() {
    let config = local_config();
    let check = |config: &LabConfig, transport, suppressed, integrated, aggregate| {
        require_local_gateway_startup(config, transport, suppressed, integrated, aggregate)
    };
    assert!(check(&config, Transport::Http, false, false, false).is_ok());
    assert!(check(&config, Transport::Stdio, false, false, false).is_err());
    assert!(check(&config, Transport::UnixSocket, false, false, false).is_err());
    assert!(check(&config, Transport::Http, true, false, false).is_err());
    assert!(check(&config, Transport::Http, false, true, false).is_err());
    assert!(check(&config, Transport::Http, false, false, true).is_err());

    for mode in [
        crate::config::GatewayImportMode::Pending,
        crate::config::GatewayImportMode::Auto,
    ] {
        let mut config = local_config();
        config.gateway_import_mode = mode;
        assert!(check(&config, Transport::Http, false, false, false).is_err());
    }

    let mut config = local_config();
    // Configured upstreams are preserved for lazy local publication.
    let upstreams: LabConfig = toml::from_str(
        "[[upstream]]\nname = 'fixture'\nenabled = false\nurl = 'http://127.0.0.1:9/mcp'\n",
    )
    .unwrap();
    config.upstream = upstreams.upstream;
    assert!(check(&config, Transport::Http, false, false, false).is_ok());
    assert!(!config.upstream.is_empty());

    let mut config = local_config();
    config.openapi.specs.push(Default::default());
    assert!(check(&config, Transport::Http, false, false, false).is_err());
}

#[tokio::test]
async fn candidate_gateway_can_publish_a_real_empty_pool_and_validated_config() {
    let config = local_config();
    require_local_gateway_startup(&config, Transport::Http, false, false, false).unwrap();
    let root = tempfile::tempdir().unwrap();
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(crate::dispatch::upstream::pool::UpstreamPool::new());
    pool.seed_lazy_upstreams(&config.upstream).await;
    runtime.swap(Some(pool.clone())).await;
    let manager = crate::dispatch::gateway::config_store::test_gateway_manager(
        root.path().join("gateway.toml"),
        runtime,
    );
    manager
        .try_seed_config(config.to_gateway_config())
        .await
        .unwrap();
    let published = manager.current_pool().await.expect("real published pool");
    assert!(Arc::ptr_eq(&pool, &published));
    assert_eq!(published.upstream_count().await, 0);
    assert!(manager.current_config().await.upstream.is_empty());
}

#[tokio::test]
async fn initial_configured_pool_obeys_its_upstream_source_on_real_local_calls() {
    use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct Owner {
        open: AtomicBool,
        active: Arc<AtomicUsize>,
    }
    struct Lease(Arc<AtomicUsize>);
    impl RuntimeDrainLease for Lease {}
    impl Drop for Lease {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    impl RuntimeDrainSource for Owner {
        fn enter(&self) -> Option<Arc<dyn RuntimeDrainLease>> {
            if !self.open.load(Ordering::SeqCst) {
                return None;
            }
            self.active.fetch_add(1, Ordering::SeqCst);
            Some(Arc::new(Lease(self.active.clone())))
        }
        fn mark_accounted(&self) -> bool {
            panic!("initial-pool wiring must not certify settlement")
        }
        fn mark_unknown(&self) {}
    }

    let owner = Arc::new(Owner::default());
    owner.open.store(true, Ordering::SeqCst);
    let upstream = wiremock::MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counted_calls = calls.clone();
    let observed_owner = owner.clone();
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let result = match body["method"].as_str().unwrap_or_default() {
                "server/discover" => json!({"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"},"ttlMs":0,"cacheScope":"private"}),
                "initialize" => json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}),
                "notifications/initialized" => return wiremock::ResponseTemplate::new(202),
                "tools/list" => json!({"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}),
                "tools/call" => {
                    assert!(observed_owner.active.load(Ordering::SeqCst) > 0);
                    counted_calls.fetch_add(1, Ordering::SeqCst);
                    json!({"content":[{"type":"text","text":"ok"}],"isError":false})
                }
                _ => return wiremock::ResponseTemplate::new(500),
            };
            wiremock::ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":body["id"],"result":result}))
        }).mount(&upstream).await;
    let config: LabConfig = toml::from_str(&format!(
        "[[upstream]]\nname = 'fixture'\nurl = '{}/mcp'\n",
        upstream.uri()
    ))
    .unwrap();
    let pool = initial_gateway_pool(&config, owner.clone());
    pool.seed_lazy_upstreams(&config.upstream).await;
    pool.ensure_tools_for_upstream(&config.upstream[0], None, None)
        .await
        .unwrap();
    let params = || rmcp::model::CallToolRequestParams::new("echo");
    assert!(pool.call_tool("fixture", params()).await.unwrap().is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(owner.active.load(Ordering::SeqCst), 0);
    owner.open.store(false, Ordering::SeqCst);
    assert!(pool.call_tool("fixture", params()).await.unwrap().is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    pool.drain_for_exit().await;
}
