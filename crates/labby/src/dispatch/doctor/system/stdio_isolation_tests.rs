//! What doctor says about the files that local-command servers can read.
use super::{Severity, stdio_isolation_finding};
use crate::config::UpstreamConfig;
use serde_json::json;

fn upstreams() -> Vec<UpstreamConfig> {
    serde_json::from_value(json!([
        { "name": "notes", "command": "notes-mcp" },
        { "name": "parked", "command": "parked-mcp", "enabled": false },
        { "name": "remote", "url": "https://remote.example.test/mcp" },
    ]))
    .unwrap()
}

#[test]
fn a_local_server_without_file_isolation_is_a_warning_that_names_it() {
    let finding = stdio_isolation_finding(&upstreams(), false).unwrap();
    assert_eq!(finding.check, "stdio:file-isolation");
    assert!(matches!(finding.severity, Severity::Warn), "{finding:?}");
    assert!(finding.message.contains("notes"), "{finding:?}");
    for other in ["parked", "remote"] {
        assert!(!finding.message.contains(other), "{finding:?}");
    }
}

#[test]
fn a_local_server_with_file_isolation_is_ok() {
    let finding = stdio_isolation_finding(&upstreams(), true).unwrap();
    assert!(matches!(finding.severity, Severity::Ok), "{finding:?}");
}

#[test]
fn nothing_is_said_without_an_enabled_local_server() {
    let mut upstreams = upstreams();
    upstreams.remove(0);
    assert!(stdio_isolation_finding(&upstreams, false).is_none());
}
