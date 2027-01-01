//! The Stash as a filesystem: addresses, listing, search, and writes that are
//! refused when the file changed.

use super::*;
use std::collections::BTreeSet;

struct Desk {
    person: FileStashService,
    agents: FileStashService,
    owner: PrincipalId,
    _temp: tempfile::TempDir,
}

async fn desk(page: usize) -> Desk {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = Arc::new(FileStashRuntime::initialize(temp.path().join("stash")).await);
    runtime.wait_for_recovery().await;
    let access = Arc::new(AccessRuntime::blocked_unavailable());
    let person = FileStashService::new(runtime, access, page, 128);
    Desk {
        agents: person.clone().for_agents(),
        person,
        owner: PrincipalId::for_test("owner"),
        _temp: temp,
    }
}

fn text(text: &str) -> NewContents {
    NewContents {
        bytes: text.into(),
        content_type: None,
        text: true,
    }
}

async fn allowed() -> Result<(), ToolError> {
    Ok(())
}

impl Desk {
    async fn write(
        &self,
        uri: &str,
        contents: NewContents,
        precondition: Precondition,
    ) -> OpResult<WrittenResource> {
        self.agents
            .write_resource(
                &self.owner,
                uri,
                contents,
                precondition,
                Some("test".into()),
                allowed(),
            )
            .await
    }

    async fn create(&self, path: &str, content: &str) -> WrittenResource {
        self.write(
            &format!("stash://me/tree/{path}"),
            text(content),
            Precondition::Absent,
        )
        .await
        .unwrap()
    }

    /// As a person, through the ordinary door.
    async fn act(&self, action: &str, params: Value) -> Value {
        let act = dispatch_with_final_check(
            &self.person,
            &self.owner,
            "test",
            action,
            params,
            None,
            allowed(),
        );
        act.await.unwrap()
    }

    async fn hide(&self, file: &WrittenResource) {
        let id = id_of(file);
        self.act(
            "stash.set_agent_access",
            serde_json::json!({"file_id": id, "allowed": false}),
        )
        .await;
    }

    async fn content(&self, uri: &str) -> String {
        let target = ResourceTarget::parse(uri).unwrap();
        let id = self
            .person
            .resource_file_id(&self.owner, &target)
            .await
            .unwrap();
        let (_, mut blob) = self
            .person
            .open_download(&self.owner, &id, false)
            .await
            .unwrap();
        let mut text = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut blob, &mut text)
            .await
            .unwrap();
        text
    }

    async fn listed(&self, service: &FileStashService, uri: &str) -> Vec<String> {
        let mut cursor = None;
        let mut uris = Vec::new();
        loop {
            let page = service
                .list_resources_in(&self.owner, uri, cursor.as_deref())
                .await
                .unwrap();
            uris.extend(page.entries.into_iter().map(|entry| entry.uri));
            cursor = page.next_cursor;
            if cursor.is_none() {
                return uris;
            }
        }
    }

    async fn found(
        &self,
        service: &FileStashService,
        uri: &str,
        glob: Option<&str>,
        query: Option<&str>,
    ) -> Vec<String> {
        let mut request = SearchRequest {
            glob: glob.map(str::to_owned),
            query: query.map(str::to_owned),
            cursor: None,
        };
        let mut uris = Vec::new();
        loop {
            let page = service
                .search_resources(&self.owner, uri, &request)
                .await
                .unwrap();
            uris.extend(page.entries.into_iter().map(|entry| entry.uri));
            request.cursor = page.next_cursor;
            if request.cursor.is_none() {
                return uris;
            }
        }
    }
}

fn id_of(file: &WrittenResource) -> String {
    let uri = &file.entry.file.as_ref().unwrap().file_uri;
    uri.strip_prefix(FILES_PREFIX).unwrap().to_owned()
}

