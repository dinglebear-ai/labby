use super::*;
use crate::upstream::pool::testsupport::*;

#[tokio::test]
async fn recent_closed_credential_peer_reports_failure_but_expiry_is_neutral() {
    use crate::gateway::view_models::CapabilityObservationState as State;
    let pool = static_catalog_pool("alpha").await;
    let config = UpstreamConfig {
        name: "alpha".into(),
        ..test_upstream_config()
    };
    pool.register_upstream_config_for_tests(&config);
    close_global_transport_for_tests(&pool, "alpha").await;
    move_connection_to_subject_cache_with_tools(&pool, "alpha", "alice", vec![test_tool("search")])
        .await;
    pool.subject_connections
        .write()
        .await
        .get_mut(&("alpha".into(), "alice".into()))
        .unwrap()
        ._connection
        .runtime
        .server_name = Some("labby".into());
    let closed = pool.cached_subject_summary(&config, Some("alice")).await;
    assert!(!closed.connected);
    assert_eq!(closed.server_name.as_deref(), Some("labby"));
    assert_eq!(
        closed.last_error.as_deref(),
        Some("Upstream transport closed unexpectedly")
    );
    assert_eq!(closed.observation().tools.state, State::Failed);
    assert_eq!(closed.summary.discovered_tool_count, 1);
    assert_eq!(closed.summary.exposed_tool_count, 0);
    assert!(
        pool.cached_subject_summary(&config, Some("bob"))
            .await
            .last_error
            .is_none()
    );

    pool.subject_connections
        .write()
        .await
        .get_mut(&("alpha".into(), "alice".into()))
        .unwrap()
        .last_used = Instant::now()
        .checked_sub(SUBJECT_CONN_IDLE_TTL)
        .expect("test TTL fits clock");
    let expired_closed = pool.cached_subject_summary(&config, Some("alice")).await;
    assert!(expired_closed.last_error.is_none());
    assert_eq!(expired_closed.observation().tools.state, State::Stale);

    let open_pool = static_catalog_pool("alpha").await;
    open_pool.register_upstream_config_for_tests(&config);
    move_connection_to_subject_cache_with_tools(&open_pool, "alpha", "alice", vec![]).await;
    open_pool
        .subject_connections
        .write()
        .await
        .get_mut(&("alpha".into(), "alice".into()))
        .unwrap()
        .last_used = Instant::now()
        .checked_sub(SUBJECT_CONN_IDLE_TTL)
        .expect("test TTL fits clock");
    let expired_open = open_pool
        .cached_subject_summary(&config, Some("alice"))
        .await;
    assert!(!expired_open.connected);
    assert!(expired_open.last_error.is_none());
    assert_eq!(expired_open.observation().tools.state, State::Stale);
}

