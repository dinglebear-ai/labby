use super::*;

/// Complete one admitted call with a page-tool failure and return its error.
async fn fail_call(kind: &str, message: &str) -> (BrowserError, Vec<(String, Option<String>)>) {
    let bridge = BrowserBridge::memory().await.unwrap();
    let mut connection = pair_and_authenticate(&bridge).await;
    let browser_id = connection.browser_id.clone();
    let generation = connection.connection_id.clone();
    enable_tool(&bridge, &browser_id, &generation, 7, 3, "search").await;
    let digest = current_digest(&bridge).await;
    let caller = bridge.clone();
    let call = tokio::spawn(async move {
        caller
            .call(
                &browser_id,
                7,
                "doc".into(),
                3,
                digest,
                "search".into(),
                Value::Null,
                Some(Duration::from_secs(2)),
            )
            .await
    });
    let BrowserMessage::ToolCall { call_id, .. } =
        connection.receiver.recv().await.unwrap().0.message
    else {
        unreachable!()
    };
    assert!(
        bridge
            .complete(
                &connection.browser_id,
                &generation,
                BrowserMessage::ToolError {
                    call_id,
                    kind: kind.into(),
                    message: message.into(),
                },
            )
            .unwrap()
    );
    let error = call.await.unwrap().unwrap_err();
    let audits = bridge
        .store()
        .audit_outcomes_for_tool_for_test("search")
        .await
        .unwrap();
    (error, audits)
}

#[tokio::test]
async fn page_tool_failures_keep_their_kind_in_the_reply_and_audit() {
    for (reported, expected) in [
        ("tool_failed", "tool_failed"),
        ("permission_denied", "permission_denied"),
        ("stale_document", "stale_document"),
        ("stale_catalog", "stale_catalog"),
        ("webmcp_unavailable", "webmcp_unavailable"),
        ("tool_not_found", "tool_not_found"),
        ("result_too_large", "result_too_large"),
        (
            "browser_call_capacity_exhausted",
            "browser_call_capacity_exhausted",
        ),
        ("renderer_crashed", "renderer_crashed"),
        ("worker_crashed", "worker_crashed"),
        ("AbortError", "cancelled"),
    ] {
        let (error, audits) = fail_call(reported, "peer text").await;
        assert_eq!(error.kind(), expected, "{reported}");
        assert_eq!(
            audits,
            [("failed".to_string(), Some(expected.to_string()))],
            "{reported}"
        );
    }
}

#[tokio::test]
async fn unrecognized_page_tool_failures_use_one_kind_and_bounded_text() {
    let long = "k".repeat(200_000);
    for reported in [
        "",
        "tool_failed ",
        "TOOL_FAILED",
        "auth_failed",
        "internal_error",
        "invalid_request",
        "line\nbreak",
        long.as_str(),
    ] {
        let (error, audits) = fail_call(reported, &"marker ".repeat(50_000)).await;
        assert_eq!(error.kind(), "tool_failed");
        let text = error.to_string();
        assert!(text.len() < 256, "message length {}", text.len());
        assert!(!text.contains("marker"));
        assert_eq!(
            audits,
            [("failed".to_string(), Some("tool_failed".to_string()))]
        );
    }
}

/// Observe and enable one document, returning its session.
async fn enable_document(
    bridge: &BrowserBridge,
    connection: &BrowserConnection,
    tab_id: i64,
    document_id: &str,
) -> crate::store::DocumentSession {
    let observation = CatalogObservation {
        tab_id,
        document_id: document_id.into(),
        origin: "https://example.com".into(),
        sanitized_path: "/".into(),
        page_title: "Example".into(),
        catalog_revision: 1,
        catalog_fingerprint: "fingerprint".into(),
        tools: vec![crate::protocol::ToolDescriptor {
            name: "slow".into(),
            title: String::new(),
            description: String::new(),
            input_schema: serde_json::json!({"type":"object"}),
            annotations: Value::Null,
            origin: String::new(),
        }],
    };
    bridge
        .observe(
            &connection.browser_id,
            &connection.connection_id,
            &observation,
        )
        .await
        .unwrap();
    let summary = bridge
        .store()
        .sessions(None, None)
        .await
        .unwrap()
        .sessions
        .into_iter()
        .find(|session| session.tab_id == tab_id && session.document_id == document_id)
        .unwrap();
    let session = bridge.store().session(&summary.id).await.unwrap();
    bridge
        .set_session_enabled(&session.id, true, &session.catalog_digest)
        .await
        .unwrap()
}

