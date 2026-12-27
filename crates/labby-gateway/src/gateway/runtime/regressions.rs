use super::*;

#[tokio::test]
async fn non_utf8_runtime_state_is_quarantined_and_the_next_load_recovers() {
    let not_text: &[u8] = &[0xff, 0xfe, 0x00, 0x9c, 0x80];
    // Damage inside an otherwise well-formed document.
    let damaged_string: &[u8] = b"{\"entries\":[{\"upstream\":\"\xff\xfe\",\"pid\":1}]}";
    let utf16 = "\u{feff}{\"entries\":[]}"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    for content in [
        not_text,
        damaged_string,
        &utf16,
        b"",
        &[0; 4096],
        b"{\"entries\":[",
        b"{\"entries\":{}}",
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        );
        let state_path = manager.runtime_state_path();
        std::fs::write(&state_path, content).expect("write corrupt state");

        let error = manager
            .load_runtime_state()
            .await
            .expect_err("corrupt state must be visible");
        assert!(
            error.user_message().contains("was quarantined at"),
            "{}",
            error.user_message()
        );
        assert!(!state_path.exists(), "corrupt source must be moved aside");
        let copies = std::fs::read_dir(dir.path())
            .expect("read state dir")
            .map(|entry| entry.expect("dir entry").path())
            .collect::<Vec<_>>();
        assert_eq!(copies.len(), 1, "{copies:?}");
        assert_eq!(
            std::fs::read(&copies[0]).expect("read forensic copy"),
            content,
            "forensic copy must keep the original bytes"
        );

        assert_eq!(
            manager
                .load_runtime_state()
                .await
                .expect("next load starts from an empty state"),
            PersistedGatewayRuntimeState::default()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_loads_of_corrupt_runtime_state_quarantine_it_once() {
    for _ in 0..50 {
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        );
        std::fs::write(manager.runtime_state_path(), b"\xff").expect("write corrupt state");

        let start = Arc::new(tokio::sync::Barrier::new(8));
        let loads = (0..8).map(|_| {
            let (manager, start) = (manager.clone(), start.clone());
            tokio::spawn(async move {
                start.wait().await;
                manager.load_runtime_state().await
            })
        });
        let mut reported = 0;
        for load in futures::future::join_all(loads).await {
            match load.expect("load task") {
                Ok(state) => assert_eq!(state, PersistedGatewayRuntimeState::default()),
                Err(error) => {
                    let message = error.user_message();
                    assert!(message.contains("was quarantined at"), "{message}");
                    reported += 1;
                }
            }
        }
        assert_eq!(reported, 1, "exactly one load moves and reports the file");
    }
}
