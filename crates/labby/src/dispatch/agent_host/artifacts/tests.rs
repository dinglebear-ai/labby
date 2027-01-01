use super::*;
use crate::access::{AccessRuntime, BootstrapOwnerInput};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;

fn made(owner: &str, text: &str) -> MadeArtifact {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(text.as_bytes()).unwrap();
    file.rewind().unwrap();
    MadeArtifact {
        owner: OwnerId::new(owner),
        id: "artifact".into(),
        session: "ahp-session:/s".into(),
        chat: "ahp-chat:/c".into(),
        agent: "codex",
        title: "Report".into(),
        name: "report.html".into(),
        content_type: Some("text/html"),
        file,
        size: text.len() as u64,
    }
}

#[tokio::test]
async fn what_an_owners_agent_makes_is_in_their_stash_and_nobody_elses() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().canonicalize().unwrap();
    let access = Arc::new(AccessRuntime::initialize(root.join("access.db")).await);
    let identity = labby_auth::static_bearer_identity();
    access
        .bootstrap_owner(BootstrapOwnerInput::new(identity.clone(), "Local", "Default").unwrap())
        .await
        .unwrap();
    let principal = access.resolve_file_stash_principal(identity).await.unwrap();
    let stash = Arc::new(FileStashRuntime::initialize(root.join("stash")).await);
    let gate = AdministratorGate::new(Arc::clone(&access), None, true);
    assert!(gate.keeper().is_none());
    let keeper = gate.with_stash(Arc::clone(&stash)).keeper().unwrap();

    keeper.keep(made("static-bearer", "one")).await;
    keeper.keep(made("static-bearer", "two")).await;
    // Nothing here can name this one's Stash.
    keeper.keep(made("somebody", "three")).await;

    let service = FileStashService::new(Arc::clone(&stash), access, 50, 128);
    let files = service.list(&principal, None, None).await.unwrap().files;
    assert_eq!(files.len(), 1);
    assert!(files[0].agent_access);
    assert_eq!(files[0].folder, "agents/artifacts");
    let artifact = files[0].artifact.as_ref().unwrap();
    assert_eq!((artifact.version, artifact.agent.as_str()), (2, "codex"));
    let store = stash.store().await.unwrap();
    let all = store.committed_blob_keys(String::new(), 10).await.unwrap();
    assert_eq!(all.len(), 2);
    stash.shutdown().await;
}

#[test]
fn text_is_told_from_other_bytes_across_reads() {
    let long = "é".repeat(100_000);
    let odd = format!("a{long}");
    for (bytes, text) in [
        (long.as_bytes(), true),
        (odd.as_bytes(), true),
        (&odd.as_bytes()[..odd.len() - 1], false),
        (b"caf\xe9 au lait", false),
        (b"", true),
    ] {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.rewind().unwrap();
        let (_, hash, is_utf8) = digest(file).unwrap();
        assert_eq!(is_utf8, text);
        assert_eq!(hash, hex::encode(Sha256::digest(bytes)));
    }
}

#[test]
fn a_labby_without_a_stash_keeps_nothing() {
    let access = Arc::new(AccessRuntime::blocked_unavailable());
    let gate = AdministratorGate::new(access, None, true);
    let gate = gate.with_stash(Arc::new(FileStashRuntime::blocked()));
    assert!(gate.keeper().is_none());
}
