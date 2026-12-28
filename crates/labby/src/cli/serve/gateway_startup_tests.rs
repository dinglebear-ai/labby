use super::*;

fn local_config() -> LabConfig {
    LabConfig {
        gateway_import_mode: crate::config::GatewayImportMode::Off,
        ..LabConfig::default()
    }
}

#[test]
fn candidate_gateway_requires_unconfigured_standalone_http() {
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
    // Even a disabled configured upstream is outside this initial boundary.
    let upstreams: LabConfig = toml::from_str(
        "[[upstream]]\nname = 'fixture'\nenabled = false\nurl = 'http://127.0.0.1:9/mcp'\n",
    )
    .unwrap();
    config.upstream = upstreams.upstream;
    assert!(check(&config, Transport::Http, false, false, false).is_err());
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
