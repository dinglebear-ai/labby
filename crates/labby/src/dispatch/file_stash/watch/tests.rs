//! A watch tells the right inbox, once, and never costs a saver anything.

use super::*;
use crate::dispatch::codemode_notices::{CodeModeNotice, NoticeConsumer, NoticeRecipient};
use crate::file_stash::{LinkTarget, StashLink};

struct Fixture {
    /// The stash as an HTTP caller has it: notices on, no inbox of its own.
    service: FileStashService,
    store: NoticeStore,
    runtime: Arc<FileStashRuntime>,
    _temp: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = Arc::new(FileStashRuntime::initialize(temp.path().join("stash")).await);
    runtime.wait_for_recovery().await;
    let store = NoticeStore::memory().unwrap();
    let service = FileStashService::new(
        runtime.clone(),
        Arc::new(AccessRuntime::blocked_unavailable()),
        50,
        128,
    )
    .with_notices(&store);
    Fixture {
        service,
        store,
        runtime,
        _temp: temp,
    }
}

fn allowed() -> StillAllowed {
    Arc::new(|| Box::pin(async { true }))
}

fn agent(name: &str) -> NoticeRecipient {
    NoticeRecipient {
        actor: Some(name.to_owned()),
        route: "root".into(),
        consumer: NoticeConsumer::Client {
            id: "client".into(),
            conversation: None,
        },
    }
}

impl Fixture {
    /// The stash as `who` has it over MCP: with that agent's inbox.
    async fn agent_service(&self, who: &NoticeRecipient) -> FileStashService {
        let inbox = self.store.register(who.clone()).await.unwrap();
        self.service.clone().with_inbox(inbox.id, allowed())
    }

    /// How many notices wait for `who`, and the first of them.
    async fn waiting(&self, who: &NoticeRecipient) -> (usize, Vec<CodeModeNotice>) {
        self.runtime.watches().settled().await;
        let seen = Arc::new(Mutex::new((0, Vec::new())));
        let keep = Arc::clone(&seen);
        // Look without taking: an offer that is not accepted stays waiting.
        self.store
            .deliver(who.clone(), move |batch| {
                let mut seen = keep.lock().unwrap();
                if seen.1.len() < batch.notifications.len() {
                    *seen = (
                        batch.notifications.len() + batch.notifications_remaining,
                        batch.notifications.clone(),
                    );
                }
                None::<()>
            })
            .await
            .unwrap();
        let seen = seen.lock().unwrap().clone();
        seen
    }
}

async fn call(
    service: &FileStashService,
    owner: &PrincipalId,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    let allow = async { Ok::<(), ToolError>(()) };
    dispatch_with_final_check(service, owner, "mcp", action, params, None, allow).await
}

