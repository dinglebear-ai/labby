//! What a signed-in app hears on `GET /v1/stash/changes`.

use super::*;
use futures::StreamExt as _;
use std::time::Duration;

const SOON: Duration = Duration::from_millis(400);
/// Longer than changes to the list are gathered for.
const GATHERED: Duration = Duration::from_millis(1_600);
/// Longer than someone is asked about again before a no counts.
const REFUSED: Duration = Duration::from_millis(3_000);
const UPDATED: &str = "notifications/resources/updated";
const LISTED: &str = "notifications/resources/list_changed";

struct Stash {
    state: AppState,
    access: Arc<crate::access::AccessRuntime>,
    _temp: tempfile::TempDir,
}

fn person(subject: &str) -> VerifiedIdentity {
    VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        subject,
    )
    .unwrap()
}

/// A Labby that `owner` and `eli` sign in to.
async fn stash() -> Stash {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let access = Arc::new(crate::access::AccessRuntime::initialize(root.join("access.db")).await);
    access
        .bootstrap_owner(
            crate::access::BootstrapOwnerInput::new(person("owner"), "Local", "Default").unwrap(),
        )
        .await
        .unwrap();
    let stash = Stash {
        state: AppState::new()
            .with_access_runtime(Arc::clone(&access))
            .with_file_stash_runtime(Arc::new(
                crate::file_stash::FileStashRuntime::initialize(root.join("stash")).await,
            )),
        access,
        _temp: temp,
    };
    // Its end is news of its own, which would come between those of a test.
    stash.state.file_stash_runtime.wait_for_recovery().await;
    stash
        .access_says(
            "INSERT INTO principals VALUES('eli','bootstrap-local','user','active','Eli B',1,1)",
        )
        .await;
    stash
        .access_says("INSERT INTO principal_links(link_id,principal_id,link_kind,issuer,subject,credential_id,status,verification_generation,link_generation,created_at,updated_at) VALUES('eli-link','eli','external','https://accounts.google.com','eli',NULL,'active',1,1,1,1)")
        .await;
    stash
}

impl Stash {
    async fn access_says(&self, statement: &'static str) {
        let store = self.access.store().await.unwrap();
        store.execute_test_statement(statement).await.unwrap();
    }

    async fn send(&self, who: &str, request: Request<Body>) -> Response {
        let auth = AuthContext {
            sub: who.into(),
            issuer: "https://accounts.google.com".into(),
            scopes: vec!["lab".into()],
            actor_key: None,
            email: None,
            via_session: false,
            csrf_token: None,
        };
        mounted(self.state.clone())
            .layer(axum::Extension(person(who)))
            .layer(axum::Extension(auth))
            .oneshot(request)
            .await
            .unwrap()
    }

    /// What the owner does to their files.
    async fn act(&self, action: &str, params: serde_json::Value) -> serde_json::Value {
        let request = Request::post("/v1/stash")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::json!({"action": action, "params": params}).to_string(),
            ))
            .unwrap();
        let response = self.send("owner", request).await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        serde_json::from_slice(&body).unwrap()
    }

    async fn save(&self, name: &str, text: &str) -> String {
        let saved = self
            .act(
                "stash.save_text",
                serde_json::json!({"filename": name, "content": text}),
            )
            .await;
        saved["file_id"].as_str().unwrap().to_owned()
    }

    async fn listen(&self, who: &str) -> axum::body::BodyDataStream {
        let request = Request::get("/v1/stash/changes")
            .body(Body::empty())
            .unwrap();
        let response = self.send(who, request).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/event-stream"
        );
        let mut stream = response.into_body().into_data_stream();
        let opened = heard(&mut stream, SOON).await.0;
        assert_eq!(opened.len(), 1, "{opened:?}");
        assert_eq!(opened[0]["method"], LISTED, "read what there is first");
        stream
    }
}

/// The messages until it has been quiet for `quiet`, and whether the stream
/// ended.
async fn heard(
    stream: &mut axum::body::BodyDataStream,
    quiet: Duration,
) -> (Vec<serde_json::Value>, bool) {
    let mut text = Vec::new();
    let over = loop {
        match tokio::time::timeout(quiet, stream.next()).await {
            Ok(Some(chunk)) => text.extend_from_slice(&chunk.unwrap()),
            Ok(None) => break true,
            Err(_) => break false,
        }
    };
    let messages = String::from_utf8(text)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|message| serde_json::from_str(message).unwrap())
        .collect();
    (messages, over)
}

