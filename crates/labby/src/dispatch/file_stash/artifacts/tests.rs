use super::*;
use std::io::{Seek as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use tokio::io::AsyncReadExt as _;

struct Desk {
    person: FileStashService,
    agents: FileStashService,
    runtime: Arc<FileStashRuntime>,
    owner: PrincipalId,
    _temp: tempfile::TempDir,
}

async fn desk() -> Desk {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().canonicalize().unwrap().join("stash");
    let runtime = Arc::new(FileStashRuntime::initialize(root).await);
    runtime.wait_for_recovery().await;
    let access = Arc::new(AccessRuntime::blocked_unavailable());
    let person = FileStashService::new(Arc::clone(&runtime), access, 50, 128);
    Desk {
        agents: person.clone().for_agents(),
        person,
        runtime,
        owner: PrincipalId::for_test("owner"),
        _temp: temp,
    }
}

fn content_of(text: &str) -> ArtifactFile {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(text.as_bytes()).unwrap();
    file.rewind().unwrap();
    ArtifactFile {
        name: "report.md".into(),
        content_type: "text/markdown".into(),
        file,
        size: text.len() as u64,
    }
}

impl Desk {
    fn artifact(&self, text: &str) -> NewArtifact {
        NewArtifact {
            artifact_id: "one".into(),
            title: "Report".into(),
            agent: "claude".into(),
            session: "ahp-session:/s".into(),
            chat: "ahp-chat:/c".into(),
            digest: text.into(),
        }
    }

    async fn save(
        &self,
        text: &str,
        check: Result<(), ToolError>,
    ) -> Result<Option<String>, ToolError> {
        let (artifact, content) = (self.artifact(text), content_of(text));
        self.person
            .save_artifact(&self.owner, artifact, content, async { check })
            .await
    }

    async fn ask(
        &self,
        service: &FileStashService,
        action: &str,
        params: Value,
    ) -> Result<Value, ToolError> {
        let allowed = async { Ok::<_, ToolError>(()) };
        dispatch_with_final_check(service, &self.owner, "test", action, params, None, allowed).await
    }

    async fn read(&self, id: &str, version: Option<i64>) -> String {
        let opened = self.person.open_version(&self.owner, id, version, false);
        let (_, mut blob) = opened.await.unwrap();
        let mut text = String::new();
        blob.read_to_string(&mut text).await.unwrap();
        text
    }
}

#[tokio::test]
async fn agents_may_use_an_artifact_until_its_owner_turns_it_off() {
    let desk = desk().await;
    let id = desk.save("one", Ok(())).await.unwrap().unwrap();
    let file = json(&id);
    let seen = desk.ask(&desk.agents, "stash.list", serde_json::json!({}));
    let seen = seen.await.unwrap();
    assert_eq!(seen["files"][0]["agent_access"], true);
    assert_eq!(seen["files"][0]["folder"], "agents/artifacts");
    let mut off = file.clone();
    off["allowed"] = false.into();
    let off = desk.ask(&desk.person, "stash.set_agent_access", off).await;
    assert_eq!(off.unwrap()["agent_access"], false);
    // A new version stays off.
    desk.save("one and a half", Ok(())).await.unwrap();
    let uri = serde_json::json!({"uri": format!("stash://me/files/{id}")});
    let own = desk.ask(&desk.person, "stash.list", serde_json::json!({}));
    let own = own.await.unwrap();
    assert_eq!(own["files"][0]["agent_access"], false);
    assert_eq!(own["files"][0]["artifact"]["chat"], "ahp-chat:/c");

    for (action, listed) in [("stash.list", "files"), ("stash.folders", "folders")] {
        let seen = desk.ask(&desk.agents, action, serde_json::json!({}));
        assert_eq!(seen.await.unwrap()[listed], serde_json::json!([]));
    }
    let found = serde_json::json!({"query": "report"});
    let found = desk.ask(&desk.agents, "stash.search", found).await.unwrap();
    assert_eq!(found["files"], serde_json::json!([]));
    for (action, extra) in [
        ("stash.metadata", None),
        ("stash.versions", None),
        ("stash.view", None),
        ("stash.download_link", None),
        ("stash.delete", None),
        ("stash.grants.list", None),
        ("stash.move", Some(("folder", "x".into()))),
        ("stash.rename", Some(("display_name", "x".into()))),
        ("stash.set_agent_access", Some(("allowed", true.into()))),
    ] {
        let mut params = file.clone();
        if let Some((key, value)) = extra {
            params[key] = value;
        }
        let refused = desk.ask(&desk.agents, action, params).await.unwrap_err();
        assert_eq!(refused.kind(), "not_found", "{action}");
    }
    let refused = desk.ask(&desk.agents, "stash.read_text", uri.clone());
    assert_eq!(refused.await.unwrap_err().kind(), "not_found");

    for selector in ["file_ids", "folder"] {
        let value = match selector {
            "file_ids" => serde_json::json!([id]),
            _ => "agents/artifacts".into(),
        };
        let params = serde_json::json!({selector: value});
        let refused = desk.ask(&desk.agents, "stash.delete", params.clone());
        assert_eq!(refused.await.unwrap_err().kind(), "not_found");
        // Nobody is asked about it either.
        let asked = desk.agents.delete_question(&desk.owner, params);
        assert_eq!(asked.await.unwrap_err().kind(), "not_found");
    }
    let asked = desk.agents.share_question(&desk.owner, file.clone(), "Eli");
    assert_eq!(asked.await.unwrap_err().kind(), "not_found");

    let mut on = file.clone();
    on["allowed"] = true.into();
    let on = desk.ask(&desk.person, "stash.set_agent_access", on).await;
    assert_eq!(on.unwrap()["agent_access"], true);
    // A new version stays on.
    desk.save("two", Ok(())).await.unwrap();
    let read = desk.ask(&desk.agents, "stash.read_text", uri).await;
    assert_eq!(read.unwrap()["content"], "two");
    desk.runtime.shutdown().await;
}

fn json(id: &str) -> Value {
    serde_json::json!({"file_id": id})
}

#[tokio::test]
async fn a_new_version_keeps_what_its_owner_changed() {
    let desk = desk().await;
    let id = desk.save("one", Ok(())).await.unwrap().unwrap();
    desk.person
        .rename(&desk.owner, &id, "mine.md")
        .await
        .unwrap();
    desk.person
        .move_file(&desk.owner, &id, "kept")
        .await
        .unwrap();
    assert_eq!(desk.save("two", Ok(())).await.unwrap(), Some(id.clone()));
    // The same content again is no version.
    assert_eq!(desk.save("two", Ok(())).await.unwrap(), None);
    let file = desk.person.metadata(&desk.owner, &id).await.unwrap();
    assert_eq!(
        (file.folder.as_str(), file.display_name.as_str()),
        ("kept", "mine.md")
    );
    assert_eq!(desk.read(&id, None).await, "two");
    assert_eq!(desk.read(&id, Some(1)).await, "one");
    let gone = desk.person.open_version(&desk.owner, &id, Some(3), false);
    assert_eq!(gone.await.err().unwrap().kind(), "not_found");
    let versions = desk.person.versions(&desk.owner, &id).await.unwrap();
    assert_eq!(versions.len(), 2);

    // The chat finds its item by the artifact's ID, and nobody else does.
    let by_id = serde_json::json!({"artifact_id": "one"});
    let found = desk.ask(&desk.person, "stash.list", by_id.clone()).await;
    assert_eq!(found.unwrap()["files"][0]["file_id"], id);
    let other = PrincipalId::for_test("other");
    let found = dispatch_for_principal(&desk.person, &other, "test", "stash.list", by_id, None);
    assert_eq!(found.await.unwrap()["files"], serde_json::json!([]));
    desk.runtime.shutdown().await;
}

#[tokio::test]
async fn an_owner_who_may_no_longer_save_leaves_nothing_behind() {
    let desk = desk().await;
    let refused = desk.save("one", Err(service_error("not_found", "gone")));
    assert_eq!(refused.await.unwrap_err().kind(), "not_found");
    let stats = desk.person.stats(&desk.owner).await.unwrap();
    assert_eq!((stats.owned_file_count, stats.owned_reserved_bytes), (0, 0));
    desk.runtime.shutdown().await;
}

#[tokio::test]
async fn a_title_follows_only_for_an_owner_who_may_still_save() {
    let desk = desk().await;
    let id = desk.save("one", Ok(())).await.unwrap().unwrap();
    let store = desk.runtime.store().await.unwrap();
    let title = async || {
        let owner = desk.owner.as_str().to_owned();
        let file = store.authorized_file(owner, id.clone()).await.unwrap();
        file.artifact.unwrap().title
    };
    let mut renamed = desk.artifact("one");
    renamed.title = "Other".into();
    let save = async |check: Result<(), ToolError>| {
        let content = content_of("one");
        let check = async { check };
        let saved = desk
            .person
            .save_artifact(&desk.owner, renamed.clone(), content, check);
        saved.await
    };
    let refused = save(Err(service_error("not_found", "gone"))).await;
    assert_eq!(refused.unwrap_err().kind(), "not_found");
    assert_eq!(title().await, "Report");
    assert_eq!(save(Ok(())).await.unwrap(), None);
    assert_eq!(title().await, "Other");
    desk.runtime.shutdown().await;
}

#[tokio::test]
async fn a_text_is_never_read_on_into_another_version() {
    let desk = desk().await;
    let long = "a".repeat(40_000);
    let id = desk.save(&long, Ok(())).await.unwrap().unwrap();
    let uri = format!("stash://me/files/{id}");
    let page = desk
        .person
        .read_text(&desk.owner, &uri, None)
        .await
        .unwrap();
    let cursor = page.next_cursor.unwrap();
    let next = desk.person.read_text(&desk.owner, &uri, Some(&cursor));
    assert!(next.await.unwrap().next_cursor.is_some());
    desk.save(&"b".repeat(40_000), Ok(())).await.unwrap();
    let next = desk.person.read_text(&desk.owner, &uri, Some(&cursor));
    assert_eq!(next.await.err().unwrap().kind(), "conflict");
    desk.runtime.shutdown().await;
}

#[tokio::test]
async fn the_owner_gives_an_artifact_a_new_version_and_its_agent_the_one_after() {
    let desk = desk().await;
    let id = desk.save("one", Ok(())).await.unwrap().unwrap();
    let mine = |text: &str| {
        serde_json::json!({
            "filename": "report.md", "folder": "agents/artifacts", "content": text, "expires_in_seconds": 3600
        })
    };
    let saved = desk.ask(&desk.person, "stash.save_text", mine("mine"));
    let saved = saved.await.unwrap();
    assert_eq!(saved["file_id"], id.as_str());
    assert_eq!(saved["agent_access"], true);
    assert_eq!(saved["artifact"]["version"], 2);
    assert_eq!(saved["artifact"]["title"], "Report");
    assert!(saved["expires_at"].is_null(), "an artifact never expires");

    // A save that loses its authority leaves the version there was.
    let deny = async { Err::<(), _>(service_error("not_found", "authority revoked")) };
    dispatch_with_final_check(
        &desk.person,
        &desk.owner,
        "test",
        "stash.save_text",
        mine("refused"),
        None,
        deny,
    )
    .await
    .unwrap_err();
    assert_eq!(desk.read(&id, None).await, "mine");
    let now = desk.ask(&desk.person, "stash.metadata", json(&id));
    assert_eq!(now.await.unwrap()["artifact"]["version"], 2);

    // The same content as before is new again, after what the owner wrote.
    assert_eq!(desk.save("one", Ok(())).await.unwrap(), Some(id.clone()));
    let versions = desk.ask(&desk.person, "stash.versions", json(&id));
    let versions = versions.await.unwrap();
    let numbers: Vec<_> = versions.as_array().unwrap().iter().collect();
    let numbers: Vec<_> = numbers.iter().map(|it| it["version"].as_i64()).collect();
    assert_eq!(numbers, [Some(3), Some(2), Some(1)]);
    for (version, text) in [(None, "one"), (Some(2), "mine"), (Some(1), "one")] {
        assert_eq!(desk.read(&id, version).await, text);
    }

    // An agent may read what is on, and still not write over it.
    let mut on = json(&id);
    on["allowed"] = true.into();
    let turned = desk.ask(&desk.person, "stash.set_agent_access", on);
    turned.await.unwrap();
    let refused = desk.ask(&desk.agents, "stash.save_text", mine("theirs"));
    assert_eq!(refused.await.unwrap_err().kind(), "conflict");
    desk.runtime.shutdown().await;
}

#[tokio::test]
async fn an_agent_deletes_only_what_it_sees_in_a_folder() {
    let desk = desk().await;
    let folder = "agents/artifacts";
    let off = desk.save("one", Ok(())).await.unwrap().unwrap();
    let mut turn_off = json(&off);
    turn_off["allowed"] = false.into();
    desk.ask(&desk.person, "stash.set_agent_access", turn_off)
        .await
        .unwrap();
    desk.save("two", Ok(())).await.unwrap();
    let seen = desk
        .person
        .save_text(&desk.owner, "notes.md", "seen", None, Some(folder))
        .await
        .unwrap();
    let params = serde_json::json!({"folder": folder});
    let asked = desk
        .agents
        .delete_question(&desk.owner, params.clone())
        .await
        .unwrap();
    assert_eq!(asked.params["file_ids"], serde_json::json!([seen.file_id]));
    let deleted = desk.ask(&desk.agents, "stash.delete", params.clone()).await;
    assert_eq!(deleted.unwrap()["deleted_count"], 1);
    desk.person.metadata(&desk.owner, &off).await.unwrap();
    // One file, whatever number of versions goes with it.
    let deleted = desk.ask(&desk.person, "stash.delete", params).await;
    assert_eq!(deleted.unwrap()["deleted_count"], 1);
    let stats = desk.person.stats(&desk.owner).await.unwrap();
    assert_eq!((stats.owned_file_count, stats.quota_used_bytes), (0, 0));
    desk.runtime.shutdown().await;
}

#[tokio::test]
async fn turning_a_file_off_ends_its_unused_download_links() {
    let desk = desk().await;
    let owner = desk.owner.as_str().to_owned();
    let file = desk
        .person
        .save_text(&desk.owner, "notes.md", "text", None, None)
        .await
        .unwrap();
    let store = desk.runtime.store().await.unwrap();
    let token = store
        .create_link(crate::file_stash::StashLink {
            owner_principal_id: owner,
            target: crate::file_stash::LinkTarget::Download {
                file_id: file.file_id.clone(),
            },
            expires_at: i64::MAX,
        })
        .await
        .unwrap();
    for (allowed, works) in [(true, true), (false, false)] {
        let mut params = json(&file.file_id);
        params["allowed"] = allowed.into();
        desk.ask(&desk.person, "stash.set_agent_access", params)
            .await
            .unwrap();
        assert_eq!(store.find_link(&token).await.is_ok(), works);
    }
    desk.runtime.shutdown().await;
}

#[tokio::test]
async fn a_loadout_that_lists_its_files_has_those_and_no_others() {
    let desk = desk().await;
    let mut ids = Vec::new();
    for name in ["held.md", "other.md", "off.md"] {
        let params = serde_json::json!({"filename": name, "content": "words", "folder": "f"});
        let saved = desk.ask(&desk.person, "stash.save_text", params).await;
        ids.push(saved.unwrap()["file_id"].as_str().unwrap().to_owned());
    }
    let mut off = json(&ids[2]);
    off["allowed"] = false.into();
    let off = desk.ask(&desk.person, "stash.set_agent_access", off).await;
    off.unwrap();
    // Listing a file that is off does not turn it on.
    let list = [ids[0].clone(), ids[2].clone()].into();
    let held = desk.person.clone().holding_only(&list);
    for (action, params) in [
        ("stash.list", serde_json::json!({})),
        ("stash.list", serde_json::json!({"folder": "f"})),
        ("stash.search", serde_json::json!({"query": "md"})),
    ] {
        let seen = desk.ask(&held, action, params).await.unwrap();
        let seen = seen["files"].as_array().unwrap().clone();
        assert_eq!(seen.len(), 1, "{action}");
        assert_eq!(seen[0]["file_id"], ids[0]);
    }
    let folders = desk.ask(&held, "stash.folders", serde_json::json!({}));
    assert_eq!(folders.await.unwrap()["folders"][0]["file_count"], 1);
    for id in &ids {
        for (action, extra) in [
            ("stash.metadata", None),
            ("stash.versions", None),
            ("stash.download_link", None),
            ("stash.rename", Some(("display_name", "x.md".into()))),
            ("stash.set_agent_access", Some(("allowed", true.into()))),
        ] {
            let mut params = json(id);
            if let Some((key, value)) = extra {
                params[key] = value;
            }
            let answer = desk.ask(&held, action, params).await;
            // This desk has no public address, so a link fails for another reason.
            let missing = answer.is_err_and(|error| error.kind() == "not_found");
            assert_eq!(missing, *id != ids[0], "{action}");
        }
        let opened = held.open_download(&desk.owner, id, true).await;
        assert_eq!(opened.is_ok(), *id == ids[0]);
    }
    let folder = desk.ask(&held, "stash.delete", json(&ids[1]));
    assert_eq!(folder.await.unwrap_err().kind(), "not_found");
    for action in [
        "stash.save_text",
        "stash.save_file",
        "stash.upload_link",
        "stash.watch",
    ] {
        assert_eq!(held.check_loadout(action).unwrap_err().kind(), "forbidden");
        assert!(desk.agents.check_loadout(action).is_ok());
    }
    assert!(held.check_loadout("stash.rename").is_ok());
    let none = desk.person.clone().holding_only(&Default::default());
    let seen = desk.ask(&none, "stash.list", serde_json::json!({}));
    assert_eq!(seen.await.unwrap()["files"], serde_json::json!([]));
    desk.runtime.shutdown().await;
}
