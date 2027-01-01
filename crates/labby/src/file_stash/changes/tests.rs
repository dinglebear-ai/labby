use std::os::unix::fs::PermissionsExt as _;

use tokio::sync::broadcast::Receiver;

use super::*;
use crate::file_stash::store::{FileStashStore, UploadKind, UploadLimits};
use crate::file_stash::{FileStashRuntime, MetadataMutation, NewArtifact, UploadMetadata};

struct Stash {
    store: FileStashStore,
    changes: Receiver<StashTold>,
    _runtime: FileStashRuntime,
    _temp: tempfile::TempDir,
}

async fn stash() -> Stash {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().canonicalize().unwrap().join("stash");
    let runtime = FileStashRuntime::initialize(root).await;
    runtime.wait_for_recovery().await;
    Stash {
        store: runtime.store().await.unwrap(),
        changes: runtime.changes().listen(),
        _runtime: runtime,
        _temp: temp,
    }
}

fn change(file_id: &str, relisted: bool, agents: bool, readers: &[&str]) -> StashChange {
    StashChange {
        file_id: file_id.into(),
        relisted,
        agents,
        readers: readers.iter().map(|&reader| reader.into()).collect(),
        ..StashChange::default()
    }
}

impl Stash {
    /// Save `name` of the owner, over an existing file of that name if any.
    async fn save(&self, name: &str, artifact: Option<&str>) -> String {
        let limits = UploadLimits {
            principal_quota: 1_000_000,
            instance_quota: 1_000_000,
            file_overhead: 0,
            max_live_files: None,
            max_instance_live_files: None,
            disk: None,
        };
        let kind = if artifact.is_some() {
            UploadKind::New
        } else {
            UploadKind::Replace(Reader::Person)
        };
        let upload = self
            .store
            .reserve_upload_within(
                "owner".into(),
                name.into(),
                name.into(),
                1,
                i64::MAX,
                limits,
                kind,
            )
            .await
            .unwrap()
            .upload_id;
        if let Some(title) = artifact {
            let new = artifact_named(title);
            self.store
                .set_upload_artifact(upload.clone(), "text/html".into(), new)
                .await
                .unwrap();
        } else {
            let metadata = UploadMetadata {
                content_type: "text/plain".into(),
                ..UploadMetadata::default()
            };
            self.store
                .set_upload_metadata(upload.clone(), metadata)
                .await
                .unwrap();
        }
        self.store
            .mark_blob_published(upload.clone())
            .await
            .unwrap();
        self.store.commit_upload(upload).await.unwrap()
    }

    async fn mutate(&self, file: &str, mutation: MetadataMutation, allowed: bool) {
        let gate = move || if allowed { Ok(()) } else { Err(()) };
        let done = self
            .store
            .mutate_metadata_checked("owner".into(), file.into(), Reader::Person, mutation, gate)
            .await
            .unwrap();
        assert_eq!(done.is_ok(), allowed);
    }

    /// Everything told so far, without where the files are.
    fn told(&mut self) -> Vec<StashChange> {
        let mut told = self.told_with_places();
        for change in &mut told {
            (change.owner, change.places) = Default::default();
        }
        told
    }

    fn told_with_places(&mut self) -> Vec<StashChange> {
        let mut told = Vec::new();
        while let Ok(change) = self.changes.try_recv() {
            told.push((*change.expect("one change")).clone());
        }
        told
    }
}

fn artifact_named(title: &str) -> NewArtifact {
    NewArtifact {
        artifact_id: "one".into(),
        title: title.into(),
        agent: "claude".into(),
        session: "s".into(),
        chat: "c".into(),
        digest: "same".into(),
    }
}

#[tokio::test]
async fn every_way_to_change_a_file_is_told_once() {
    let mut stash = stash().await;
    let id = stash.save("a.txt", None).await;
    assert_eq!(stash.told(), [change(&id, true, true, &["owner"])]);

    // Its content alone: lists name the same file.
    assert_eq!(stash.save("a.txt", None).await, id);
    assert_eq!(stash.told(), [change(&id, false, true, &["owner"])]);
    stash
        .mutate(&id, MetadataMutation::RestoreVersion { version: 1 }, true)
        .await;
    assert_eq!(stash.told(), [change(&id, false, true, &["owner"])]);

    let rename = |name: &str| MetadataMutation::Rename {
        display_name: name.into(),
        collision_key: name.into(),
    };
    stash.mutate(&id, rename("b.txt"), true).await;
    assert_eq!(stash.told(), [change(&id, true, true, &["owner"])]);
    stash
        .mutate(
            &id,
            MetadataMutation::Move {
                folder: "work".into(),
            },
            true,
        )
        .await;
    assert_eq!(stash.told(), [change(&id, true, true, &["owner"])]);

    // Turned off, an agent that could read it until now still hears that.
    for (allowed, agents) in [(false, true), (false, false), (true, true)] {
        stash
            .mutate(&id, MetadataMutation::SetAgentAccess { allowed }, true)
            .await;
        let told = stash.told();
        if agents {
            assert_eq!(told, [change(&id, true, true, &["owner"])]);
        } else {
            assert_eq!(told, [], "nothing is different");
        }
    }

    stash.store.expire_file_now(id.clone()).await;
    stash.store.delete_expired(10).await.unwrap();
    assert_eq!(stash.told(), [change(&id, true, true, &["owner"])]);
}

