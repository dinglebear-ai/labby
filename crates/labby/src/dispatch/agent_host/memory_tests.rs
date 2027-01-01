use std::sync::Arc;

use labby_agent_host::{OwnerId, Recaller as _};

use crate::access::AccessRuntime;
use crate::access::test_support::{add_eli, fixture, secure_tempdir};
use crate::dispatch::agent_host::automations::AdministratorGate;
use crate::dispatch::agent_host::automations::tests::auth;
use crate::dispatch::helpers::TestLabHomeGuard;
use crate::memory::Memory;

#[tokio::test]
async fn a_message_gets_the_facts_of_the_owner_of_its_chat() {
    let (accounts, store, _) = fixture().await;
    drop(store);
    let access = Arc::new(AccessRuntime::initialize(accounts.path().join("access.db")).await);
    add_eli(&access).await;
    let directory = secure_tempdir();
    let state = auth(&directory, &[]).await;
    for subject in ["owner-subject", "eli"] {
        state
            .store
            .upsert_verified_inbound_identity(
                "https://accounts.google.com",
                subject,
                &format!("{subject}@corp.example"),
                jiff::Timestamp::now().as_second(),
            )
            .await
            .unwrap();
    }
    let home = secure_tempdir();
    let _home = TestLabHomeGuard::set(home.path().canonicalize().unwrap());
    let memory = Memory::of_installation().unwrap();
    for (owner, fact) in [
        ("bootstrap-owner", "Atlas uses lane 3"),
        ("eli", "Atlas uses lane 8"),
    ] {
        memory.save(owner, fact.to_owned()).await.unwrap();
    }

    let recaller = AdministratorGate::new(access, Some(state), false).recaller();
    let recall = async |owner: &str| {
        recaller
            .recall(&OwnerId::new(owner), "Which lane for Atlas?")
            .await
    };
    assert_eq!(recall("owner-subject").await, ["Atlas uses lane 3"]);
    assert_eq!(recall("eli").await, ["Atlas uses lane 8"]);
    assert_eq!(recall("nobody").await, Vec::<String>::new());
    memory.settings("eli", Some(false)).await.unwrap();
    assert_eq!(recall("eli").await, Vec::<String>::new());
}
