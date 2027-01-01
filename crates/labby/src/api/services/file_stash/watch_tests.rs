//! Files that arrive over HTTP tell the agents that watch their folder, and
//! HTTP itself cannot watch.

use super::*;
use crate::dispatch::codemode_notices::{NoticeConsumer, NoticeRecipient, NoticeStore};
use http_body_util::BodyExt as _;

struct Watched {
    router: Router,
    store: NoticeStore,
    waiter: NoticeRecipient,
    told: Mutex<Vec<String>>,
    stash: Arc<crate::file_stash::FileStashRuntime>,
    _temp: tempfile::TempDir,
}

/// A signed-in owner whose agent watches the folder `vml` from MCP.
async fn watched() -> Watched {
    use labby_auth::Authenticator;
    use std::os::unix::fs::PermissionsExt as _;

    let temp = tempfile::TempDir::new().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let access = Arc::new(crate::access::AccessRuntime::initialize(root.join("access.db")).await);
    let identity = VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        "owner",
    )
    .unwrap();
    access
        .bootstrap_owner(
            crate::access::BootstrapOwnerInput::new(identity.clone(), "Local", "Default").unwrap(),
        )
        .await
        .unwrap();
    let principal = access
        .resolve_file_stash_principal(identity.clone())
        .await
        .unwrap();
    let stash = Arc::new(
        crate::file_stash::FileStashRuntime::initialize(root.join("stash"))
            .await
            .with_public_url(Some("https://labby.example/")),
    );
    let store = NoticeStore::memory().unwrap();
    let mut state = AppState::new()
        .with_access_runtime(Arc::clone(&access))
        .with_file_stash_runtime(Arc::clone(&stash));
    state.agent_notifications = store.clone();
    let waiter = NoticeRecipient {
        actor: Some("owner".into()),
        route: "root".into(),
        consumer: NoticeConsumer::Client {
            id: "client".into(),
            conversation: None,
        },
    };
    let inbox = store.register(waiter.clone()).await.unwrap();
    crate::dispatch::file_stash::dispatch_with_final_check(
        &service(&state).with_inbox(inbox.id, Arc::new(|| Box::pin(async { true }))),
        &principal,
        "mcp",
        "stash.watch",
        serde_json::json!({"folder":"vml"}),
        None,
        async { Ok::<(), ToolError>(()) },
    )
    .await
    .unwrap();
    let auth = AuthContext {
        sub: "owner".into(),
        issuer: "https://accounts.google.com".into(),
        scopes: vec!["lab".into()],
        actor_key: None,
        email: None,
        via_session: false,
        csrf_token: None,
    };
    let router = mounted(state)
        .layer(axum::Extension(identity))
        .layer(axum::Extension(auth));
    Watched {
        router,
        store,
        waiter,
        told: Mutex::default(),
        stash,
        _temp: temp,
    }
}

impl Watched {
    /// Every message the watching agent has been sent so far, oldest first.
    async fn told(&self) -> Vec<String> {
        self.stash.watches().settled().await;
        // An offer holds a few notices; take offers until none is left.
        while let Some(messages) = self
            .store
            .deliver(self.waiter.clone(), |batch| {
                Some(
                    batch
                        .notifications
                        .iter()
                        .map(|notice| notice.message.clone())
                        .collect::<Vec<_>>(),
                )
            })
            .await
            .unwrap()
        {
            self.told.lock().unwrap().extend(messages);
        }
        self.told.lock().unwrap().clone()
    }

    async fn ask(
        &self,
        action: &str,
        params: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let body = serde_json::json!({"action":action,"params":params}).to_string();
        let response = self
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/stash")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap())
    }
}

#[tokio::test]
async fn files_that_arrive_over_http_tell_the_watching_agent_once_each() {
    let watched = watched().await;

    // The action route.
    let (status, saved) = watched
        .ask(
            "stash.save_text",
            serde_json::json!({"filename":"plan.md","content":"handoff","folder":"vml"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let told = watched.told().await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("\"vml\": \"plan.md\" (7 bytes)"),
        "{told:?}"
    );
    assert!(told[0].contains(saved["file_id"].as_str().unwrap()));

    // The upload route.
    let upload = |folder: &'static str, name: &'static str| {
        watched.router.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/stash/uploads")
                .header("x-labby-stash-filename", name)
                .header("x-labby-stash-folder", folder)
                .header(header::CONTENT_LENGTH, "4")
                .body(Body::from(&b"\x89PNG"[..]))
                .unwrap(),
        )
    };
    let sent = upload("vml%2Fshots", "shot.png").await.unwrap();
    assert_eq!(sent.status(), StatusCode::CREATED);
    let sent: serde_json::Value =
        serde_json::from_slice(&sent.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let told = watched.told().await;
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        told[1].contains("\"vml/shots\": \"shot.png\" (4 bytes)"),
        "{told:?}"
    );
    assert!(told[1].contains(sent["file_id"].as_str().unwrap()));
    // An upload somewhere else is nobody's news.
    let sent = upload("elsewhere", "other.png").await.unwrap();
    assert_eq!(sent.status(), StatusCode::CREATED);
    assert_eq!(watched.told().await.len(), 2);

    // A one-time link, used by someone who is not signed in at all.
    let (status, link) = watched
        .ask(
            "stash.upload_link",
            serde_json::json!({"filename":"late.png","folder":"vml"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{link}");
    let path = link["url"]
        .as_str()
        .unwrap()
        .strip_prefix("https://labby.example")
        .unwrap()
        .to_owned();
    // A failed upload gives the link back and tells nobody.
    let put = |length: usize| {
        watched.router.clone().oneshot(
            Request::builder()
                .method("PUT")
                .uri(&path)
                .header(header::CONTENT_LENGTH, length)
                .body(Body::from(&b"\x89PNG"[..]))
                .unwrap(),
        )
    };
    assert_eq!(
        put(9).await.unwrap().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(watched.told().await.len(), 2);
    assert_eq!(put(4).await.unwrap().status(), StatusCode::CREATED);
    let told = watched.told().await;
    assert_eq!(told.len(), 3, "{told:?}");
    assert!(
        told[2].contains("\"vml\": \"late.png\" (4 bytes)"),
        "{told:?}"
    );

    // A move through the action route, into the folder.
    let (_, saved) = watched
        .ask(
            "stash.save_text",
            serde_json::json!({"filename":"draft.md","content":"x","folder":"drafts"}),
        )
        .await;
    let (status, moved) = watched
        .ask(
            "stash.move",
            serde_json::json!({"file_id":saved["file_id"],"folder":"vml"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    let told = watched.told().await;
    assert_eq!(told.len(), 4, "{told:?}");
    assert!(told[3].contains("\"vml\": \"draft.md\""), "{told:?}");
    watched.stash.shutdown().await;
}

#[tokio::test]
async fn http_cannot_watch_and_says_why() {
    let watched = watched().await;
    let (status, refused) = watched
        .ask("stash.watch", serde_json::json!({"folder":"vml"}))
        .await;
    assert!(status.is_client_error(), "{status}");
    let refused = refused.to_string();
    assert!(refused.contains("invalid_param"), "{refused}");
    assert!(refused.contains("MCP connection"), "{refused}");
    watched.stash.shutdown().await;
}
