use super::*;

fn who(actor: &str) -> NoticeRecipient {
    NoticeRecipient {
        actor: Some(actor.into()),
        route: "root".into(),
        consumer: NoticeConsumer::Client {
            id: "client".into(),
            conversation: None,
        },
    }
}
fn producer() -> NoticeProducer {
    NoticeProducer {
        actor: "admin".into(),
        admin: true,
    }
}
fn message(inbox: &str, key: &str) -> PublishNotice {
    PublishNotice {
        inbox_id: inbox.into(),
        source: "test".into(),
        level: NoticeLevel::Info,
        message: "Indexing finished.".into(),
        dedupe_key: key.into(),
        ttl_seconds: 3600,
    }
}
fn db() -> Connection {
    let store = NoticeStore::memory().unwrap();
    Arc::try_unwrap(store.connection.unwrap())
        .ok()
        .unwrap()
        .into_inner()
        .unwrap()
}
fn take(db: &mut Connection, key: &str, now: i64) -> Option<NoticeBatch> {
    deliver_at(db, key, None, now, false, |v| Some(v.clone())).unwrap()
}

#[test]
fn conversation_quota_leaves_capacity_for_another_actor() {
    let mut db = Connection::open_in_memory().unwrap();
    schema::migrate(&mut db).unwrap();
    let tx = db.transaction().unwrap();
    for n in 0..MAX_CONVERSATION_INBOXES_PER_ACTOR {
        register_in(
            &tx,
            &format!("alice-{n}"),
            "conversation_routing",
            Some("alice"),
            1000,
        )
        .unwrap();
    }
    assert!(matches!(
        register_in(&tx, "extra", "conversation_routing", Some("alice"), 1000),
        Err(NoticeError::Full)
    ));
    register_in(&tx, "alice-0", "conversation_routing", Some("alice"), 1000).unwrap();
    register_in(&tx, "bob-0", "conversation_routing", Some("bob"), 1000).unwrap();
}

#[test]
fn notice_production_lease_retry_ack_and_dedupe_are_durable() {
    let dir = test_root();
    let store = NoticeStore::open_at(dir.path()).unwrap();
    let key = who("alice").key().unwrap();
    let id;
    let inbox;
    {
        let mut c = store.connection.as_ref().unwrap().lock().unwrap();
        inbox = register_at(&mut c, &key, "authenticated_client", 1000)
            .unwrap()
            .id;
        id = publish_at(&mut c, "admin", &message(&inbox, "job-1"), 1001)
            .unwrap()
            .id;
        let first = take(&mut c, &key, 1002).unwrap();
        assert_eq!(first.notifications[0].id, id);
        assert_eq!(first.notifications[0].delivery_attempt, 1);
        assert!(take(&mut c, &key, 1003).is_none());
    }
    drop(store);
    let store = NoticeStore::open_at(dir.path()).unwrap();
    let mut c = store.connection.as_ref().unwrap().lock().unwrap();
    assert!(take(&mut c, &key, 31_001).is_none());
    let retried = take(&mut c, &key, 31_002).unwrap();
    assert_eq!(retried.notifications[0].id, id);
    assert_eq!(retried.notifications[0].delivery_attempt, 2);
    assert_eq!(
        acknowledge_at(&mut c, &key, std::slice::from_ref(&id), 31_003).unwrap(),
        vec![id.clone()]
    );
    assert_eq!(
        acknowledge_at(&mut c, &key, std::slice::from_ref(&id), 31_004).unwrap(),
        vec![id.clone()]
    );
    assert!(take(&mut c, &key, 100_000).is_none());
    assert!(
        publish_at(&mut c, "admin", &message(&inbox, "job-1"), 100_001)
            .unwrap()
            .duplicate
    );
}

