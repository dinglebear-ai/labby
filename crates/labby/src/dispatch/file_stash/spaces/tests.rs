use super::*;
use crate::file_stash::FileStashRuntime;
use base64::Engine as _;
use serde_json::json;
use std::os::unix::fs::PermissionsExt as _;

struct Desk {
    agents: FileStashService,
    runtime: Arc<FileStashRuntime>,
    _temp: tempfile::TempDir,
}

async fn desk(access: AccessRuntime) -> Desk {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().canonicalize().unwrap().join("stash");
    let runtime = FileStashRuntime::initialize(root).await;
    let runtime = Arc::new(runtime.with_public_url(Some("https://labby.example/")));
    runtime.wait_for_recovery().await;
    let access = Arc::new(access);
    Desk {
        agents: FileStashService::new(Arc::clone(&runtime), access, 50, 128).for_agents(),
        runtime,
        _temp: temp,
    }
}

impl Desk {
    async fn ask(&self, who: &str, action: &str, params: Value) -> Result<Value, ToolError> {
        let who = PrincipalId::for_test(who);
        let allowed = async { Ok::<_, ToolError>(()) };
        dispatch_with_final_check(&self.agents, &who, "mcp", action, params, None, allowed).await
    }

    async fn save(&self, filename: &str, folder: &str, lifetime: Option<u64>) -> Value {
        let mut params = json!({"filename": filename, "folder": folder, "content": "text"});
        if let Some(lifetime) = lifetime {
            params["expires_in_seconds"] = lifetime.into();
        }
        self.ask("owner", "stash.save_text", params).await.unwrap()
    }
}