#[tokio::test]
async fn a_change_says_where_the_file_was_and_is() {
    let mut stash = stash().await;
    let id = stash.save("a.txt", None).await;
    let place = |folder: &str, name: &str| (folder.to_owned(), name.to_owned());
    let places = async |stash: &mut Stash, who: &str| {
        let [change] = &stash.told_with_places()[..] else {
            panic!("expected one change");
        };
        (change.places_of(who).to_vec(), change.shared_with(who))
    };
    assert_eq!(
        places(&mut stash, "owner").await,
        (vec![place("", "a.txt")], false)
    );
    let to = MetadataMutation::Move {
        folder: "work/now".into(),
    };
    stash.mutate(&id, to, true).await;
    let both = vec![place("", "a.txt"), place("work/now", "a.txt")];
    assert_eq!(places(&mut stash, "owner").await, (both, false));
    let grant = stash
        .store
        .create_grant("owner".into(), id.clone(), "reader".into())
        .await;
    grant.unwrap();
    assert_eq!(places(&mut stash, "reader").await, (vec![], true));
    // Whom a file is shared with learns nothing of its owner's folders.
    let back = MetadataMutation::Move {
        folder: String::new(),
    };
    stash.mutate(&id, back, true).await;
    assert_eq!(places(&mut stash, "reader").await, (vec![], true));
    stash
        .store
        .delete_file("owner".into(), id.clone())
        .await
        .unwrap();
    assert_eq!(
        places(&mut stash, "owner").await,
        (vec![place("", "a.txt")], false)
    );
}

#[tokio::test]
async fn a_change_that_is_not_made_is_not_told() {
    let mut stash = stash().await;
    let id = stash.save("a.txt", None).await;
    stash.told();
    stash
        .mutate(
            &id,
            MetadataMutation::Move {
                folder: "work".into(),
            },
            false,
        )
        .await;
    let refused = stash
        .store
        .delete_files_checked("owner".into(), vec![(id, None)], Reader::Person, || {
            Err::<(), _>(())
        })
        .await
        .unwrap();
    assert!(refused.is_err());
    assert_eq!(stash.told(), []);
    // And it does not come with the next one.
    let other = stash.save("b.txt", None).await;
    assert_eq!(stash.told(), [change(&other, true, true, &["owner"])]);
}

#[tokio::test]
async fn whoever_a_file_is_shared_with_is_told_until_it_is_not() {
    let mut stash = stash().await;
    let id = stash.save("a.txt", None).await;
    stash.told();
    let share = async |stash: &Stash| {
        stash
            .store
            .create_grant("owner".into(), id.clone(), "reader".into())
            .await
            .unwrap()
            .grant_id
    };
    let grant = share(&stash).await;
    // What someone else can see is no business of others.
    assert_eq!(stash.told(), [change(&id, true, true, &["reader"])]);
    stash.save("a.txt", None).await;
    assert_eq!(
        stash.told(),
        [change(&id, false, true, &["owner", "reader"])]
    );
    stash
        .store
        .revoke_grant("owner".into(), id.clone(), grant)
        .await
        .unwrap();
    assert_eq!(stash.told(), [change(&id, true, true, &["reader"])]);
    stash.save("a.txt", None).await;
    assert_eq!(stash.told(), [change(&id, false, true, &["owner"])]);

    share(&stash).await;
    stash.told();
    stash
        .store
        .delete_file("owner".into(), id.clone())
        .await
        .unwrap();
    assert_eq!(
        stash.told(),
        [change(&id, true, true, &["owner", "reader"])]
    );
}

#[tokio::test]
async fn an_artifact_is_told_for_agents_until_its_owner_turns_it_off() {
    let mut stash = stash().await;
    let id = stash.save("page.html", Some("Page")).await;
    assert_eq!(stash.told(), [change(&id, true, true, &["owner"])]);
    stash
        .store
        .retitle_artifact("owner".into(), artifact_named("Page"))
        .await
        .unwrap();
    assert_eq!(stash.told(), []);
    stash
        .store
        .retitle_artifact("owner".into(), artifact_named("Better page"))
        .await
        .unwrap();
    assert_eq!(stash.told(), [change(&id, true, true, &["owner"])]);

    let off = MetadataMutation::SetAgentAccess { allowed: false };
    stash.mutate(&id, off, true).await;
    stash.told();
    stash
        .store
        .retitle_artifact("owner".into(), artifact_named("Best page"))
        .await
        .unwrap();
    assert_eq!(stash.told(), [change(&id, true, false, &["owner"])]);

    let off = change(&id, true, false, &["owner"]);
    assert!(off.concerns("owner", &Reader::Person));
    assert!(!off.concerns("owner", &Reader::Agent));
    assert!(!off.concerns("other", &Reader::Person));
    let on = change(&id, true, true, &["owner"]);
    assert!(on.concerns("owner", &Reader::Agent));
    let listed = std::collections::BTreeSet::from([id]);
    assert!(on.concerns("owner", &Reader::loadout(&listed)));
    assert!(!off.concerns("owner", &Reader::loadout(&listed)));
    assert!(!on.concerns("owner", &Reader::loadout(&Default::default())));
}

#[tokio::test]
async fn who_listens_before_the_stash_is_ready_is_told_when_it_is() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().canonicalize().unwrap().join("stash");
    // Nothing else runs on this thread until it waits, so recovery has not begun.
    let runtime = FileStashRuntime::initialize(root).await;
    let mut changes = runtime.changes().listen();
    runtime.wait_for_recovery().await;
    let told = tokio::time::timeout(std::time::Duration::from_secs(5), changes.recv()).await;
    assert_eq!(told.unwrap().unwrap(), None);
}