#[test]
fn addresses_are_read_strictly() {
    for (uri, target) in [
        ("stash://me", ResourceTarget::Root),
        ("stash://me/tree", ResourceTarget::Tree(String::new())),
        ("stash://me/shared", ResourceTarget::Shared),
        (
            "stash://me/tree/a%20b/c.md",
            ResourceTarget::Tree("a b/c.md".into()),
        ),
    ] {
        assert_eq!(ResourceTarget::parse(uri).unwrap(), target);
    }
    for uri in [
        "stash://you/tree/a",
        "stash://me/",
        "stash://me/tree/",
        "stash://me/tree//a",
        "stash://me/tree/../a",
        "stash://me/tree/%2e%2e/a",
        "stash://me/tree/a%2Fb",
        "stash://me/tree/a%00",
        "stash://me/tree/%ff",
        "stash://me/treehouse",
        "stash://me/shared/a",
        "stash://me/files/nope",
        "file:///etc/passwd",
    ] {
        assert!(
            matches!(ResourceTarget::parse(uri), Err(ResourceOpError::InvalidUri)),
            "{uri}"
        );
    }
    let odd = "ä #?%&/b c.md";
    assert_eq!(
        ResourceTarget::parse(&tree_uri(odd)).unwrap(),
        ResourceTarget::Tree(odd.into())
    );
}

/// Conformance scenarios RO-CONFLICT-1 to 3: a stale write, a second create
/// and a stale delete each change nothing and name the current revision.
#[tokio::test]
async fn a_write_is_refused_when_the_file_changed() {
    let desk = desk(50).await;
    let uri = "stash://me/tree/notes/plan.md";
    let first = desk.create("notes/plan.md", "one").await;
    assert_eq!(first.previous, None);
    let stat = desk.agents.stat_resource(&desk.owner, uri).await.unwrap();
    assert_eq!(stat.revision.as_ref(), Some(&first.revision));
    assert_eq!(stat.file.unwrap().content_type, "text/markdown");

    let second = desk
        .write(
            uri,
            text("two"),
            Precondition::Revision(first.revision.clone()),
        )
        .await
        .unwrap();
    assert_eq!(second.previous.as_ref(), Some(&first.revision));
    assert_ne!(second.revision, first.revision);
    assert_eq!(id_of(&second), id_of(&first), "the same file");

    let stale = desk
        .write(
            uri,
            text("lost"),
            Precondition::Revision(first.revision.clone()),
        )
        .await;
    assert!(matches!(
        stale,
        Err(ResourceOpError::RevisionMismatch { current }) if current == second.revision
    ));
    let again = desk.write(uri, text("lost"), Precondition::Absent).await;
    assert!(matches!(
        again,
        Err(ResourceOpError::AlreadyExists { current }) if current == second.revision
    ));
    let delete = desk
        .agents
        .delete_resource(&desk.owner, uri, &first.revision)
        .await;
    assert!(matches!(
        delete,
        Err(ResourceOpError::RevisionMismatch { current }) if current == second.revision
    ));
    assert_eq!(desk.content(uri).await, "two");

    // The same bytes are a new state too, so the old revision does not fit.
    let third = desk
        .write(
            uri,
            text("one"),
            Precondition::Revision(second.revision.clone()),
        )
        .await
        .unwrap();
    assert!(![first.revision, second.revision].contains(&third.revision));
    let gone = desk
        .write(
            "stash://me/tree/notes/none.md",
            text("x"),
            Precondition::Revision(third.revision),
        )
        .await;
    assert!(matches!(gone, Err(ResourceOpError::NotFound)));
}

/// A save through the ordinary `stash` tool counts as a change too.
#[tokio::test]
async fn saves_by_other_doors_change_the_revision() {
    let desk = desk(50).await;
    let first = desk.create("plan.md", "one").await;
    desk.act(
        "stash.save_text",
        serde_json::json!({"filename": "plan.md", "content": "two", "replace": true}),
    )
    .await;
    let uri = first.entry.file.unwrap().file_uri;
    let stale = desk
        .write(&uri, text("lost"), Precondition::Revision(first.revision))
        .await;
    assert!(matches!(
        stale,
        Err(ResourceOpError::RevisionMismatch { .. })
    ));
    assert_eq!(desk.content(&uri).await, "two");
}

