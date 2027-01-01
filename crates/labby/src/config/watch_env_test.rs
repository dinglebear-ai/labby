use super::{WatchState, run};
use crate::test_support::{SharedBuf, captured_logs, rebuild_tracing_interest_cache};
use std::sync::Arc;

/// What a daemon that started with the `.env` text `before` logs once `after`
/// is saved.
async fn log_of_save(before: &str, after: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let env = dir.path().join(".env");
    std::fs::write(&config, "").unwrap();
    std::fs::write(&env, before).unwrap();
    let state = WatchState::new(&config, &env);
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            config.clone(),
            crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
        ),
    );
    std::fs::write(&env, after).unwrap();

    let log = SharedBuf::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(log.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    rebuild_tracing_interest_cache();
    // The watcher handles this one wake-up and stops, as no other can come.
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    tx.try_send(()).unwrap();
    drop(tx);
    run(manager, config, env, rx, state).await;
    captured_logs(&log)
}

#[tokio::test]
async fn a_saved_setting_that_needs_a_restart_is_named_without_its_value() {
    let log = log_of_save(
        "LABBY_MCP_HTTP_TOKEN=first-value\nLABBY_AUTH_MODE=bearer\nLABBY_GW_DOCS_TOKEN=a\n",
        "LABBY_MCP_HTTP_TOKEN=second-value\nLABBY_AUTH_MODE=bearer\nLABBY_GW_DOCS_TOKEN=b\n",
    )
    .await;
    let warning = log
        .lines()
        .find(|line| line.contains("WARN") && line.contains("restart"))
        .unwrap_or_else(|| panic!("no warning in:\n{log}"));
    assert!(warning.contains("LABBY_MCP_HTTP_TOKEN"), "{warning}");
    // Unchanged, and applied by the reload.
    assert!(!warning.contains("LABBY_AUTH_MODE"), "{warning}");
    assert!(!warning.contains("LABBY_GW_DOCS_TOKEN"), "{warning}");
    assert!(!log.contains("-value"), "{log}");
}

#[tokio::test]
async fn a_saved_server_credential_needs_no_restart() {
    let log = log_of_save("LABBY_GW_DOCS_TOKEN=a\n", "LABBY_GW_DOCS_TOKEN=b\n").await;
    assert!(!log.contains("restart"), "{log}");
}

/// Connected clients hold the list they fetched, so an extension's tools would
/// stay with them, or never appear, until they happened to ask again.
#[tokio::test]
async fn a_saved_extension_switch_tells_clients_to_list_again() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let env = dir.path().join(".env");
    std::fs::write(&config, "").unwrap();
    std::fs::write(&env, "").unwrap();
    let mut manager = crate::dispatch::gateway::config_store::test_gateway_manager(
        config.clone(),
        crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
    );
    let (notify, mut changes) = tokio::sync::mpsc::unbounded_channel();
    manager.set_notifier(crate::dispatch::gateway::types::CatalogChangeNotifier::new(
        notify,
    ));
    let manager = Arc::new(manager);
    let before = labby_runtime::mcp_extensions::switches();
    let state = WatchState::new(&config, &env);
    std::fs::write(&config, "[mcp.extensions.dpop]\nenabled = true\n").unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    tx.try_send(()).unwrap();
    drop(tx);
    run(manager, config, env, rx, state).await;
    labby_runtime::mcp_extensions::restore(before);

    let mut told = Vec::new();
    while let Ok(change) = changes.try_recv() {
        told.push(change);
    }
    let change = told
        .iter()
        .find(|change| change.source == labby_runtime::catalog_notify::SOURCE_MCP_EXTENSIONS_SET)
        .expect("a catalog change for the switch");
    assert!(change.diff.tools_changed && change.diff.resources_changed);
}