#[tokio::test]
async fn an_app_hears_of_what_its_person_can_see_and_agents_cannot() {
    let stash = stash().await;
    let id = stash.save("page.html", "one").await;
    stash
        .act(
            "stash.set_agent_access",
            serde_json::json!({"file_id": id, "allowed": false}),
        )
        .await;
    let mut owner = stash.listen("owner").await;
    let mut eli = stash.listen("eli").await;

    assert_eq!(stash.save("page.html", "two").await, id);
    let updated = serde_json::json!({
        "jsonrpc": "2.0",
        "method": UPDATED,
        "params": {"uri": format!("stash://me/files/{id}")},
    });
    assert_eq!(
        heard(&mut owner, GATHERED).await,
        (vec![updated.clone()], false)
    );
    assert_eq!(heard(&mut eli, SOON).await, (vec![], false), "not theirs");

    let grant = stash
        .act(
            "stash.grants.create",
            serde_json::json!({"file_id": id, "grantee_principal_id": "eli"}),
        )
        .await;
    let methods = |(messages, over): (Vec<serde_json::Value>, bool)| {
        assert!(!over);
        messages
            .iter()
            .map(|message| message["method"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(methods(heard(&mut eli, GATHERED).await), [UPDATED, LISTED]);
    stash.save("page.html", "three").await;
    assert_eq!(heard(&mut eli, GATHERED).await.0, [updated]);
    stash
        .act(
            "stash.grants.revoke",
            serde_json::json!({"file_id": id, "grant_id": grant["grant_id"]}),
        )
        .await;
    assert_eq!(methods(heard(&mut eli, GATHERED).await), [UPDATED, LISTED]);
    stash.save("page.html", "four").await;
    assert_eq!(heard(&mut eli, GATHERED).await, (vec![], false));
}

#[tokio::test]
async fn a_stream_ends_with_the_rights_it_was_opened_with_and_with_the_server() {
    let stash = stash().await;
    let id = stash.save("shared.md", "one").await;
    stash
        .act(
            "stash.grants.create",
            serde_json::json!({"file_id": id, "grantee_principal_id": "eli"}),
        )
        .await;
    let mut owner = stash.listen("owner").await;
    let mut eli = stash.listen("eli").await;
    stash
        .access_says("UPDATE principals SET status='suspended' WHERE principal_id='eli'")
        .await;
    stash.save("shared.md", "two").await;
    assert_eq!(heard(&mut eli, REFUSED).await, (vec![], true));
    let request = Request::get("/v1/stash/changes")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        stash.send("eli", request).await.status(),
        StatusCode::NOT_FOUND
    );

    assert_eq!(heard(&mut owner, GATHERED).await.0.len(), 1);
    stash.state.stopping.cancel();
    assert_eq!(heard(&mut owner, GATHERED).await, (vec![], true));
}

#[tokio::test]
async fn an_app_that_fell_behind_is_told_to_read_everything_again() {
    let stash = stash().await;
    let mut owner = stash.listen("owner").await;
    let id = stash.save("a.md", "one").await;
    let store = stash.state.file_stash_runtime.store().await.unwrap();
    for turn in 0..300 {
        let name = format!("{turn}.md");
        store
            .rename_file(
                stash
                    .access
                    .resolve_file_stash_principal(person("owner"))
                    .await
                    .unwrap()
                    .as_str()
                    .into(),
                id.clone(),
                name.clone(),
                name,
            )
            .await
            .unwrap();
    }
    let told = heard(&mut owner, GATHERED).await.0;
    assert_eq!(told[0]["method"], LISTED, "{:?}", &told[..2]);
}

#[tokio::test]
async fn one_sign_in_cannot_take_every_stream() {
    let stash = stash().await;
    let ask = async |who: &str| {
        let request = Request::get("/v1/stash/changes")
            .body(Body::empty())
            .unwrap();
        stash.send(who, request).await
    };
    let mut open = Vec::new();
    for _ in 0..32 {
        let response = ask("owner").await;
        assert_eq!(response.status(), StatusCode::OK);
        open.push(response);
    }
    assert_eq!(ask("owner").await.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(ask("eli").await.status(), StatusCode::OK);
    drop(open.pop());
    assert_eq!(open.len(), 31, "the others stay open");
    assert_eq!(ask("owner").await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_stash_that_does_not_work_opens_no_silent_stream() {
    let mut stash = stash().await;
    stash.state.file_stash_runtime = Arc::new(crate::file_stash::FileStashRuntime::blocked());
    let request = Request::get("/v1/stash/changes")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        stash.send("owner", request).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}
