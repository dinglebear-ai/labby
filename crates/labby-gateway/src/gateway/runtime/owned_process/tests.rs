use super::*;

#[test]
fn process_identity_handles_parentheses_in_command() {
    assert_eq!(
        parse_process_identity(
            "12 (worker (old)) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 12345 20"
        ),
        Some(ProcessIdentity {
            parent: 1,
            group: 2,
            start_ticks: 12345
        })
    );
    assert_eq!(
        parse_process_identity(
            "12 (worker) Z 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 12345 20"
        ),
        None,
        "a zombie is no longer running"
    );
    assert_eq!(parse_process_identity("incomplete"), None);
    assert_eq!(parse_process_identity("1 (x) S 1 2"), None);
}

#[cfg(target_os = "linux")]
#[test]
fn persisted_runtime_rejects_pid_reuse_by_process_start_identity() {
    let pid = std::process::id();
    let identity = process_identity(pid).expect("test process identity");
    let base = PersistedGatewayRuntimeEntry {
        upstream: "fixture".to_string(),
        pid,
        pgid: Some(identity.group),
        started_at_epoch_secs: None,
        process_start_ticks: Some(identity.start_ticks),
        observed_at_epoch_secs: 0,
        gateway_pid: None,
        boot_id: None,
        origin: None,
        owner: None,
        transport: Some("stdio".to_string()),
        target: None,
    };

    assert!(persisted_runtime_process_still_matches(&base));

    let reused = PersistedGatewayRuntimeEntry {
        process_start_ticks: Some(identity.start_ticks.saturating_add(1)),
        ..base.clone()
    };
    assert!(
        !persisted_runtime_process_still_matches(&reused),
        "a recycled PID must not inherit an older runtime's ownership"
    );

    let legacy = PersistedGatewayRuntimeEntry {
        process_start_ticks: None,
        ..base
    };
    assert!(
        persisted_runtime_process_still_matches(&legacy),
        "legacy runtime journals remain backward compatible until rewritten"
    );
    assert_eq!(
        OwnedProcess::reapable(&legacy),
        None,
        "a journal row without a full identity is observed, never signalled"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn only_a_child_of_this_gateway_gets_a_recorded_identity() {
    let mut entry: PersistedGatewayRuntimeEntry =
        serde_json::from_value(serde_json::json!({"upstream": "fixture", "pid": 1}))
            .expect("minimal journal row");
    entry.process_start_ticks = Some(7);
    entry.gateway_pid = Some(7);
    entry.boot_id = Some("another boot".to_string());
    record_process_identity(&mut entry);
    assert_eq!(
        (entry.process_start_ticks, entry.gateway_pid, entry.boot_id),
        (None, None, None)
    );
}