#[tokio::test]
async fn optional_observation_preserves_failure_empty_and_age() {
    use crate::gateway::view_models::CapabilityObservationState as State;
    let pool = static_catalog_pool("alpha").await;
    let config = UpstreamConfig {
        name: "alpha".into(),
        proxy_resources: true,
        proxy_prompts: true,
        ..test_upstream_config()
    };
    pool.register_upstream_config_for_tests(&config);
    move_connection_to_subject_cache_with_tools(&pool, "alpha", "alice", vec![]).await;
    let peer = pool
        .subject_connections
        .read()
        .await
        .get(&("alpha".into(), "alice".into()))
        .unwrap()
        .peer
        .clone();
    let known = pool
        .cached_subject_summary(&config, Some("alice"))
        .await
        .observation();
    assert_eq!(known.tools.state, State::Known);
    assert_eq!(known.tools.discovered, Some(0));
    pool.record_subject_optional_failure("alpha", "alice", &peer, true, "resources/list timeout")
        .await;
    let failed = pool
        .cached_subject_summary(&config, Some("alice"))
        .await
        .observation();
    assert_eq!(failed.resources.state, State::Failed);
    assert!(failed.resources.error.is_some());
    assert_eq!(failed.tools.state, State::Known);
    pool.record_subject_optional_catalog("alpha", "alice", &peer, Some((0, vec![])), Some(vec![]))
        .await;
    let empty = pool
        .cached_subject_summary(&config, Some("alice"))
        .await
        .observation();
    assert_eq!(empty.resources.state, State::Known);
    assert_eq!(empty.resources.discovered, Some(0));
    assert_eq!(empty.resources.error, None);
    pool.age_subject_resource_catalog_for_tests("alpha", "alice", RESOURCE_SNAPSHOT_MAX_AGE)
        .await;
    assert_eq!(
        pool.cached_subject_summary(&config, Some("alice"))
            .await
            .observation()
            .resources
            .state,
        State::Stale
    );
    pool.subject_connections
        .write()
        .await
        .get_mut(&("alpha".into(), "alice".into()))
        .unwrap()
        .last_used = Instant::now()
        .checked_sub(SUBJECT_CONN_IDLE_TTL)
        .expect("test TTL fits the monotonic clock");
    assert_eq!(
        pool.cached_subject_summary(&config, Some("alice"))
            .await
            .observation()
            .tools
            .state,
        State::Stale
    );
    let mut replacement = config.clone();
    replacement.url = Some("http://replacement.invalid".into());
    pool.register_upstream_config_for_tests(&replacement);
    assert_eq!(
        pool.cached_subject_summary(&config, Some("alice"))
            .await
            .observation()
            .tools
            .state,
        State::Unknown
    );
    pool.invalidate_subject_resource_catalogs("alpha").await;
    pool.record_subject_optional_catalog("alpha", "alice", &peer, Some((0, vec![])), None)
        .await;
    let cache = pool.subject_connections.read().await;
    assert!(
        cache[&("alpha".into(), "alice".into())]
            .optional_catalogs
            .resources
            .is_none(),
        "a reply admitted before list_changed must not restore the retired resource catalog"
    );
}

#[tokio::test]
async fn observation_distinguishes_unknown_empty_and_private_catalogs() {
    let pool = static_catalog_pool("alpha").await;
    let config = UpstreamConfig {
        name: "alpha".into(),
        proxy_resources: true,
        proxy_prompts: true,
        ..test_upstream_config()
    };
    pool.register_upstream_config_for_tests(&config);
    let missing = pool
        .cached_subject_summary(&config, Some("alice"))
        .await
        .observation();
    assert_eq!(
        serde_json::to_value(&missing).unwrap()["tools"]["state"],
        "unknown"
    );
    assert_eq!(missing.tools.discovered, None);
    move_connection_to_subject_cache_with_tools(
        &pool,
        "alpha",
        "alice",
        (0..91).map(|i| test_tool(&format!("tool_{i}"))).collect(),
    )
    .await;
    let observed = pool
        .cached_subject_summary(&config, Some("alice"))
        .await
        .observation();
    assert_eq!(observed.tools.discovered, Some(91));
    assert_eq!(observed.tools.exposed, Some(91));
    assert_eq!(observed.skills.discovered, Some(0));
    assert_eq!(
        pool.cached_subject_summary(&config, Some("bob"))
            .await
            .observation()
            .tools
            .discovered,
        None
    );
    assert_eq!(
        pool.cached_subject_tool_inventory(&config, Some("alice"))
            .await
            .len(),
        91
    );
    assert_eq!(
        pool.cached_subject_tool_inventory(&config, Some("bob"))
            .await,
        Vec::<crate::upstream::types::UpstreamToolExposureRow>::new()
    );
}

