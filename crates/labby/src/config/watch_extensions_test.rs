use super::{WatchState, run};
use labby_runtime::mcp_extensions::{
    McpExtension, McpExtensionsPreferences, SWITCHES_TEST_LOCK, enabled, install, labels, restore,
};
use std::sync::Arc;

/// Keeps the switches to one test, and puts them back.
struct Alone {
    before: Option<labby_runtime::mcp_extensions::PreviousSwitches>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Alone {
    fn new() -> Self {
        let lock = SWITCHES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self {
            before: Some(install(&McpExtensionsPreferences::default())),
            _lock: lock,
        }
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        restore(self.before.take().unwrap());
    }
}

/// Labels on one of Labby's own tools, as it lists them now.
fn listed_with_labels() -> bool {
    let tool = crate::mcp::permanent_tools::PermanentToolRegistry::new().gateway_status_tool();
    tool.meta.is_some_and(|meta| {
        meta.0
            .contains_key(labby_gateway::labels::PRIMITIVE_ANNOTATIONS_KEY)
    })
}

#[tokio::test]
async fn a_saved_switch_turns_an_extension_on_and_off_in_a_running_labby() {
    let _alone = Alone::new();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let env = dir.path().join(".env");
    std::fs::write(&config, "").unwrap();
    std::fs::write(&env, "").unwrap();
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            config.clone(),
            crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
        ),
    );
    let save = |text: &'static str| {
        let (manager, config, env) = (Arc::clone(&manager), config.clone(), env.clone());
        async move {
            let state = WatchState::new(&config, &env);
            std::fs::write(&config, text).unwrap();
            // The watcher handles this one wake-up and stops.
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            tx.try_send(()).unwrap();
            drop(tx);
            run(manager, config, env, rx, state).await;
        }
    };
    assert!(!listed_with_labels());

    save("[mcp.extensions.labels]\nenabled = true\nirreversible = [\"mail::send\"]\n").await;
    assert!(listed_with_labels());
    assert_eq!(labels().unwrap().irreversible, ["mail::send"]);

    // One that names no server does not apply, and the last good one stays.
    save("[mcp.extensions.labels]\nenabled = true\nirreversible = [\"send\"]\n").await;
    assert_eq!(labels().unwrap().irreversible, ["mail::send"]);

    save("[mcp.extensions.labels]\nenabled = false\n").await;
    assert!(!listed_with_labels());
    assert!(!enabled(McpExtension::Labels));
}