#[tokio::test]
async fn of_writers_racing_from_one_revision_only_one_wins() {
    let desk = desk(50).await;
    let uri = "stash://me/tree/race.md";
    let first = desk.create("race.md", "start").await;
    let tries = (0..6).map(|n| {
        desk.write(
            uri,
            NewContents {
                bytes: format!("writer {n}").into(),
                content_type: None,
                text: true,
            },
            Precondition::Revision(first.revision.clone()),
        )
    });
    let results = futures::future::join_all(tries).await;
    let won: Vec<_> = results.iter().filter_map(|one| one.as_ref().ok()).collect();
    assert_eq!(won.len(), 1, "{results:?}");
    let winner = results.iter().position(Result::is_ok).unwrap();
    assert_eq!(desk.content(uri).await, format!("writer {winner}"));

    let creates =
        (0..4).map(|_| desk.write("stash://me/tree/new.md", text("x"), Precondition::Absent));
    let made = futures::future::join_all(creates).await;
    assert_eq!(made.iter().filter(|one| one.is_ok()).count(), 1, "{made:?}");
}

/// A write whose caller lost their rights by the end is taken back.
#[tokio::test]
async fn a_write_without_authority_at_the_end_leaves_the_file_as_it_was() {
    let desk = desk(50).await;
    let uri = "stash://me/tree/plan.md";
    let first = desk.create("plan.md", "one").await;
    let denied = async { Err::<(), _>(service_error("not_found", "authority revoked")) };
    let refused = desk
        .agents
        .write_resource(
            &desk.owner,
            uri,
            text("two"),
            Precondition::Revision(first.revision.clone()),
            None,
            denied,
        )
        .await;
    assert!(refused.is_err());
    assert_eq!(desk.content(uri).await, "one");
}

#[tokio::test]
async fn folders_list_their_direct_children_in_pages() {
    let desk = desk(2).await;
    for path in [
        "a/one.md",
        "a/b/two.md",
        "a/b/c/three.md",
        "b.md",
        "x y/#1.md",
    ] {
        desk.create(path, "text").await;
    }
    // A name can be both a file's and a folder's; the file is then listed by ID.
    let shadowed = desk
        .act(
            "stash.save_text",
            serde_json::json!({"filename": "a", "content": "file", "folder": ""}),
        )
        .await;
    let agents = &desk.agents;
    assert_eq!(
        desk.listed(agents, "stash://me").await,
        ["stash://me/tree", "stash://me/shared"]
    );
    assert_eq!(
        desk.listed(agents, "stash://me/tree").await,
        [
            "stash://me/tree/a",
            "stash://me/tree/x%20y",
            shadowed["uri"].as_str().unwrap(),
            "stash://me/tree/b.md",
        ]
    );
    assert_eq!(
        desk.listed(agents, "stash://me/tree/a").await,
        ["stash://me/tree/a/b", "stash://me/tree/a/one.md"]
    );
    assert_eq!(
        desk.listed(agents, "stash://me/tree/x%20y").await,
        ["stash://me/tree/x%20y/%231.md"]
    );
    let list = async |uri: &str, cursor: Option<&str>| {
        agents.list_resources_in(&desk.owner, uri, cursor).await
    };
    assert!(matches!(
        list("stash://me/tree/b.md", None).await,
        Err(ResourceOpError::InvalidUri)
    ));
    assert!(matches!(
        list("stash://me/tree/none", None).await,
        Err(ResourceOpError::NotFound)
    ));
    let cursor = list("stash://me/tree", None).await.unwrap().next_cursor;
    assert!(matches!(
        list("stash://me/tree/a", cursor.as_deref()).await,
        Err(ResourceOpError::InvalidParams(_))
    ));
}

#[tokio::test]
async fn a_folder_changes_when_its_children_do() {
    let desk = desk(50).await;
    desk.create("a/one.md", "1").await;
    let revision = async || {
        let stat = desk.agents.stat_resource(&desk.owner, "stash://me/tree/a");
        stat.await.unwrap().revision.unwrap()
    };
    let before = revision().await;
    assert_eq!(before, revision().await);
    desk.create("a/two.md", "2").await;
    assert_ne!(before, revision().await);
}

