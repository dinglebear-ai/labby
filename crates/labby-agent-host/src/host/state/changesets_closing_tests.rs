use super::*;
use crate::host::Limits;
use crate::host::window::{Outbound, Windows};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::mpsc;

const URI: &str = "ahp-changeset:/fixture";

#[tokio::test]
async fn closing_a_changeset_tells_ordinary_and_windowed_subscribers() {
    for windowed in [false, true] {
        let mut core = Core::new(Limits::default(), vec![]);
        core.seed_changeset_for_test(URI, new_state());
        let (tx, rx) = mpsc::channel(8);
        let windows = Arc::new(Windows::default());
        let conn = core.add_conn(
            OwnerId::new("fixture"),
            tx,
            Arc::clone(&windows),
            Arc::new(OnceLock::new()),
        );
        let mut outbound = Outbound::new(rx, windows);
        let params = if windowed {
            json!({"channel": URI, "flowControl": {"receive": {"windowBytes": 4096, "maxFrameBytes": 4096}}})
        } else {
            json!({"channel": URI})
        };
        let params = serde_json::from_value(params).unwrap();
        core.subscribe_as(conn, &params, None).unwrap();
        core.open_windows(conn);
        if windowed {
            // A normal change not yet delivered is obsolete on close.
            core.send_on(conn, URI, notification("action", json!({
                "channel": URI, "action": {"type": "changeset/statusChanged", "status": "ready"},
                "serverSeq": 1
            })), None);
        }
        core.close_changesets_of("");
        if windowed {
            let snapshot = tokio::time::timeout(Duration::from_millis(500), outbound.recv())
                .await
                .expect("the promised initial snapshot should go first")
                .expect("connection still open");
            let snapshot: Value = serde_json::from_str(&snapshot).unwrap();
            assert_eq!(snapshot["method"], "channel/snapshot");
            assert_eq!(snapshot["params"]["channel"], URI);
        }
        let text = tokio::time::timeout(Duration::from_millis(500), outbound.recv())
            .await
            .expect("the closing changeset should send a terminal clear")
            .expect("connection still open");
        let message: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(message["params"]["channel"], URI);
        assert_eq!(message["params"]["action"]["type"], "changeset/cleared");
        assert!(core.subscribe(conn, URI, None).is_none());
    }
}

#[tokio::test]
async fn unsubscribing_after_normal_close_drops_the_waiting_notice() {
    let mut core = Core::new(Limits::default(), vec![]);
    core.seed_changeset_for_test(URI, new_state());
    let (tx, rx) = mpsc::channel(8);
    let windows = Arc::new(Windows::default());
    let conn = core.add_conn(
        OwnerId::new("fixture"),
        tx,
        Arc::clone(&windows),
        Arc::new(OnceLock::new()),
    );
    let mut outbound = Outbound::new(rx, Arc::clone(&windows));
    let params = serde_json::from_value(json!({
        "channel": URI, "flowControl": {"receive": {"windowBytes": 1, "maxFrameBytes": 4096}}
    }))
    .unwrap();
    core.subscribe_as(conn, &params, None).unwrap();
    core.open_windows(conn);
    let snapshot = tokio::time::timeout(Duration::from_millis(500), outbound.recv())
        .await
        .unwrap()
        .unwrap();
    core.close_changesets_of("");
    assert!(windows.waiting() > 0);
    core.unsubscribe(conn, URI);
    assert_eq!(windows.waiting(), 0);
    assert!(windows.credit(URI, crate::host::window::size(&snapshot)));
    assert!(
        tokio::time::timeout(Duration::from_millis(20), outbound.recv())
            .await
            .is_err()
    );
}