fn spawn_call(
    bridge: &BrowserBridge,
    session: &crate::store::DocumentSession,
) -> tokio::task::JoinHandle<Result<Value>> {
    let bridge = bridge.clone();
    let session = session.clone();
    tokio::spawn(async move {
        bridge
            .call(
                &session.browser_id,
                session.tab_id,
                session.document_id,
                session.catalog_revision,
                session.catalog_digest,
                "slow".into(),
                Value::Null,
                Some(Duration::from_secs(5)),
            )
            .await
    })
}

async fn next_message(connection: &mut BrowserConnection) -> BrowserMessage {
    tokio::time::timeout(Duration::from_secs(2), connection.receiver.recv())
        .await
        .expect("browser event deadline")
        .expect("browser connection open")
        .0
        .message
}

async fn dispatched_call_id(connection: &mut BrowserConnection) -> String {
    let BrowserMessage::ToolCall { call_id, .. } = next_message(connection).await else {
        unreachable!("expected a tool call")
    };
    call_id
}

#[tokio::test]
async fn disabling_a_document_cancels_only_its_running_calls() {
    let bridge = BrowserBridge::memory().await.unwrap();
    let mut connection = pair_and_authenticate(&bridge).await;
    let target = enable_document(&bridge, &connection, 1, "doc").await;
    let other_tab = enable_document(&bridge, &connection, 2, "doc").await;
    // Observing a second document in one tab ends the first one's calls,
    // so admit this one last.
    let same_tab = enable_document(&bridge, &connection, 1, "other-doc").await;

    let mut others = Vec::new();
    for session in [&other_tab, &same_tab] {
        let task = spawn_call(&bridge, session);
        others.push((dispatched_call_id(&mut connection).await, task));
    }
    let mut running = Vec::new();
    for _ in 0..2 {
        let task = spawn_call(&bridge, &target);
        running.push((dispatched_call_id(&mut connection).await, task));
    }

    // The digest is not needed to turn a document off.
    let disabled = bridge
        .set_session_enabled(&target.id, false, "earlier-digest")
        .await
        .unwrap();
    assert!(!disabled.enabled);

    let mut cancelled = Vec::new();
    for _ in 0..2 {
        let BrowserMessage::ToolCancel { call_id } = next_message(&mut connection).await else {
            unreachable!("expected a cancellation")
        };
        cancelled.push(call_id);
    }
    cancelled.sort();
    let mut expected: Vec<_> = running.iter().map(|(id, _)| id.clone()).collect();
    expected.sort();
    assert_eq!(cancelled, expected);
    for (call_id, task) in running {
        assert_eq!(task.await.unwrap().unwrap_err().kind(), "stale_document");
        assert!(
            !bridge
                .complete(
                    &connection.browser_id,
                    &connection.connection_id,
                    BrowserMessage::ToolResult {
                        call_id,
                        result: Value::Null,
                    },
                )
                .unwrap()
        );
    }
    assert_eq!(
        bridge
            .store()
            .audit_outcomes_for_tool_for_test("slow")
            .await
            .unwrap()
            .into_iter()
            .filter(|(outcome, _)| outcome != "started")
            .collect::<Vec<_>>(),
        vec![("failed".to_string(), Some("stale_document".to_string())); 2]
    );

    // Repeating the change, and enabling again, reach no other call.
    for enabled in [false, true, true, false] {
        bridge
            .set_session_enabled(&target.id, enabled, &target.catalog_digest)
            .await
            .unwrap();
    }
    assert!(connection.receiver.try_recv().is_err());
    for (call_id, task) in others {
        assert!(
            bridge
                .complete(
                    &connection.browser_id,
                    &connection.connection_id,
                    BrowserMessage::ToolResult {
                        call_id,
                        result: Value::Bool(true),
                    },
                )
                .unwrap()
        );
        assert_eq!(task.await.unwrap().unwrap(), Value::Bool(true));
    }
}