#[tokio::test]
async fn search_matches_paths_and_text() {
    let desk = desk(1).await;
    desk.create("docs/plan.md", "ship the walrus").await;
    desk.create("docs/old/plan.md", "nothing here").await;
    desk.create("docs/data.json", "{\"a\": 1}").await;
    desk.create("other.md", "another walrus").await;
    let agents = &desk.agents;
    let root = "stash://me/tree";
    let docs = "stash://me/tree/docs";
    assert_eq!(
        desk.found(agents, root, Some("**/*.md"), None).await,
        [
            "stash://me/tree/docs/old/plan.md",
            "stash://me/tree/docs/plan.md",
            "stash://me/tree/other.md"
        ]
    );
    assert_eq!(
        desk.found(agents, docs, Some("*.md"), None).await,
        ["stash://me/tree/docs/plan.md"]
    );
    assert_eq!(
        desk.found(agents, root, None, Some("walrus")).await,
        ["stash://me/tree/docs/plan.md", "stash://me/tree/other.md"]
    );
    assert_eq!(
        desk.found(agents, "stash://me", Some("tree/docs/**"), Some("walrus"))
            .await,
        ["stash://me/tree/docs/plan.md"]
    );
    let hit = agents
        .search_resources(
            &desk.owner,
            docs,
            &SearchRequest {
                query: Some("walrus".into()),
                ..SearchRequest::default()
            },
        )
        .await
        .unwrap();
    assert!(hit.entries[0].snippet.as_ref().unwrap().contains("walrus"));
    for (glob, query) in [
        (None, None),
        (Some("[".to_owned()), None),
        (None, Some(" ".to_owned())),
    ] {
        let request = SearchRequest {
            glob,
            query,
            cursor: None,
        };
        assert!(matches!(
            agents.search_resources(&desk.owner, root, &request).await,
            Err(ResourceOpError::InvalidParams(_))
        ));
    }
}

/// A file that is off for agents is missing for them everywhere, and so is a
/// folder that holds nothing else. A name it holds is not explained.
#[tokio::test]
async fn files_off_for_agents_are_in_no_answer() {
    let desk = desk(50).await;
    let secret = desk.create("private/secret.md", "the walrus").await;
    desk.create("open.md", "a walrus").await;
    desk.hide(&secret).await;
    let uri = "stash://me/tree/private/secret.md";
    let agents = &desk.agents;

    assert_eq!(
        desk.listed(agents, "stash://me/tree").await,
        ["stash://me/tree/open.md"]
    );
    for (glob, query) in [(Some("**"), None), (None, Some("walrus"))] {
        assert_eq!(
            desk.found(agents, "stash://me/tree", glob, query).await,
            ["stash://me/tree/open.md"]
        );
    }
    let by_id = secret.entry.file.as_ref().unwrap().file_uri.clone();
    for uri in [uri, "stash://me/tree/private", &by_id] {
        let stat = agents.stat_resource(&desk.owner, uri).await;
        assert!(matches!(stat, Err(ResourceOpError::NotFound)), "{uri}");
    }
    let target = ResourceTarget::parse(uri).unwrap();
    assert!(agents.resource_file_id(&desk.owner, &target).await.is_err());
    for uri in [uri, &by_id] {
        let write = Precondition::Revision(secret.revision.clone());
        let write = desk.write(uri, text("x"), write).await;
        assert!(matches!(write, Err(ResourceOpError::NotFound)), "{uri}");
        let delete = agents
            .delete_resource(&desk.owner, uri, &secret.revision)
            .await;
        assert!(matches!(delete, Err(ResourceOpError::NotFound)), "{uri}");
    }
    let taken = desk.write(uri, text("x"), Precondition::Absent).await;
    assert!(
        matches!(&taken, Err(ResourceOpError::NotSupported(why)) if why == "this name is not available"),
        "{taken:?}"
    );
    assert_eq!(desk.content(uri).await, "the walrus");
    assert_eq!(
        desk.listed(&desk.person, "stash://me/tree/private").await,
        [uri]
    );
}

#[tokio::test]
async fn a_loadout_shows_its_files_and_takes_no_write() {
    let desk = desk(50).await;
    let shown = desk.create("a/shown.md", "walrus").await;
    desk.create("b/hidden.md", "walrus").await;
    let only = desk
        .person
        .clone()
        .for_agents()
        .holding_only(&BTreeSet::from([id_of(&shown)]));
    assert_eq!(
        desk.listed(&only, "stash://me/tree").await,
        ["stash://me/tree/a"]
    );
    assert_eq!(
        desk.found(&only, "stash://me/tree", None, Some("walrus"))
            .await,
        ["stash://me/tree/a/shown.md"]
    );
    for (uri, precondition) in [
        (
            "stash://me/tree/a/shown.md",
            Precondition::Revision(shown.revision.clone()),
        ),
        ("stash://me/tree/new.md", Precondition::Absent),
    ] {
        let write = only
            .write_resource(&desk.owner, uri, text("x"), precondition, None, allowed())
            .await;
        assert!(matches!(write, Err(ResourceOpError::NotSupported(_))));
    }
}

