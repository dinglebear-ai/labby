use std::sync::{Arc, RwLock};

use labby_gateway::gateway::config_store::GatewayConfigStore as _;

use super::LabConfigStore;
use crate::config::LabConfig;

#[test]
fn a_change_over_another_config_version_is_refused_by_its_number() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let saved = "config_version = 2\n[mcp]\nport = 9876\n";
    std::fs::write(&path, saved).unwrap();
    let live = LabConfig::default();
    let gateway = live.to_gateway_config();
    let store = LabConfigStore::new(Arc::new(RwLock::new(live)), path.clone());

    let error = store.persist(&gateway).unwrap_err();
    assert_eq!(error.kind(), "invalid_configuration");
    let message = error.user_message().to_string();
    assert!(
        message.contains("config_version 2 is unsupported"),
        "{message}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
}