#[tokio::test]
async fn enabling_or_a_refused_change_keeps_running_calls() {
    let bridge = BrowserBridge::memory().await.unwrap();
    let mut connection = pair_and_authenticate(&bridge).await;
    let session = enable_document(&bridge, &connection, 1, "doc").await;
    let task = spawn_call(&bridge, &session);
    let call_id = dispatched_call_id(&mut connection).await;

    bridge
        .set_session_enabled(&session.id, true, &session.catalog_digest)
        .await
        .unwrap();
    for (id, enabled, kind) in [
        (session.id.as_str(), true, "stale_document"),
        ("missing", false, "not_found"),
        ("", false, "not_found"),
    ] {
        assert_eq!(
            bridge
                .set_session_enabled(id, enabled, "other-digest")
                .await
                .unwrap_err()
                .kind(),
            kind
        );
    }
    assert!(connection.receiver.try_recv().is_err());
    assert!(
        bridge
            .complete(
                &connection.browser_id,
                &connection.connection_id,
                BrowserMessage::ToolResult {
                    call_id,
                    result: Value::Null,
                },
            )
            .unwrap()
    );
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test]
async fn a_call_admitted_before_a_disable_is_not_dispatched_after_it() {
    for enable_again in [false, true] {
        let bridge = BrowserBridge::memory().await.unwrap();
        let mut connection = pair_and_authenticate(&bridge).await;
        let session = enable_document(&bridge, &connection, 1, "doc").await;
        bridge
            .call_test_hooks
            .pause_after_pending
            .store(true, Ordering::SeqCst);
        let task = spawn_call(&bridge, &session);
        bridge.call_test_hooks.pending_inserted.notified().await;
        bridge
            .set_session_enabled(&session.id, false, &session.catalog_digest)
            .await
            .unwrap();
        if enable_again {
            bridge
                .set_session_enabled(&session.id, true, &session.catalog_digest)
                .await
                .unwrap();
        }
        bridge.call_test_hooks.resume_after_pending.notify_one();
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("a call to a disabled document ends at once")
            .unwrap();
        assert_eq!(result.unwrap_err().kind(), "stale_document");
        while let Ok(event) = connection.receiver.try_recv() {
            assert!(!matches!(event.0.message, BrowserMessage::ToolCall { .. }));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_racing_a_disable_are_refused_or_cancelled() {
    let bridge = BrowserBridge::memory().await.unwrap();
    let mut connection = pair_and_authenticate(&bridge).await;
    let session = enable_document(&bridge, &connection, 1, "doc").await;
    let mut dispatched = 0;
    for round in 0..40_u64 {
        bridge
            .set_session_enabled(&session.id, true, &session.catalog_digest)
            .await
            .unwrap();
        let calls: Vec<_> = (0..8).map(|_| spawn_call(&bridge, &session)).collect();
        tokio::time::sleep(Duration::from_micros(round * 100)).await;
        bridge
            .set_session_enabled(&session.id, false, &session.catalog_digest)
            .await
            .unwrap();
        for call in calls {
            let result = tokio::time::timeout(Duration::from_secs(2), call)
                .await
                .expect("no call outlives the disable")
                .unwrap();
            assert_eq!(result.unwrap_err().kind(), "stale_document");
        }
        assert!(bridge.lock_state().unwrap().pending.is_empty());
        let mut running = std::collections::HashSet::new();
        while let Ok(event) = connection.receiver.try_recv() {
            match event.0.message {
                BrowserMessage::ToolCall { call_id, .. } => {
                    dispatched += 1;
                    running.insert(call_id);
                }
                BrowserMessage::ToolCancel { call_id } => {
                    running.remove(&call_id);
                }
                _ => unreachable!("only calls and cancellations are sent"),
            }
        }
        assert!(running.is_empty(), "every dispatched call was cancelled");
    }
    assert!(dispatched > 0, "some calls reached the page first");
}

#[tokio::test]
async fn a_disable_finishes_when_its_requester_goes_away() {
    let bridge = BrowserBridge::memory().await.unwrap();
    let mut connection = pair_and_authenticate(&bridge).await;
    let session = enable_document(&bridge, &connection, 1, "doc").await;
    let call = spawn_call(&bridge, &session);
    let call_id = dispatched_call_id(&mut connection).await;

    let store_permit = bridge.store().hold_executor_for_test().await;
    assert!(
        tokio::time::timeout(
            Duration::from_millis(50),
            bridge.set_session_enabled(&session.id, false, &session.catalog_digest),
        )
        .await
        .is_err()
    );
    drop(store_permit);
    assert_eq!(
        next_message(&mut connection).await,
        BrowserMessage::ToolCancel { call_id }
    );
    assert_eq!(call.await.unwrap().unwrap_err().kind(), "stale_document");
    assert!(!bridge.store().session(&session.id).await.unwrap().enabled);
}

#[tokio::test]
async fn a_refused_observation_closes_that_document_and_leaves_the_rest() {
    let bridge = BrowserBridge::memory().await.unwrap();
    let mut connection = pair_and_authenticate(&bridge).await;
    let observation = |tab_id| CatalogObservation {
        tab_id,
        document_id: "doc".into(),
        origin: "https://example.com".into(),
        sanitized_path: "/".into(),
        page_title: "Example".into(),
        catalog_revision: 1,
        catalog_fingerprint: "fingerprint".into(),
        tools: vec![crate::protocol::ToolDescriptor {
            title: String::new(),
            origin: String::new(),
            name: "search".into(),
            description: String::new(),
            input_schema: serde_json::json!({"type":"object"}),
            annotations: Value::Null,
        }],
    };
    for tab_id in [1, 2] {
        bridge
            .observe(
                &connection.browser_id,
                &connection.connection_id,
                &observation(tab_id),
            )
            .await
            .unwrap();
    }
    let sessions = bridge.store().sessions(None, None).await.unwrap().sessions;
    for session in &sessions {
        let digest = bridge.store().session(&session.id).await.unwrap();
        bridge
            .store()
            .set_session_enabled(&session.id, true, &digest.catalog_digest)
            .await
            .unwrap();
    }
    let on_tab = |tab_id| {
        let session = sessions.iter().find(|session| session.tab_id == tab_id);
        session.unwrap().id.clone()
    };
    let kept = bridge.store().session(&on_tab(2)).await.unwrap();
    let task_bridge = bridge.clone();
    let (browser_id, digest) = (connection.browser_id.clone(), kept.catalog_digest.clone());
    let call = tokio::spawn(async move {
        task_bridge
            .call(
                &browser_id,
                2,
                "doc".into(),
                1,
                digest,
                "search".into(),
                Value::Null,
                None,
            )
            .await
    });
    let BrowserMessage::ToolCall { call_id, .. } =
        connection.receiver.recv().await.unwrap().0.message
    else {
        unreachable!("the call is dispatched first");
    };

    let refused = CatalogObservation {
        page_title: "x".repeat(10_000),
        ..observation(1)
    };
    let error = bridge
        .observe(&connection.browser_id, &connection.connection_id, &refused)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "invalid_request");

    // The catalog the operator reviewed is gone from that page.
    let closed = bridge.store().session(&on_tab(1)).await.unwrap();
    assert_eq!(closed.status, "closed");
    assert!(!closed.enabled);
    let kept = bridge.store().session(&kept.id).await.unwrap();
    assert_eq!(kept.status, "active");
    assert!(kept.enabled);
    assert!(
        bridge
            .complete(
                &connection.browser_id,
                &connection.connection_id,
                BrowserMessage::ToolResult {
                    call_id,
                    result: Value::Bool(true),
                },
            )
            .unwrap()
    );
    assert_eq!(call.await.unwrap().unwrap(), Value::Bool(true));
}