#[tokio::test]
async fn summaries_keep_subject_catalogs_isolated_and_empty_known() {
    let pool = static_catalog_pool("alpha").await;
    move_connection_to_subject_cache_with_tools(&pool, "alpha", "alice", vec![test_tool("search")])
        .await;
    let other = static_catalog_pool("alpha").await;
    let connection = other.connections.write().await.remove("alpha").unwrap();
    pool.connections
        .write()
        .await
        .insert("alpha".into(), connection);
    move_connection_to_subject_cache_with_tools(&pool, "alpha", "bob", vec![]).await;
    let config = UpstreamConfig {
        name: "alpha".into(),
        proxy_resources: true,
        proxy_prompts: true,
        ..test_upstream_config()
    };
    pool.register_upstream_config_for_tests(&config);
    let alice = pool.cached_subject_summary(&config, Some("alice")).await;
    let bob = pool.cached_subject_summary(&config, Some("bob")).await;
    assert!(alice.connected && bob.connected);
    assert_eq!(alice.summary.discovered_tool_count, 1);
    assert_eq!(bob.summary.discovered_tool_count, 0);
    assert!(bob.tools_known);
    assert!(!bob.resources_known);
    let bob_peer = pool
        .subject_connections
        .read()
        .await
        .get(&("alpha".into(), "bob".into()))
        .unwrap()
        .peer
        .clone();
    pool.record_subject_optional_catalog(
        "alpha",
        "bob",
        &bob_peer,
        Some((0, vec![])),
        Some(vec![]),
    )
    .await;
    let bob = pool.cached_subject_summary(&config, Some("bob")).await;
    assert!(bob.resources_known && bob.prompts_known);
    assert!(
        !pool
            .cached_subject_summary(&config, Some("alice"))
            .await
            .resources_known
    );
    let missing = pool.cached_subject_summary(&config, Some("unknown")).await;
    assert!(!missing.connected && !missing.tools_known);
    assert_eq!(missing.summary.discovered_tool_count, 0);
    let absent = pool.cached_subject_summary(&config, None).await;
    assert!(!absent.connected && !absent.tools_known);
}

#[tokio::test]
async fn credential_initialization_without_skills_is_known_empty() {
    use crate::gateway::view_models::CapabilityObservationState as State;
    let pool = static_catalog_pool("alpha").await;
    let config = UpstreamConfig {
        name: "alpha".into(),
        ..test_upstream_config()
    };
    pool.register_upstream_config_for_tests(&config);
    move_connection_to_subject_cache_with_tools(&pool, "alpha", "alice", vec![]).await;
    let observed = pool
        .cached_subject_summary(&config, Some("alice"))
        .await
        .observation();
    assert_eq!(observed.skills.state, State::Known);
    assert_eq!(observed.skills.discovered, Some(0));
    assert_eq!(observed.skills.exposed, Some(0));
}

#[tokio::test]
async fn advertised_credential_skills_remain_unknown_before_listing() {
    struct AdvertisedSkills;
    impl rmcp::ServerHandler for AdvertisedSkills {
        fn get_info(&self) -> rmcp::model::ServerConfig {
            let mut capabilities = rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build();
            let mut extensions = rmcp::model::ExtensionCapabilities::new();
            extensions.insert(
                labby_runtime::skills::wire::SKILLS_EXTENSION_KEY.into(),
                serde_json::Map::new(),
            );
            capabilities.extensions = Some(extensions);
            rmcp::model::ServerConfig::new(capabilities)
        }
    }
    let pool = catalog_pool_with_server("alpha", AdvertisedSkills).await;
    let config = UpstreamConfig {
        name: "alpha".into(),
        ..test_upstream_config()
    };
    pool.register_upstream_config_for_tests(&config);
    move_connection_to_subject_cache_with_tools(&pool, "alpha", "alice", vec![]).await;
    let observed = pool
        .cached_subject_summary(&config, Some("alice"))
        .await
        .observation();
    assert_eq!(
        observed.skills.state,
        crate::gateway::view_models::CapabilityObservationState::Unknown
    );
    assert_eq!(observed.skills.discovered, None);
    assert_eq!(observed.skills.exposed, None);
}