#[tokio::test]
async fn shared_files_are_read_only_and_name_no_folder() {
    let desk = desk(50).await;
    let file = desk.create("hidden folder/plan.md", "walrus").await;
    let reader = Desk {
        person: desk.person.clone(),
        agents: desk.agents.clone(),
        owner: PrincipalId::for_test("reader"),
        _temp: tempfile::tempdir().unwrap(),
    };
    desk.person
        .create_grant_validated(&desk.owner, &id_of(&file), &reader.owner)
        .await
        .unwrap();
    let uri = file.entry.file.as_ref().unwrap().file_uri.clone();
    let agents = &reader.agents;
    assert_eq!(
        reader.listed(agents, "stash://me/shared").await,
        std::slice::from_ref(&uri)
    );
    assert_eq!(
        reader
            .found(agents, "stash://me", Some("shared/*.md"), Some("walrus"))
            .await,
        std::slice::from_ref(&uri)
    );
    assert_eq!(
        reader.listed(agents, "stash://me/tree").await,
        Vec::<String>::new()
    );
    let stat = agents.stat_resource(&reader.owner, &uri).await.unwrap();
    assert_eq!(stat.revision.as_ref(), Some(&file.revision));
    let write = Precondition::Revision(file.revision.clone());
    assert!(matches!(
        reader.write(&uri, text("x"), write).await,
        Err(ResourceOpError::NotSupported(_))
    ));
    desk.hide(&file).await;
    assert_eq!(
        reader.listed(agents, "stash://me/shared").await,
        Vec::<String>::new()
    );
}

/// Names that a file, a folder or an upload already has.
#[tokio::test]
async fn names_in_use_are_told_apart() {
    let desk = desk(50).await;
    // A folder that shares its path with a file still takes new files.
    desk.create("a", "file").await;
    desk.act(
        "stash.save_text",
        serde_json::json!({"filename": "one.md", "folder": "a", "content": "1"}),
    )
    .await;
    desk.create("a/two.md", "2").await;
    assert_eq!(desk.content("stash://me/tree/a/two.md").await, "2");

    // A name that an upload holds is free or taken soon, so that one is a retry.
    let (_, blobs) = desk.person.stores().await.unwrap();
    let _held = blobs
        .reserve(&desk.owner, "late.md".into(), "late.md".into(), 3)
        .await
        .unwrap();
    let late = desk
        .write("stash://me/tree/late.md", text("x"), Precondition::Absent)
        .await;
    assert!(
        matches!(&late, Err(ResourceOpError::Failed(error)) if error.kind() != "internal_error"),
        "{late:?}"
    );
}

/// A name on top of the longest folder there can be.
#[tokio::test]
async fn the_longest_paths_have_an_address() {
    let desk = desk(50).await;
    let folder = [
        "a".repeat(255),
        "b".repeat(255),
        "c".repeat(255),
        "d".repeat(255),
    ]
    .join("/");
    let path = format!("{folder}/{}", "e".repeat(200));
    let file = desk.create(&path, "deep").await;
    assert_eq!(desk.content(&file.entry.uri).await, "deep");
    let too_long = format!("stash://me/tree/{folder}/{}/f", "e".repeat(200));
    assert!(matches!(
        ResourceTarget::parse(&too_long),
        Err(ResourceOpError::InvalidUri)
    ));
}

/// The write happened, so it is no failure that the file went out of the
/// caller's sight right after.
#[tokio::test]
async fn a_stored_write_succeeds_even_if_the_file_is_hidden_at_once() {
    let desk = desk(50).await;
    let first = desk.create("plan.md", "one").await;
    let hide = async {
        desk.hide(&first).await;
        Ok(())
    };
    let written = desk
        .agents
        .write_resource(
            &desk.owner,
            &first.entry.uri,
            text("two"),
            Precondition::Revision(first.revision.clone()),
            None,
            hide,
        )
        .await
        .unwrap();
    assert_ne!(written.revision, first.revision);
    assert_eq!(written.entry.file.unwrap().size_bytes, 3);
    assert_eq!(desk.content(&first.entry.uri).await, "two");
}