#[tokio::test]
async fn channel_delivery_keeps_the_result_of_an_offer_past_the_request_deadline() {
    let store = NoticeStore::memory().unwrap();
    let recipient = who("channel");
    let inbox = store.register(recipient.clone()).await.unwrap();
    let notice = store
        .publish(producer(), message(&inbox.id, "late-offer"))
        .await
        .unwrap();
    let (started, waiting) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let delivery_store = store.clone();
    let mut started = Some(started);
    let mut delivery = tokio::spawn(async move {
        delivery_store
            .deliver_channel(recipient, false, move |batch| {
                started.take().unwrap().send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                Some(batch.notifications[0].id.clone())
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .unwrap()
        .unwrap();
    let first = tokio::time::timeout(DB_BUDGET + Duration::from_millis(25), &mut delivery).await;
    release.send(()).unwrap();
    let outcome = match first {
        Ok(result) => result.unwrap(),
        Err(_) => delivery.await.unwrap(),
    };
    let id = notice.id.clone();
    let offers: u32 = store
        .run_event_settled(move |db| {
            Ok(db.query_row(
                "SELECT attempts FROM agent_notices WHERE id=?",
                [id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(offers, 1, "the offer lease committed");
    assert_eq!(
        outcome,
        Ok(Some(notice.id)),
        "the worker must observe its committed offer"
    );
}

#[test]
fn notice_production_recipient_boundaries_and_no_foreign_ack() {
    let mut c = db();
    let alice = who("alice");
    let key = alice.key().unwrap();
    let inbox = register_at(&mut c, &key, alice.scope(), 1000).unwrap();
    let id = publish_at(&mut c, "admin", &message(&inbox.id, "job"), 1001)
        .unwrap()
        .id;
    let mut variants = vec![who("bob")];
    let mut wrong = alice.clone();
    wrong.route = "other".into();
    variants.push(wrong);
    let mut wrong = alice.clone();
    wrong.consumer = NoticeConsumer::Client {
        id: "other".into(),
        conversation: None,
    };
    variants.push(wrong);
    let mut wrong = alice.clone();
    wrong.consumer = NoticeConsumer::Client {
        id: "client".into(),
        conversation: Some("other".into()),
    };
    variants.push(wrong);
    variants.push(NoticeRecipient {
        actor: None,
        route: "root".into(),
        consumer: NoticeConsumer::Stdio {
            session: "other".into(),
        },
    });
    for wrong in variants {
        let wrong = wrong.key().unwrap();
        assert!(take(&mut c, &wrong, 1002).is_none());
        assert_eq!(
            acknowledge_at(&mut c, &wrong, std::slice::from_ref(&id), 1002).unwrap(),
            Vec::<String>::new()
        );
    }
    assert!(
        acknowledge_at(&mut c, &key, std::slice::from_ref(&id), 1002)
            .unwrap()
            .is_empty(),
        "cannot ACK before offer"
    );
    assert_eq!(take(&mut c, &key, 1002).unwrap().notifications.len(), 1);
}

#[test]
fn notice_production_budget_rejection_is_transactional_and_count_is_bounded() {
    let mut c = db();
    let key = who("alice").key().unwrap();
    let inbox = register_at(&mut c, &key, "client", 1000).unwrap().id;
    for n in 0..5 {
        publish_at(
            &mut c,
            "admin",
            &message(&inbox, &format!("job-{n}")),
            1001 + n,
        )
        .unwrap();
    }
    assert!(
        deliver_at::<()>(&mut c, &key, None, 1100, false, |_| None)
            .unwrap()
            .is_none()
    );
    let batch = take(&mut c, &key, 1101).unwrap();
    assert_eq!(batch.notifications.len(), 3);
    assert_eq!(batch.notifications_remaining, 2);
    assert!(serde_json::to_vec(&batch).unwrap().len() <= MAX_NOTICE_BATCH_BYTES);
    let batch = take(&mut c, &key, 1102).unwrap();
    assert_eq!(batch.notifications.len(), 2);
    assert_eq!(
        batch.notifications_remaining, 3,
        "remaining includes leased, unacknowledged notices"
    );
}

#[test]
fn notice_production_expiry_quota_and_idempotency_conflicts() {
    let mut c = db();
    let key = who("alice").key().unwrap();
    let inbox = register_at(&mut c, &key, "client", 1000).unwrap().id;
    let req = message(&inbox, "job");
    let original = publish_at(&mut c, "admin", &req, 1001).unwrap();
    assert_eq!(
        publish_at(&mut c, "admin", &req, 1002).unwrap().id,
        original.id
    );
    let mut conflict = req.clone();
    conflict.message = "Different payload.".into();
    assert_eq!(
        publish_at(&mut c, "admin", &conflict, 1002).unwrap_err(),
        NoticeError::Conflict
    );
    for n in 1..MAX_PER_RECIPIENT {
        publish_at(&mut c, "admin", &message(&inbox, &format!("job-{n}")), 1002).unwrap();
    }
    assert_eq!(
        publish_at(&mut c, "admin", &message(&inbox, "overflow"), 1003).unwrap_err(),
        NoticeError::Full
    );
    assert!(take(&mut c, &key, 3_601_003).is_none());
    assert!(
        publish_at(&mut c, "admin", &req, 3_601_004).is_ok(),
        "expired entries reclaim quota"
    );
    assert!(take(&mut c, &key, INBOX_TTL_MS + 1001).is_none());
}

#[tokio::test]
async fn notice_production_validation_admin_gate_and_store_failure() {
    let store = NoticeStore::memory().unwrap();
    let who = who("alice");
    let inbox = store.register(who.clone()).await.unwrap();
    let input = message(&inbox.id, "job");
    assert_eq!(
        store
            .publish(
                NoticeProducer {
                    actor: "alice".into(),
                    admin: false
                },
                input.clone()
            )
            .await
            .unwrap_err(),
        NoticeError::Forbidden
    );
    for text in ["".to_string(), "x".repeat(385), "bad\ncontrol".into()] {
        let mut bad = input.clone();
        bad.message = text;
        assert_eq!(
            store.publish(producer(), bad).await.unwrap_err(),
            NoticeError::Invalid
        );
    }
    let mut escaped = input.clone();
    escaped.source = "\\".repeat(64);
    escaped.message = "\\".repeat(384);
    assert_eq!(
        store.publish(producer(), escaped).await.unwrap_err(),
        NoticeError::Invalid
    );
    let mut bad = input.clone();
    bad.ttl_seconds = 0;
    assert_eq!(validate_publish(&bad), Err(NoticeError::Invalid));
    bad.ttl_seconds = 86_401;
    assert_eq!(validate_publish(&bad), Err(NoticeError::Invalid));
    assert_eq!(
        validate_acknowledgments(&["bad".into()]),
        Err(NoticeError::Invalid)
    );
    let ids = vec![format!("notice_{}", ulid::Ulid::new()); MAX_ACKS + 1];
    assert_eq!(validate_acknowledgments(&ids), Err(NoticeError::Invalid));
    let permit = store.permit.acquire().await.unwrap();
    assert_eq!(
        store.register(who.clone()).await.unwrap_err(),
        NoticeError::Busy
    );
    drop(permit);
    assert_eq!(
        NoticeStore::disabled().register(who).await.unwrap_err(),
        NoticeError::Unavailable
    );
}

#[test]
fn notice_production_global_capacity_and_future_schema_fail_closed() {
    let mut c = db();
    for n in 0..MAX_INBOXES {
        register_at(&mut c, &format!("recipient-{n}"), "client", 1000).unwrap();
    }
    assert_eq!(
        register_at(&mut c, "overflow", "client", 1001).unwrap_err(),
        NoticeError::Full
    );
    let c = Connection::open_in_memory().unwrap();
    c.pragma_update(None, "user_version", 999).unwrap();
    assert!(matches!(
        NoticeStore::from_connection(c),
        Err(NoticeError::Unavailable)
    ));
}

#[cfg(unix)]
#[test]
fn notice_production_private_file_and_symlink_refusal() {
    use std::os::unix::fs::{MetadataExt as _, symlink};
    let dir = test_root();
    let store = NoticeStore::open_at(dir.path()).unwrap();
    drop(store);
    let path = dir.path().join("agent-notifications/inbox.sqlite3");
    assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    std::fs::remove_file(&path).unwrap();
    let unrelated = dir.path().join("unrelated");
    std::fs::write(&unrelated, b"untouched").unwrap();
    symlink(&unrelated, &path).unwrap();
    assert!(matches!(
        NoticeStore::open_at(dir.path()),
        Err(NoticeError::Unavailable)
    ));
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"untouched");
}

#[tokio::test]
async fn notice_production_default_disabled_and_deadline_keeps_worker_bounded() {
    assert_eq!(
        NoticeStore::default()
            .register(who("alice"))
            .await
            .unwrap_err(),
        NoticeError::Unavailable
    );
    let store = NoticeStore::memory().unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let worker_store = store.clone();
    let operation = tokio::spawn(async move {
        worker_store
            .run(move |_| {
                started_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                finished_tx.send(()).unwrap();
                Ok(())
            })
            .await
    });
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    assert_eq!(operation.await.unwrap(), Err(NoticeError::Deadline));
    assert_eq!(
        store.register(who("alice")).await.unwrap_err(),
        NoticeError::Busy
    );
    release_tx.send(()).unwrap();
    tokio::task::spawn_blocking(move || finished_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
}

/// A background Events or presence pass usually holds the single permit
/// briefly. A request that arrives during that window must wait for it rather
/// than report `Busy`; a holder that outlasts the admission budget still turns
/// into `Busy` (`notice_production_default_disabled_and_deadline_keeps_worker_bounded`).
#[tokio::test]
async fn notice_production_request_waits_for_a_momentary_permit_holder() {
    let store = NoticeStore::memory().unwrap();
    let held = Arc::clone(&store.permit).acquire_owned().await.unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        drop(held);
    });
    let address = store.register(who("alice")).await;
    release.await.unwrap();
    assert!(address.is_ok(), "{address:?}");
}

/// Waiting for the permit and running the work have separate budgets, so a
/// request admitted late still gets its whole work window. A shared budget
/// would turn that queue time into `Deadline`, an outcome-unknown result for
/// work that had not even started.
#[tokio::test]
async fn notice_production_late_admission_keeps_the_full_work_budget() {
    let store = NoticeStore::memory().unwrap();
    let held = Arc::clone(&store.permit).acquire_owned().await.unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(135)).await;
        drop(held);
    });
    // 135 + 135 ms exceeds one 250 ms budget but fits two, with margin each.
    let outcome = store
        .run(|_| {
            std::thread::sleep(Duration::from_millis(135));
            Ok(())
        })
        .await;
    release.await.unwrap();
    assert_eq!(outcome, Ok(()));
}

#[tokio::test]
async fn notice_production_contended_retry_stops_after_its_backoff() {
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let outcome: Result<(), _> = retry_contended(|| {
        calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        async { Err(NoticeError::Busy) }
    })
    .await;
    assert_eq!(outcome, Err(NoticeError::Busy));
    assert_eq!(
        calls.into_inner(),
        CONTENDED_BACKOFF_MS.len() + 1,
        "a store that stays busy must still fail the caller"
    );

    let calls = std::sync::atomic::AtomicUsize::new(0);
    let outcome: Result<(), _> = retry_contended(|| {
        calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        async { Err(NoticeError::Invalid) }
    })
    .await;
    assert_eq!(outcome, Err(NoticeError::Invalid));
    assert_eq!(calls.into_inner(), 1, "only contention is retried");
}

#[test]
fn notice_production_missing_schema_and_orphaned_rows_fail_closed() {
    let c = db();
    c.execute_batch("PRAGMA foreign_keys=OFF; DROP TABLE agent_inboxes;")
        .unwrap();
    assert!(matches!(
        NoticeStore::from_connection(c),
        Err(NoticeError::Unavailable)
    ));
    let mut c = db();
    let key = who("alice").key().unwrap();
    let inbox = register_at(&mut c, &key, "client", 1000).unwrap();
    publish_at(&mut c, "admin", &message(&inbox.id, "job"), 1001).unwrap();
    c.execute_batch("PRAGMA foreign_keys=OFF; DELETE FROM agent_inboxes;")
        .unwrap();
    assert!(matches!(
        NoticeStore::from_connection(c),
        Err(NoticeError::Unavailable)
    ));
}

#[test]
fn notice_production_concurrent_first_open_is_supported() {
    let dir = test_root();
    let barrier = Arc::new(std::sync::Barrier::new(8));
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..8 {
            let barrier = barrier.clone();
            let root = dir.path();
            handles.push(scope.spawn(move || {
                barrier.wait();
                NoticeStore::open_at(root)
            }));
        }
        for handle in handles {
            assert!(handle.join().unwrap().is_ok());
        }
    });
}

#[tokio::test]
async fn notice_production_combined_controls_roll_back_registration_on_ack_failure() {
    let store = NoticeStore::memory().unwrap();
    let recipient = who("alice");
    let key = recipient.key().unwrap();
    let id;
    {
        let mut c = store.connection.as_ref().unwrap().lock().unwrap();
        let inbox = register_at(&mut c, &key, "client", now_ms()).unwrap();
        id = publish_at(&mut c, "admin", &message(&inbox.id, "job"), now_ms())
            .unwrap()
            .id;
        take(&mut c, &key, now_ms()).unwrap();
        c.execute("UPDATE agent_inboxes SET expires=?", [now_ms() + 60_000])
            .unwrap();
        c.execute_batch("CREATE TRIGGER reject_ack BEFORE UPDATE OF acknowledged ON agent_notices BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    }
    let before: i64 = store
        .connection
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .query_row("SELECT expires FROM agent_inboxes", [], |r| r.get(0))
        .unwrap();
    assert!(
        store
            .controls(recipient.clone(), true, Some(vec![id.clone()]))
            .await
            .is_err()
    );
    let after: i64 = store
        .connection
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .query_row("SELECT expires FROM agent_inboxes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(before, after);
    store
        .connection
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_ack;")
        .unwrap();
    let (address, acks) = store
        .controls(recipient, true, Some(vec![id.clone()]))
        .await
        .unwrap();
    assert!(address.unwrap().expires_at_unix_ms > before);
    assert_eq!(acks.unwrap(), vec![id]);
}

#[cfg(windows)]
#[test]
fn notice_production_windows_existing_file_acl_and_hardlinks_are_refused() {
    let dir = test_root();
    drop(NoticeStore::open_at(dir.path()).unwrap());
    let path = dir.path().join("agent-notifications/inbox.sqlite3");
    std::fs::hard_link(&path, dir.path().join("alias.sqlite3")).unwrap();
    assert!(matches!(
        NoticeStore::open_at(dir.path()),
        Err(NoticeError::Unavailable)
    ));
    std::fs::remove_file(dir.path().join("alias.sqlite3")).unwrap();
    std::fs::remove_file(&path).unwrap();
    // Ordinary filesystem creation inherits its parent ACL, rather than the
    // explicitly protected sole-user file ACL required by secure_file.
    std::fs::write(&path, []).unwrap();
    assert!(matches!(
        NoticeStore::open_at(dir.path()),
        Err(NoticeError::Unavailable)
    ));
    assert_eq!(std::fs::metadata(path).unwrap().len(), 0);
}

#[test]
fn notice_production_existing_schema_missing_constraints_is_refused() {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch(&schema::V1.replace(
        "UNIQUE(inbox_id, producer, dedupe_key)",
        "CHECK(attempts >= 0)",
    ))
    .unwrap();
    c.pragma_update(None, "user_version", 1).unwrap();
    c.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    assert!(matches!(
        NoticeStore::from_connection(c),
        Err(NoticeError::Unavailable)
    ));
}

#[cfg(windows)]
#[test]
fn notice_production_windows_verification_pins_file_and_ancestors() {
    let dir = test_root();
    let root = dir.path().join("installation");
    crate::installation::secure_file::create_private_dir(&root).unwrap();
    drop(NoticeStore::open_at(&root).unwrap());
    let parent = root.join("agent-notifications");
    let path = parent.join("inbox.sqlite3");
    let guard = labby_winjob::fs::open_sqlite_verification(&path).unwrap();
    labby_winjob::fs::verify_private_acl(guard.file()).unwrap();

    // Neither the final entry nor an ancestor can be moved out of the way to
    // substitute a different database between verification and SQLite's open.
    let moved_file = parent.join("moved.sqlite3");
    assert!(std::fs::rename(&path, &moved_file).is_err());
    assert!(std::fs::remove_file(&path).is_err());
    assert!(std::fs::rename(&parent, root.join("moved-notifications")).is_err());
    assert!(std::fs::rename(&root, dir.path().join("moved-installation")).is_err());

    // The verification handle shares writes: SQLite must still open and commit.
    let mut connection = Connection::open(&path).unwrap();
    let key = who("alice").key().unwrap();
    register_at(&mut connection, &key, "client", 1000).unwrap();
    drop(connection);
    drop(guard);
    std::fs::rename(&path, &moved_file).unwrap();
    std::fs::rename(&moved_file, &path).unwrap();
    std::fs::rename(&parent, root.join("moved-notifications")).unwrap();
    std::fs::rename(&root, dir.path().join("moved-installation")).unwrap();
}

#[cfg(windows)]
#[test]
fn notice_production_windows_store_keeps_path_pinned_until_last_clone_drops() {
    let dir = test_root();
    let root = dir.path().join("installation");
    crate::installation::secure_file::create_private_dir(&root).unwrap();
    let store = NoticeStore::open_at(&root).unwrap();
    let retained = store.clone();
    drop(store);
    let parent = root.join("agent-notifications");
    let path = parent.join("inbox.sqlite3");
    let moved_file = parent.join("moved.sqlite3");
    assert!(std::fs::rename(&path, &moved_file).is_err());
    assert!(std::fs::remove_file(&path).is_err());
    assert!(std::fs::rename(&parent, root.join("moved-notifications")).is_err());
    assert!(std::fs::rename(&root, dir.path().join("moved-installation")).is_err());
    drop(retained);
    std::fs::rename(&path, &moved_file).unwrap();
    std::fs::rename(&parent, root.join("moved-notifications")).unwrap();
    std::fs::rename(&root, dir.path().join("moved-installation")).unwrap();
}

#[cfg(windows)]
#[test]
fn notice_production_windows_second_open_while_first_connection_is_live() {
    let dir = test_root();
    let first = NoticeStore::open_at(dir.path()).unwrap();
    let second = NoticeStore::open_at(dir.path()).unwrap();
    let key = who("alice").key().unwrap();
    let inbox = {
        let mut connection = first.connection.as_ref().unwrap().lock().unwrap();
        register_at(&mut connection, &key, "client", 1000).unwrap()
    };
    let mut connection = second.connection.as_ref().unwrap().lock().unwrap();
    assert_eq!(
        register_at(&mut connection, &key, "client", 1001)
            .unwrap()
            .id,
        inbox.id
    );
    drop(connection);
    drop(first);
    drop(second);
}

fn capture_logs(work: impl FnOnce()) -> String {
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let writer = Capture(Arc::clone(&bytes));
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, work);
    let logs = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
    logs
}

#[test]
fn notice_production_storage_diagnostics_exclude_sensitive_error_text() {
    let logs = capture_logs(|| {
        let sqlite = || {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
                Some("private notice payload and SQL".into()),
            )
        };
        assert_eq!(NoticeError::from(sqlite()), NoticeError::Unavailable);
        assert_eq!(notice_write_error(sqlite(), true), NoticeError::Full);
        let io = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "private database path",
        );
        assert_eq!(
            filesystem_failure("verify_database", &io),
            NoticeError::Unavailable
        );
    });
    assert!(logs.contains("DiskFull"));
    assert!(logs.contains("PermissionDenied"));
    assert!(logs.contains("verify_database"));
    assert!(!logs.contains("private notice"));
    assert!(!logs.contains("private database"));
}

#[test]
fn notice_production_database_rejections_have_sanitized_reasons() {
    for (reason, observed) in [
        ("schema_version", Some(999)),
        ("application_id", Some(123)),
        ("schema_mismatch", None),
        ("foreign_keys", None),
    ] {
        let mut connection = db();
        match reason {
            "schema_version" => connection.pragma_update(None, "user_version", 999).unwrap(),
            "application_id" => connection
                .pragma_update(None, "application_id", 123)
                .unwrap(),
            "schema_mismatch" => connection
                .execute_batch("CREATE TABLE private_schema_sentinel (private_column TEXT);")
                .unwrap(),
            "foreign_keys" => {
                let key = who("private_actor_sentinel").key().unwrap();
                let inbox = register_at(&mut connection, &key, "client", 1000).unwrap();
                let mut input = message(&inbox.id, "private_dedupe_sentinel");
                input.message = "private_payload_sentinel".into();
                publish_at(&mut connection, "admin", &input, 1001).unwrap();
                connection
                    .execute_batch("PRAGMA foreign_keys=OFF; DELETE FROM agent_inboxes;")
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let logs = capture_logs(|| {
            assert!(matches!(
                NoticeStore::from_connection(connection),
                Err(NoticeError::Unavailable)
            ));
        });
        assert!(logs.contains(&format!("reason=\"{reason}\"")), "{logs}");
        if let Some(observed) = observed {
            assert!(
                logs.contains(&format!("observed_value={observed}")),
                "{logs}"
            );
        }
        assert!(!logs.contains("private_"), "{logs}");
        assert!(!logs.contains("CREATE TABLE"), "{logs}");
    }

    // Exercise the exact integrity rejection helper without relying on a
    // platform-dependent byte corruption that may fail before quick_check.
    let logs = capture_logs(|| {
        assert_eq!(
            validate_integrity("private_integrity_sentinel", false),
            Err(NoticeError::Unavailable)
        );
    });
    assert!(logs.contains("reason=\"integrity_check\""), "{logs}");
    assert!(!logs.contains("private_integrity_sentinel"), "{logs}");
    assert_eq!(validate_integrity("ok", false), Ok(()));
}

#[test]
fn v1_migration_preserves_notice_state() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("inbox.sqlite3");
    let v1 = Connection::open(&file).unwrap();
    v1.execute_batch(schema::V1).unwrap();
    v1.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    v1.pragma_update(None, "user_version", 1).unwrap();
    let who = who("v1-owner").key().unwrap();
    let inbox = format!("inbox_{}", ulid::Ulid::new());
    let acked = format!("notice_{}", ulid::Ulid::new());
    let leased = format!("notice_{}", ulid::Ulid::new());
    v1.execute(
        "INSERT INTO agent_inboxes VALUES(?,?,'authenticated_client',3601000)",
        params![inbox, who],
    )
    .unwrap();
    for (id, key, acknowledged) in [(&acked, "v1", 1), (&leased, "leased", 0)] {
        let payload =
            serde_json::to_string(&("test", NoticeLevel::Info, "Indexing finished.", 3600))
                .unwrap();
        v1.execute(
            "INSERT INTO agent_notices VALUES(?,?,'admin',?,?,'test','info','Indexing finished.',1001,3601000,1,31005,?)",
            params![id, inbox, key, payload, acknowledged],
        ).unwrap();
    }
    drop(v1);
    let migrated = NoticeStore::from_connection(Connection::open(file).unwrap()).unwrap();
    let mut db = migrated.connection.as_ref().unwrap().lock().unwrap();
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert!(take(&mut db, &who, 1006).is_none());
    let original = publish_at(&mut db, "admin", &message(&inbox, "v1"), 1006).unwrap();
    assert!(original.duplicate);
    assert_eq!(original.id, acked);
    let retry = take(&mut db, &who, 31_005).unwrap();
    assert_eq!(retry.notifications[0].id, leased);
    assert_eq!(retry.notifications[0].delivery_attempt, 2);
}

#[test]
fn failed_v1_migration_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("inbox.sqlite3");
    let v1 = Connection::open(&file).unwrap();
    v1.execute_batch(schema::V1).unwrap();
    v1.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    v1.pragma_update(None, "user_version", 1).unwrap();
    v1.execute(
        "INSERT INTO agent_inboxes VALUES('inbox-1','owner','authenticated_client',3601000)",
        [],
    )
    .unwrap();
    let before = schema::schema_snapshot(&v1).unwrap();
    let pages: u32 = v1
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .unwrap();
    v1.pragma_update(None, "max_page_count", pages).unwrap();
    assert!(matches!(
        NoticeStore::from_connection(v1),
        Err(NoticeError::Unavailable)
    ));
    let db = Connection::open(file).unwrap();
    assert_eq!(schema::schema_snapshot(&db).unwrap(), before);
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_row("SELECT id FROM agent_inboxes", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "inbox-1"
    );
}

#[test]
fn typed_message_reference_fits_notice_budget() {
    let mut db = db();
    let key = who("message-target").key().unwrap();
    let inbox = register_at(&mut db, &key, "authenticated_client", 1000).unwrap();
    let msg = format!("message_{}", ulid::Ulid::new());
    let tx = db.transaction().unwrap();
    tx.execute(
        "INSERT INTO agent_messages
           (id,owner_key,sender_id,sender_label,body,summary,request_digest,
            idempotency_key,recipient_ids,created,expires)
         VALUES(?,'owner','sender','label','long private body','preview','digest','key','[]',1000,5000)",
        [&msg],
    )
    .unwrap();
    let mut input = message(&inbox.id, &msg);
    input.source = "labby.messages".into();
    input.message = "\"".repeat(160);
    let mut admission = admit_notice_targets(&tx, std::slice::from_ref(&inbox.id)).unwrap();
    let stored = insert_notice_in(
        &tx,
        &mut admission,
        "session",
        &input,
        1001,
        Some(&msg),
        None,
    )
    .unwrap();
    assert!(matches!(
        insert_notice_in(
            &tx,
            &mut admission,
            "session",
            &input,
            1001,
            Some(&msg),
            None
        ),
        Err(NoticeError::Invalid)
    ));
    tx.commit().unwrap();
    assert!(
        take(&mut db, &key, 1002).is_none(),
        "legacy Code Mode cannot offer typed refs"
    );
    let delivered = deliver_at(&mut db, &key, None, 1002, true, |batch| Some(batch.clone()))
        .unwrap()
        .unwrap();
    assert!(
        acknowledge_at(&mut db, &key, std::slice::from_ref(&stored.id), 1003)
            .unwrap()
            .is_empty(),
        "legacy ACK cannot acknowledge a typed ref"
    );
    assert_eq!(delivered.notifications[0].id, stored.id);
    assert_eq!(
        delivered.notifications[0].message_id.as_deref(),
        Some(msg.as_str())
    );
    let encoded = serde_json::to_string(&delivered).unwrap();
    assert!(encoded.len() <= MAX_NOTICE_BATCH_BYTES);
    assert!(!encoded.contains("long private body"));

    // Even a valid legacy notice must be re-budgeted when a reference is
    // added. Find an escaping-heavy edge within the legacy accepted range.
    input.source = "\\".repeat(64);
    let edge = (1..=384).find(|n| {
        input.message = "\"".repeat(*n);
        validate_publish(&input).is_ok() && validate_publish_reference(&input, Some(&msg)).is_err()
    });
    assert!(edge.is_some());
}

#[test]
fn typed_message_reference_requires_internal_publish() {
    let mut db = db();
    let owner = who("legacy");
    let key = owner.key().unwrap();
    let inbox = register_at(&mut db, &key, owner.scope(), 1000).unwrap();
    let external = serde_json::json!({
        "inbox_id": inbox.id, "source": "fixture", "level": "info", "message": "ordinary",
        "dedupe_key": "outside", "message_id": format!("message_{}", ulid::Ulid::new())
    });
    assert!(serde_json::from_value::<PublishNotice>(external).is_err());
    publish_at(&mut db, "admin", &message(&inbox.id, "legacy"), 1001).unwrap();
    let delivery = take(&mut db, &key, 1002).unwrap();
    assert!(
        serde_json::to_value(&delivery.notifications[0])
            .unwrap()
            .get("message_id")
            .is_none()
    );

    let recipient = NoticeRecipient {
        actor: Some("verified-owner".into()),
        route: "root".into(),
        consumer: NoticeConsumer::MessageSession {
            binding: "private-binding".into(),
        },
    };
    let message_inbox =
        register_at(&mut db, &recipient.key().unwrap(), recipient.scope(), 1000).unwrap();
    assert!(matches!(
        publish_at(
            &mut db,
            "admin",
            &message(&message_inbox.id, "outside"),
            1001
        ),
        Err(NoticeError::NotFound)
    ));
}

/// Simulates another connection holding the SQLite write lock past the 25 ms
/// contention bound. The store must fail fast with a retryable `Busy` (or
/// `Deadline` on a loaded runner), and a caller that follows the contract
/// (same dedupe key, with backoff) must get through once the lock is released.
#[tokio::test]
async fn notice_production_contended_handle_retries_through_a_held_write_lock() {
    let dir = test_root();
    let store = NoticeStore::open_at(dir.path()).unwrap();
    let inbox = retry_contended(|| store.register(who("alice")))
        .await
        .unwrap();
    let path = dir.path().join("agent-notifications/inbox.sqlite3");
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let mut connection = Connection::open(path).unwrap();
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .unwrap();
        locked_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        tx.commit().unwrap();
    });
    tokio::task::spawn_blocking(move || locked_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();

    let input = message(&inbox.id, "contended");
    // A loaded runner can also exhaust the 250 ms operation budget first; both
    // outcomes are the typed, retryable contention family.
    let contended = store.publish(producer(), input.clone()).await.unwrap_err();
    assert!(
        matches!(contended, NoticeError::Busy | NoticeError::Deadline),
        "a lock held past the contention bound must be retryable, got {contended:?}"
    );
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let retrying = {
        let (store, input, attempts) = (store.clone(), input.clone(), Arc::clone(&attempts));
        tokio::spawn(async move {
            retry_contended(|| {
                attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                store.publish(producer(), input.clone())
            })
            .await
        })
    };
    // Release only once a retry has started, so the test proves one happened.
    tokio::time::timeout(Duration::from_secs(5), async {
        while attempts.load(std::sync::atomic::Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    release_tx.send(()).unwrap();
    let receipt = retrying.await.unwrap().unwrap();
    tokio::task::spawn_blocking(move || holder.join().unwrap())
        .await
        .unwrap();
    let again = store.publish(producer(), input).await.unwrap();
    assert_eq!(
        again.id, receipt.id,
        "the retry reused the dedupe key, so the notice was published once"
    );
}

#[test]
fn an_alert_is_offered_until_it_was_shown_and_other_notices_until_acknowledged() {
    let mut db = db();
    let key = who("alice").key().unwrap();
    let inbox = register_at(&mut db, &key, "authenticated_client", 1000)
        .unwrap()
        .id;
    let notice = publish_at(&mut db, "admin", &message(&inbox, "job-1"), 1001).unwrap();
    let details = AlertDetails {
        data: serde_json::json!({}),
        at: 1001,
        offered: true,
    };
    let mut input = message(&inbox, "down-1");
    input.source = "labby.server.down".into();
    let alert = publish_in(&mut db, ALERT_PRODUCER, &input, 1001, Some(&details)).unwrap();
    assert_eq!(take(&mut db, &key, 1002).unwrap().notifications.len(), 2);
    // The send failed, so both come again.
    assert_eq!(take(&mut db, &key, 31_002).unwrap().notifications.len(), 2);
    end_alert_offers(&db, &[notice.id.clone(), alert.id]).unwrap();
    let later = take(&mut db, &key, 1_000_000).unwrap();
    assert_eq!(later.notifications.len(), 1);
    assert_eq!(later.notifications[0].id, notice.id);
}
