use super::*;

/// The start that finds the store gone says so once; an installation that
/// never set up accounts hears nothing.
#[tokio::test]
async fn only_a_store_that_went_missing_is_warned_about_at_startup() {
    use tracing_subscriber::layer::SubscriberExt as _;

    async fn start(path: &Path) -> String {
        use tracing::instrument::WithSubscriber as _;
        let logs = crate::test_support::logs::SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(logs.clone()),
        );
        AccessRuntime::initialize(path.to_path_buf())
            .with_subscriber(subscriber)
            .await;
        crate::test_support::logs::captured_logs(&logs)
    }

    let directory = super::super::super::test_support::secure_tempdir();
    let path = secure_test_path(&directory);
    assert_eq!(start(&path).await, "");
    let store = AccessStore::open(path.clone()).await.unwrap();
    store.bootstrap_owner(input()).await.unwrap();
    drop(store);
    // An installation set up by an earlier version counts from its first start.
    assert_eq!(start(&path).await, "");
    for suffix in ["", "-wal", "-shm"] {
        drop(std::fs::remove_file(format!("{}{suffix}", path.display())));
    }

    let logs = start(&path).await;
    assert_eq!(logs.matches("WARN").count(), 1, "{logs}");
    assert!(logs.contains("access.db is missing"), "{logs}");
    assert!(
        !logs.contains(directory.path().to_str().unwrap()),
        "the log names no private path: {logs}"
    );
}