async fn save(service: &FileStashService, owner: &PrincipalId, name: &str, folder: &str) -> String {
    let saved = call(
        service,
        owner,
        "stash.save_text",
        serde_json::json!({"filename":name,"content":"handoff","folder":folder}),
    )
    .await
    .unwrap();
    saved["file_id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_watcher_is_told_once_about_each_file_that_lands_in_its_folder_or_below() {
    let fixture = fixture().await;
    let (owner, stranger) = (
        PrincipalId::for_test("owner"),
        PrincipalId::for_test("stranger"),
    );
    let (waiter, other) = (agent("waiter"), agent("other"));
    let mine = fixture.agent_service(&waiter).await;
    let theirs = fixture.agent_service(&other).await;

    let watching = call(
        &mine,
        &owner,
        "stash.watch",
        serde_json::json!({"folder":"vml"}),
    )
    .await
    .unwrap();
    assert_eq!(watching["watching"], true);
    assert_eq!(watching["folder"], "vml");
    assert!(watching["inbox"].as_str().unwrap().starts_with("inbox_"));
    let now = unix_millis().unwrap() / 1_000;
    let expires_at = watching["expires_at"].as_u64().unwrap();
    assert!((now + 3_590..=now + 3_600).contains(&expires_at));
    // A stranger watches the same folder name in their own stash.
    call(
        &theirs,
        &stranger,
        "stash.watch",
        serde_json::json!({"folder":"vml"}),
    )
    .await
    .unwrap();

    // Saved by anyone who may save there, a plain HTTP caller included.
    let id = save(&fixture.service, &owner, "plan.md", "vml").await;
    let (count, notices) = fixture.waiting(&waiter).await;
    assert_eq!(count, 1);
    assert_eq!(notices[0].source, "labby.stash");
    assert_eq!(
        notices[0].message,
        format!(
            "A file landed in your stash folder \"vml\": \"plan.md\" (7 bytes). Its ID is {id}."
        )
    );
    assert_eq!(fixture.waiting(&other).await.0, 0);

    save(&mine, &owner, "shot.md", "vml/shots").await;
    assert_eq!(fixture.waiting(&waiter).await.0, 2);
    // Elsewhere, in no folder, and in a folder that only starts the same.
    save(&mine, &owner, "a.md", "elsewhere").await;
    save(&mine, &owner, "b.md", "").await;
    save(&mine, &owner, "c.md", "vmlx").await;
    assert_eq!(fixture.waiting(&waiter).await.0, 2);
    // Another owner's file tells only that owner's watcher.
    save(&fixture.service, &stranger, "theirs.md", "vml").await;
    assert_eq!(fixture.waiting(&waiter).await.0, 2);
    let (count, notices) = fixture.waiting(&other).await;
    assert_eq!(count, 1);
    assert!(notices[0].message.contains("\"theirs.md\""));

    // Files with no folder have a watch of their own.
    let third = agent("third");
    let loose = fixture.agent_service(&third).await;
    call(
        &loose,
        &owner,
        "stash.watch",
        serde_json::json!({"folder":""}),
    )
    .await
    .unwrap();
    save(&mine, &owner, "loose.md", "").await;
    save(&mine, &owner, "filed.md", "vml").await;
    let (count, notices) = fixture.waiting(&third).await;
    assert_eq!(count, 1);
    assert!(
        notices[0]
            .message
            .starts_with("A file landed in your stash, in no folder: \"loose.md\"")
    );
    assert_eq!(fixture.waiting(&waiter).await.0, 3);
    fixture.runtime.shutdown().await;
}

/// Two saves of one name can fall in the same second.
#[tokio::test]
async fn every_save_of_the_same_name_is_told_and_a_file_that_is_off_is_not() {
    let fixture = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let waiter = agent("waiter");
    let mine = fixture.agent_service(&waiter).await;
    call(
        &mine,
        &owner,
        "stash.watch",
        serde_json::json!({"folder":"vml"}),
    )
    .await
    .unwrap();
    let id = save(&fixture.service, &owner, "plan.md", "vml").await;
    for told in 2..=3 {
        assert_eq!(save(&fixture.service, &owner, "plan.md", "vml").await, id);
        assert_eq!(fixture.waiting(&waiter).await.0, told);
    }
    // Its owner turns the file off for agents and goes on saving it.
    call(
        &fixture.service,
        &owner,
        "stash.set_agent_access",
        serde_json::json!({"file_id":id,"allowed":false}),
    )
    .await
    .unwrap();
    save(&fixture.service, &owner, "plan.md", "vml").await;
    assert_eq!(fixture.waiting(&waiter).await.0, 3);
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn only_a_save_that_stays_and_a_move_into_the_folder_tell_the_watcher() {
    let fixture = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let waiter = agent("waiter");
    let mine = fixture.agent_service(&waiter).await;
    call(
        &mine,
        &owner,
        "stash.watch",
        serde_json::json!({"folder":"vml"}),
    )
    .await
    .unwrap();

    // A save that loses its last authority check is undone, and says nothing.
    let refused = dispatch_with_final_check(
        &mine,
        &owner,
        "mcp",
        "stash.save_text",
        serde_json::json!({"filename":"gone.md","content":"x","folder":"vml"}),
        None,
        async { Err::<(), _>(service_error("not_found", "authority revoked")) },
    )
    .await;
    assert_eq!(refused.unwrap_err().kind(), "not_found");
    assert_eq!(fixture.waiting(&waiter).await.0, 0);
    // So does a watch that loses it: no watch is left behind.
    let refused = dispatch_with_final_check(
        &mine,
        &owner,
        "mcp",
        "stash.watch",
        serde_json::json!({"folder":"refused"}),
        None,
        async { Err::<(), _>(service_error("not_found", "authority revoked")) },
    )
    .await;
    assert_eq!(refused.unwrap_err().kind(), "not_found");
    save(&mine, &owner, "unwatched.md", "refused").await;
    assert_eq!(fixture.waiting(&waiter).await.0, 0);

    // Saved elsewhere: nothing. Moved in: told. Moved deeper: already known.
    let id = save(&mine, &owner, "late.md", "drafts").await;
    assert_eq!(fixture.waiting(&waiter).await.0, 0);
    let moved = |folder: &'static str| {
        call(
            &mine,
            &owner,
            "stash.move",
            serde_json::json!({"file_id":id,"folder":folder}),
        )
    };
    moved("vml").await.unwrap();
    let (count, notices) = fixture.waiting(&waiter).await;
    assert_eq!(count, 1);
    assert!(notices[0].message.contains("\"late.md\""));
    assert!(notices[0].message.contains(&id));
    moved("vml/shots").await.unwrap();
    call(
        &mine,
        &owner,
        "stash.rename",
        serde_json::json!({"file_id":id,"display_name":"later.md"}),
    )
    .await
    .unwrap();
    assert_eq!(fixture.waiting(&waiter).await.0, 1);
    // A move that is refused at its last check says nothing either.
    let other = save(&mine, &owner, "held.md", "drafts").await;
    let refused = dispatch_with_final_check(
        &mine,
        &owner,
        "mcp",
        "stash.move",
        serde_json::json!({"file_id":other,"folder":"vml"}),
        None,
        async { Err::<(), _>(service_error("not_found", "authority revoked")) },
    )
    .await;
    assert_eq!(refused.unwrap_err().kind(), "not_found");
    assert_eq!(fixture.waiting(&waiter).await.0, 1);
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn a_link_upload_tells_the_watcher_when_its_route_announces_it() {
    let fixture = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let waiter = agent("waiter");
    let mine = fixture.agent_service(&waiter).await;
    call(
        &mine,
        &owner,
        "stash.watch",
        serde_json::json!({"folder":"vml"}),
    )
    .await
    .unwrap();
    let link = StashLink {
        owner_principal_id: owner.as_str().to_owned(),
        target: LinkTarget::Upload {
            display_name: "shot.png".into(),
            folder: "vml/shots".into(),
            content_type: None,
            retain_seconds: None,
            saved_by: None,
            max_bytes: 16,
        },
        expires_at: i64::MAX,
    };
    let file = fixture
        .service
        .receive_link_upload(
            &owner,
            &link,
            None,
            4,
            &b"\x89PNG"[..],
            CancellationToken::new(),
        )
        .await
        .unwrap();
    // Storing alone says nothing; the route announces once it has the file.
    assert_eq!(fixture.waiting(&waiter).await.0, 0);
    fixture.service.announce_landed(&owner, &file.file_id);
    let (count, notices) = fixture.waiting(&waiter).await;
    assert_eq!(count, 1);
    assert!(
        notices[0]
            .message
            .contains("\"vml/shots\": \"shot.png\" (4 bytes)")
    );
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn watching_again_extends_and_expired_watches_tell_nobody() {
    let fixture = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let waiter = agent("waiter");
    let mine = fixture.agent_service(&waiter).await;
    let watch = |seconds: u64| {
        call(
            &mine,
            &owner,
            "stash.watch",
            serde_json::json!({"folder":"vml","valid_for_seconds":seconds}),
        )
    };
    let first = watch(60).await.unwrap();
    let second = watch(86_400).await.unwrap();
    assert_eq!(first["inbox"], second["inbox"]);
    assert!(
        second["expires_at"].as_u64().unwrap() >= first["expires_at"].as_u64().unwrap() + 86_000
    );
    save(&mine, &owner, "once.md", "vml").await;
    // One watch, so one notice.
    let (count, notices) = fixture.waiting(&waiter).await;
    assert_eq!(count, 1);
    // A notice waits an hour at most, however long the watch still runs.
    let left = notices[0].expires_at_unix_ms - crate::dispatch::codemode_notices::now_ms();
    assert!((3_500_000..=3_600_000).contains(&left), "{left}");

    // A watch whose time is over is as good as none.
    let inbox = first["inbox"].as_str().unwrap();
    fixture
        .runtime
        .watches()
        .watch(owner.as_str(), "old", inbox, allowed(), 0, 1)
        .unwrap();
    save(&mine, &owner, "late.md", "old").await;
    assert_eq!(fixture.waiting(&waiter).await.0, 1);

    for seconds in [0, 86_401] {
        let refused = watch(seconds).await.unwrap_err();
        assert_eq!(refused.kind(), "invalid_param");
    }
    let refused = call(
        &mine,
        &owner,
        "stash.watch",
        serde_json::json!({"folder":"a/../b"}),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.kind(), "invalid_param");
    let refused = call(&mine, &owner, "stash.watch", serde_json::json!({}))
        .await
        .unwrap_err();
    assert_eq!(refused.kind(), "missing_param");
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn one_stash_holds_sixteen_watches() {
    let fixture = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let mine = fixture.agent_service(&agent("waiter")).await;
    let watch = |folder: String| {
        call(
            &mine,
            &owner,
            "stash.watch",
            serde_json::json!({"folder":folder}),
        )
    };
    for folder in 0..16 {
        watch(format!("f{folder}")).await.unwrap();
    }
    let refused = watch("one-more".to_owned()).await.unwrap_err();
    assert_eq!(refused.kind(), "quota_exceeded");
    assert!(refused.to_string().contains("16 watches"), "{refused}");
    // Watching one of them again is no new watch.
    watch("f3".to_owned()).await.unwrap();
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn a_caller_without_an_inbox_or_a_labby_without_notices_cannot_watch() {
    let fixture = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let watch = serde_json::json!({"folder":"vml"});
    // Over HTTP nobody has an inbox.
    let refused = dispatch_with_final_check(
        &fixture.service,
        &owner,
        "api",
        "stash.watch",
        watch.clone(),
        None,
        async { Ok::<(), ToolError>(()) },
    )
    .await
    .unwrap_err();
    assert_eq!(refused.kind(), "invalid_param");
    assert!(refused.to_string().contains("MCP connection"), "{refused}");

    // Notifications switched off: no watch, and saves go on as ever.
    let off = fixture
        .service
        .clone()
        .with_notices(&NoticeStore::disabled())
        .with_inbox(format!("inbox_{}", ulid::Ulid::new()), allowed());
    let refused = call(&off, &owner, "stash.watch", watch).await.unwrap_err();
    assert_eq!(refused.kind(), "service_unavailable");
    assert!(refused.to_string().contains("notifications"), "{refused}");
    save(&off, &owner, "quiet.md", "vml").await;
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn a_notice_that_cannot_be_sent_never_fails_the_save() {
    let fixture = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let waiter = agent("waiter");
    let mine = fixture.agent_service(&waiter).await;
    let watching = call(
        &mine,
        &owner,
        "stash.watch",
        serde_json::json!({"folder":"vml"}),
    )
    .await
    .unwrap();
    // Fill the inbox: it takes 32 notices and then refuses.
    for number in 0..32 {
        fixture
            .store
            .publish(
                NoticeProducer {
                    actor: "test".into(),
                    admin: true,
                },
                PublishNotice {
                    inbox_id: watching["inbox"].as_str().unwrap().to_owned(),
                    source: "test".into(),
                    level: NoticeLevel::Info,
                    message: format!("filler {number}"),
                    dedupe_key: number.to_string(),
                    ttl_seconds: 600,
                },
            )
            .await
            .unwrap();
    }
    let id = save(&mine, &owner, "kept.md", "vml").await;
    assert_eq!(fixture.waiting(&waiter).await.0, 32);
    assert_eq!(mine.metadata(&owner, &id).await.unwrap().folder, "vml");

    // An inbox that is gone is no trouble either.
    fixture
        .runtime
        .watches()
        .watch(
            owner.as_str(),
            "vml",
            &format!("inbox_{}", ulid::Ulid::new()),
            allowed(),
            0,
            u64::MAX,
        )
        .unwrap();
    save(&mine, &owner, "also-kept.md", "vml").await;
    assert_eq!(fixture.waiting(&waiter).await.0, 32);
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn long_and_odd_names_are_cleaned_and_fit_the_notice() {
    let fixture = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let waiter = agent("waiter");
    let mine = fixture.agent_service(&waiter).await;
    // As long as names get: 255 bytes each, in four-byte characters, with
    // characters that reorder text and a quote.
    let part = "🦀".repeat(63);
    let folder = format!("{part}/{part}/{part}/{part}");
    let name = format!("\u{202e}\"{}.md", "🦀".repeat(61));
    call(
        &mine,
        &owner,
        "stash.watch",
        serde_json::json!({"folder":part}),
    )
    .await
    .unwrap();
    let id = save(&mine, &owner, &name, &folder).await;
    let (count, notices) = fixture.waiting(&waiter).await;
    assert_eq!(count, 1);
    let message = &notices[0].message;
    assert!(message.len() <= MAX_MESSAGE_BYTES, "{}", message.len());
    assert!(message.len() > 300, "{}", message.len());
    assert!(!message.chars().any(|c| c.is_control() || c == '\u{202e}'));
    assert!(message.ends_with(&format!("Its ID is {id}.")));
    assert!(message.contains("…\": \"'🦀"));
    fixture.runtime.shutdown().await;
}

#[test]
fn names_are_cut_on_character_boundaries_within_their_room() {
    assert_eq!(clipped("plan.md", 170), "\"plan.md\"");
    assert_eq!(clipped("a\u{7}b\u{200f}\"c", 170), "\"ab'c\"");
    for (name, most) in [
        ("é".repeat(200), 120),
        ("🦀".repeat(100), 170),
        ("x".repeat(500), 20),
        ("a…".repeat(50), 31),
    ] {
        let cut = clipped(&name, most);
        assert!(cut.len() <= most, "{cut}");
        assert!(cut.len() + 4 > most, "{cut}");
        assert!(cut.starts_with('"') && cut.ends_with("…\""), "{cut}");
    }
    // The largest file there could be still leaves the message its room.
    let file = FileView {
        converted_from: None,
        hint: None,
        folder: "🦀".repeat(255),
        content_type: "application/octet-stream".into(),
        file_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
        uri: String::new(),
        display_name: "🦀".repeat(63),
        size_bytes: u64::MAX,
        created_at: 1,
        updated_at: 1,
        expires_at: None,
        saved_by: None,
        version_count: 0,
        snippet: None,
        saved_content: None,
        owned: true,
        owner_ref: "owner".into(),
        blob_key: String::new(),
        agent_access: true,
        artifact: None,
    };
    assert!(landed_message(&file).len() <= MAX_MESSAGE_BYTES);
}
