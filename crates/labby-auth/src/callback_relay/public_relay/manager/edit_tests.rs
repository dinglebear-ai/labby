use super::*;

fn id(machine_id: &str) -> MachineId {
    MachineId::parse(machine_id).unwrap()
}

fn entry(machine_id: &str, disabled: bool) -> PublicRelayEntry {
    PublicRelayEntry::new(
        id(machine_id),
        format!("http://100.99.0.1:38935/callback/{machine_id}"),
        Some("workstation".into()),
        disabled,
    )
}

async fn manager(dir: &tempfile::TempDir) -> PublicRelayRegistryManager {
    let store = PublicRelayRegistryStore::new(dir.path().join("registry.json"));
    PublicRelayRegistryManager::load(store).await.unwrap()
}

#[tokio::test]
async fn a_relay_nobody_set_up_is_not_configured_until_its_first_machine() {
    let dir = tempfile::tempdir().unwrap();
    let relay = manager(&dir).await;
    assert!(!relay.is_configured());

    relay.insert(entry("devhost", false)).await.unwrap();
    assert!(relay.is_configured());
    assert!(relay.resolve(&id("devhost")).await.is_ok());

    // An emptied registry is still one somebody set up.
    relay.remove(&id("devhost")).await.unwrap();
    assert!(relay.is_configured());
    assert!(manager(&dir).await.is_configured());
}

#[tokio::test]
async fn insert_never_replaces_a_machine() {
    let dir = tempfile::tempdir().unwrap();
    let relay = manager(&dir).await;
    relay.insert(entry("devhost", true)).await.unwrap();

    let error = relay.insert(entry("devhost", false)).await.unwrap_err();

    assert_eq!(error.kind(), "conflict");
    assert!(relay.entry(&id("devhost")).await.unwrap().disabled);
}

#[tokio::test]
async fn edit_changes_only_what_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let relay = manager(&dir).await;
    relay.insert(entry("devhost", true)).await.unwrap();
    let target = "http://100.99.0.2:38935/callback/devhost";

    relay
        .edit(&id("devhost"), Some(target.into()), None)
        .await
        .unwrap();
    let edited = relay.entry(&id("devhost")).await.unwrap();
    assert_eq!(edited.target_url(), target);
    assert_eq!(edited.description.as_deref(), Some("workstation"));
    assert!(edited.disabled, "an edit must not turn a machine on");

    relay.edit(&id("devhost"), None, Some(None)).await.unwrap();
    let edited = relay.entry(&id("devhost")).await.unwrap();
    assert_eq!(edited.target_url(), target);
    assert_eq!(edited.description, None);

    let unsafe_target = "http://127.0.0.1:38935/callback/devhost";
    assert!(
        relay
            .edit(&id("devhost"), Some(unsafe_target.into()), None)
            .await
            .is_err()
    );
    assert_eq!(
        relay.entry(&id("devhost")).await.unwrap().target_url(),
        target
    );
    assert_eq!(
        relay
            .edit(&id("other"), None, None)
            .await
            .unwrap_err()
            .kind(),
        "not_found"
    );
}

#[tokio::test]
async fn a_change_keeps_what_the_command_line_registered_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let relay = manager(&dir).await;
    relay.insert(entry("devhost", false)).await.unwrap();
    // The command line loads the file, changes it, and leaves.
    manager(&dir)
        .await
        .upsert(entry("laptop", false))
        .await
        .unwrap();

    relay.set_disabled(&id("devhost"), true).await.unwrap();

    assert_eq!(relay.count().await, 2);
    assert_eq!(manager(&dir).await.count().await, 2);
}

#[tokio::test]
async fn a_change_never_overwrites_a_registry_it_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    let relay = manager(&dir).await;
    relay.insert(entry("devhost", false)).await.unwrap();
    std::fs::write(relay.store().path(), "{not valid json").unwrap();

    assert!(relay.insert(entry("laptop", false)).await.is_err());

    assert_eq!(
        std::fs::read_to_string(relay.store().path()).unwrap(),
        "{not valid json"
    );
}
