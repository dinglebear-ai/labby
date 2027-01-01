use super::*;
use crate::gateway::manager::GatewayRuntimeHandle;

/// What a manager that last read `guard`'s list AGE ago, under FINGERPRINT, says
/// of its interceptor `x`. `guard` itself cannot be asked.
async fn looked_up(age: Duration, fingerprint: &str) -> Result<Option<Value>, String> {
    let scratch = tempfile::tempdir().expect("scratch");
    let manager = GatewayManager::new(
        scratch.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    );
    tokio::time::advance(age).await;
    let read_at = Instant::now() - age;
    manager.interceptors.lists.lock().expect("lists").insert(
        "guard".to_owned(),
        CachedListing {
            fingerprint: fingerprint.to_owned(),
            until: Some(read_at + LIST_FRESH),
            read_at: Some(read_at),
            listing: Some(Ok(Arc::new(BTreeMap::from([(
                "x".to_owned(),
                json!("known"),
            )])))),
            flight: None,
        },
    );
    let until = Instant::now() + Duration::from_secs(5);
    manager.server_interceptor("guard", "x", until).await
}

#[tokio::test(start_paused = true)]
async fn a_list_stands_while_its_server_cannot_be_asked() {
    for age in [0, 120, 86_400] {
        assert_eq!(
            looked_up(Duration::from_secs(age), "").await,
            Ok(Some(json!("known"))),
            "{age}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_list_of_an_earlier_server_setup_is_dropped() {
    let found = looked_up(Duration::ZERO, "another command").await;
    assert!(found.is_err(), "{found:?}");
}