#[tokio::test]
async fn what_cannot_be_written_says_so() {
    let desk = desk(50).await;
    let file = desk.create("a/one.md", "1").await;
    let absent = Precondition::Absent;
    for uri in [
        "stash://me",
        "stash://me/shared",
        "stash://me/tree/a/one.md/below.md",
        "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV",
    ] {
        let write = desk.write(uri, text("x"), absent.clone()).await;
        assert!(
            matches!(write, Err(ResourceOpError::NotSupported(_))),
            "{uri}: {write:?}"
        );
    }
    let folder = desk
        .write("stash://me/tree/a", text("x"), absent.clone())
        .await;
    assert!(matches!(folder, Err(ResourceOpError::AlreadyExists { .. })));
    let named = NewContents {
        content_type: Some("not a type".into()),
        ..text("x")
    };
    assert!(matches!(
        desk.write("stash://me/tree/new.md", named, absent.clone())
            .await,
        Err(ResourceOpError::InvalidParams(_))
    ));
    let large = NewContents {
        bytes: vec![0; MAX_INLINE_FILE_BYTES + 1],
        content_type: None,
        text: false,
    };
    assert!(matches!(
        desk.write("stash://me/tree/large.bin", large, absent).await,
        Err(ResourceOpError::Failed(error)) if error.kind() == "quota_exceeded"
    ));
    // Deleting is asked of the person, which only the stash tool does.
    let delete = desk
        .agents
        .delete_resource(&desk.owner, "stash://me/tree/a/one.md", &file.revision)
        .await;
    assert!(
        matches!(&delete, Err(ResourceOpError::NotSupported(why)) if why.contains("stash.delete"))
    );
    assert_eq!(desk.content("stash://me/tree/a/one.md").await, "1");
}

/// Rewriting a file never makes it go sooner than its writer would expect.
#[tokio::test]
async fn how_long_a_file_lasts_after_it_is_rewritten() {
    const WEEK: i64 = files::TEMP_FOLDER_SECONDS as i64;
    let desk = desk(50).await;
    for (folder, had, lasts) in [
        ("temp", Some(60), Some(WEEK)),
        ("temp", Some(2 * WEEK), Some(2 * WEEK)),
        ("notes", Some(3600), Some(3600)),
        ("notes", None, None),
    ] {
        let name = format!("{}.md", had.unwrap_or_default());
        let mut save = serde_json::json!({"filename": name, "folder": folder, "content": "1"});
        if let Some(had) = had {
            save["expires_in_seconds"] = had.into();
        }
        desk.act("stash.save_text", save).await;
        let uri = format!("stash://me/tree/{folder}/{name}");
        let stat = desk.agents.stat_resource(&desk.owner, &uri).await.unwrap();
        let write = Precondition::Revision(stat.revision.unwrap());
        let written = desk.write(&uri, text("2"), write).await.unwrap();
        let left = written.entry.file.unwrap().expires_at;
        let left = left.map(|at| at - unix_now());
        assert_eq!(left.is_some(), lasts.is_some(), "{uri}");
        assert!(
            (left.unwrap_or_default() - lasts.unwrap_or_default()).abs() <= 5,
            "{uri}: {left:?}"
        );
    }
}

/// The extension marks folders with this type, so no file may have it.
#[tokio::test]
async fn a_file_does_not_pass_for_a_folder() {
    let desk = desk(50).await;
    let folder = NewContents {
        content_type: Some("inode/directory".into()),
        ..text("x")
    };
    let uri = "stash://me/tree/trap";
    assert!(matches!(
        desk.write(uri, folder, Precondition::Absent).await,
        Err(ResourceOpError::InvalidParams(_))
    ));
    desk.act(
        "stash.save_file",
        serde_json::json!({"filename": "trap", "data": "eA==", "content_type": "inode/directory"}),
    )
    .await;
    let stat = desk.agents.stat_resource(&desk.owner, uri).await.unwrap();
    assert_eq!(stat.file.unwrap().content_type, "application/octet-stream");
}