fn names(page: &Value) -> Vec<&str> {
    let files = page["files"].as_array().unwrap();
    let mut names: Vec<_> = files
        .iter()
        .map(|file| file["display_name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    names
}

#[test]
fn what_an_app_makes_goes_to_its_own_folder() {
    for (app, path, folder, name) in [
        (
            Some("claude-code"),
            "a.html",
            "agents/claude-code",
            "a.html",
        ),
        (Some("Claude"), "x/y/a.md", "agents/Claude/x/y", "a.md"),
        (Some("../etc/Ünï\n"), "a.md", "agents/..-etc-Ünï-", "a.md"),
        (Some(".."), "a.md", "agents/other", "a.md"),
        (None, "a.md", "agents/other", "a.md"),
        (Some("artifacts"), "a.md", "agents/artifacts-app", "a.md"),
    ] {
        let place = agents_place(app, path);
        assert_eq!(place, (folder.to_owned(), name.to_owned()));
        assert_eq!(normalize_folder(&place.0).unwrap(), place.0);
    }
}

#[tokio::test]
async fn the_agents_space_is_listed_apart_and_moving_out_of_it_keeps_a_file() {
    let desk = desk(AccessRuntime::blocked_unavailable()).await;
    let made = desk.save("made.md", "agents/claude", Some(3600)).await;
    desk.save("top.md", "agents", None).await;
    desk.save("mine.md", "", None).await;
    desk.save("other.md", "agents-plan", None).await;
    for (space, expected) in [
        (None, vec!["made.md", "mine.md", "other.md", "top.md"]),
        (Some("agents"), vec!["made.md", "top.md"]),
        (Some("yours"), vec!["mine.md", "other.md"]),
    ] {
        let params = space.map_or_else(|| json!({}), |space| json!({"space": space}));
        let page = desk.ask("owner", "stash.list", params).await.unwrap();
        assert_eq!(names(&page), expected, "{space:?}");
    }
    let wrong = json!({"space": "mine"});
    let wrong = desk.ask("owner", "stash.list", wrong).await.unwrap_err();
    assert_eq!(wrong.kind(), "invalid_param");

    let move_to = async |folder: &str| {
        let params = json!({"file_id": made["file_id"], "folder": folder});
        desk.ask("owner", "stash.move", params).await.unwrap()
    };
    assert!(made["expires_at"].is_i64());
    assert!(move_to("agents/other").await["expires_at"].is_i64());
    assert!(move_to("reports").await.get("expires_at").is_none());

    let owner = PrincipalId::for_test("owner");
    let soon = desk.save("soon.md", "agents/claude", Some(3600)).await;
    desk.save("soon (2).md", "agents/claude", None).await;
    let name_for = async |folder: &str, name: &str| {
        let filing = crate::file_stash::UploadMetadata {
            folder: folder.to_owned(),
            retain_seconds: Some(3600),
            ..Default::default()
        };
        desk.agents
            .clone()
            .unasked()
            .save_document(&owner, name, "new", None, filing)
            .await
            .unwrap()
            .display_name
    };
    for (folder, name, given) in [
        ("agents", "TOP.md", "TOP (2).md"),
        ("agents", "none.md", "none.md"),
        ("reports", "made.md", "made (2).md"),
        ("agents/claude", "soon.md", "soon.md"),
    ] {
        assert_eq!(name_for(folder, name).await, given);
    }
    // One that is off for agents, and the next name is taken by one that stays.
    let id = soon["file_id"].as_str().unwrap();
    let person = FileStashService::new(
        Arc::clone(&desk.runtime),
        Arc::new(AccessRuntime::blocked_unavailable()),
        50,
        128,
    );
    let params = json!({"file_id": id, "allowed": false});
    let allowed = async { Ok::<_, ToolError>(()) };
    dispatch_with_final_check(
        &person,
        &owner,
        "api",
        "stash.set_agent_access",
        params,
        None,
        allowed,
    )
    .await
    .unwrap();
    assert_eq!(name_for("agents/claude", "soon.md").await, "soon (3).md");

    // One that somebody can read.
    let shown = desk.save("shown.md", "agents/claude", Some(3600)).await;
    assert_eq!(name_for("agents/claude", "shown.md").await, "shown.md");
    let id = shown["file_id"].as_str().unwrap();
    let reader = PrincipalId::for_test("reader");
    person
        .create_grant_validated(&owner, id, &reader)
        .await
        .unwrap();
    assert_eq!(name_for("agents/claude", "shown.md").await, "shown (2).md");
    desk.runtime.shutdown().await;
}

#[tokio::test]
async fn every_file_comes_with_the_address_that_opens_it() {
    let desk = desk(AccessRuntime::blocked_unavailable()).await;
    let saved = desk.save("a.md", "", None).await;
    let id = saved["file_id"].as_str().unwrap();
    let address = format!("https://labby.example/stash/?file={id}");
    assert_eq!(saved["open_url"], address);
    let listed = desk.ask("owner", "stash.list", json!({})).await.unwrap();
    assert_eq!(listed["files"][0]["open_url"], address);
    let read = json!({"uri": saved["uri"]});
    let read = desk.ask("owner", "stash.read_text", read).await.unwrap();
    assert_eq!(read["file"]["open_url"], address);
    let renamed = json!({"file_id": id, "display_name": "b.md"});
    let renamed = desk.ask("owner", "stash.rename", renamed).await.unwrap();
    assert_eq!(renamed["open_url"], address);

    // A Team's file says whose Stash it is in.
    let params = json!({"filename": "t.md", "content": "text"});
    let saved = desk.ask("team:red & blue", "stash.save_text", params).await;
    let saved = saved.unwrap();
    let id = saved["file_id"].as_str().unwrap();
    let address = format!("https://labby.example/stash/?file={id}&team=red+%26+blue");
    assert_eq!(saved["open_url"], address);
    desk.runtime.shutdown().await;
}

#[tokio::test]
async fn a_picture_pasted_as_base64_text_is_saved_as_the_picture() {
    let desk = desk(AccessRuntime::blocked_unavailable()).await;
    let png = [&b"\x89PNG\r\n\x1a\n"[..], &[7; 2000], b"IEND\xaeB`\x82"].concat();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
    let save = async |params: Value| {
        let saved = desk.ask("owner", "stash.save_text", params).await.unwrap();
        desk.ask(
            "owner",
            "stash.metadata",
            json!({"file_id": saved["file_id"]}),
        )
        .await
        .map(|file| (saved, file))
        .unwrap()
    };
    let (saved, file) =
        save(json!({"filename": "shot.b64", "content": encoded, "folder": "f"})).await;
    assert_eq!(saved["converted_from"], "base64");
    assert!(saved.get("hint").is_none());
    assert_eq!(file["display_name"], "shot.png");
    assert_eq!(file["content_type"], "image/png");
    assert_eq!(file["size_bytes"], png.len());
    assert_eq!(file["folder"], "f");

    // Its real name can be another file's, which nobody asked to change.
    let again = json!({"filename": "shot.txt", "content": encoded, "folder": "f"});
    let taken = desk.ask("owner", "stash.save_text", again).await;
    let taken = taken.unwrap_err();
    assert_eq!(taken.kind(), "conflict");
    assert!(taken.user_message().contains("`shot.png`"), "{taken:?}");

    // Left alone when told so, and a part of a file is never taken for one.
    let kept = json!({"filename": "a.txt", "content": encoded, "keep_base64": true});
    let (saved, file) = save(kept).await;
    assert_eq!(file["size_bytes"], encoded.len());
    assert!(saved.get("converted_from").is_none() && saved.get("hint").is_none());
    let part = json!({"filename": "b.txt", "content": encoded[..1500]});
    let (saved, file) = save(part).await;
    assert_eq!(file["size_bytes"], 1500);
    let hint = saved["hint"].as_str().unwrap();
    assert!(hint.contains("stash.upload_link"));
    assert!(file.get("hint").is_none());

    let wrapped = format!(
        "data:image/png;base64,{}\n",
        encoded[..1000].to_owned() + "\n" + &encoded[1000..]
    );
    let params = json!({"filename": "c.png", "data": wrapped});
    let saved = desk.ask("owner", "stash.save_file", params).await.unwrap();
    assert_eq!(saved["size_bytes"], png.len());
    desk.runtime.shutdown().await;
}

#[tokio::test]
async fn help_puts_every_action_in_one_group() {
    let help = dispatch("help", json!({})).await.unwrap();
    let mut grouped: Vec<&str> = help["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["actions"].as_array().unwrap())
        .map(|action| action.as_str().unwrap())
        .collect();
    let mut known: Vec<&str> = ACTIONS.iter().map(|action| action.name).collect();
    grouped.sort_unstable();
    known.sort_unstable();
    assert_eq!(grouped, known);
}

#[tokio::test]
async fn people_are_found_by_name_from_a_persons_own_stash() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let access = AccessRuntime::initialize(temp.path().join("access.db")).await;
    let identity = labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    let owner = crate::access::BootstrapOwnerInput::new(identity.clone(), "Local", "Default");
    access.bootstrap_owner(owner.unwrap()).await.unwrap();
    let store = access.store().await.unwrap();
    store
        .execute_test_statement(
            "INSERT INTO principals VALUES('eli','bootstrap-local','user','active','Eli B',1,1)",
        )
        .await
        .unwrap();
    let owner = access.resolve_file_stash_principal(identity).await.unwrap();
    let desk = desk(access).await;
    let find = async |who: &str, query: &str| {
        desk.ask(who, "stash.recipients", json!({"query": query}))
            .await
    };
    let found = find(owner.as_str(), " eli").await.unwrap();
    let eli = json!([{"principal_id": "eli", "display_name": "Eli B"}]);
    assert_eq!(found["recipients"], eli);
    let none = find(owner.as_str(), "nobody").await.unwrap();
    assert_eq!(none["recipients"], json!([]));
    for (who, query) in [(owner.as_str(), "el"), ("team:red", "eli")] {
        let refused = find(who, query).await.unwrap_err();
        assert_eq!(refused.kind(), "invalid_param", "{who} {query}");
    }
    desk.runtime.shutdown().await;
}
