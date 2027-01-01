use std::sync::Arc;

use axum::body::Body;
use labby_auth::Authenticator;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::*;
use crate::dispatch::helpers::TestLabHomeGuard;

struct Labby {
    state: AppState,
    _home: TestLabHomeGuard,
    _folder: tempfile::TempDir,
}

fn person(name: &str) -> VerifiedIdentity {
    VerifiedIdentity::external(
        Authenticator::BrowserSession,
        "https://accounts.google.com",
        name,
    )
    .unwrap()
}

/// A Labby with two people: its owner, and Eli.
async fn labby() -> Labby {
    let folder = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let root = std::fs::canonicalize(folder.path()).unwrap();
    let access = Arc::new(crate::access::AccessRuntime::initialize(root.join("access.db")).await);
    access
        .bootstrap_owner(
            crate::access::BootstrapOwnerInput::new(person("owner"), "Local", "Default").unwrap(),
        )
        .await
        .unwrap();
    crate::access::test_support::add_eli(&access).await;
    Labby {
        state: AppState::new().with_access_runtime(access),
        _home: TestLabHomeGuard::set(root),
        _folder: folder,
    }
}

impl Labby {
    async fn send(
        &self,
        who: Option<&str>,
        scope: &str,
        csrf: bool,
        action: &str,
        params: Value,
    ) -> (u16, Value) {
        let mut router = axum::Router::new()
            .nest("/v1/memory", routes(self.state.clone()).router)
            .with_state(self.state.clone());
        if let Some(who) = who {
            router = router
                .layer(Extension(person(who)))
                .layer(Extension(AuthContext {
                    sub: who.into(),
                    issuer: "https://accounts.google.com".into(),
                    scopes: vec![scope.into()],
                    actor_key: None,
                    email: None,
                    via_session: true,
                    csrf_token: Some("token".into()),
                }));
        }
        let mut request =
            axum::http::Request::post("/v1/memory").header("content-type", "application/json");
        if csrf {
            request = request.header("x-csrf-token", "token");
        }
        let body = json!({"action": action, "params": params}).to_string();
        let response = router
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        if status == 200 {
            assert_eq!(response.headers()["cache-control"], "private, no-store");
        }
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn call(&self, who: &str, action: &str, params: Value) -> (u16, Value) {
        self.send(Some(who), "lab", true, action, params).await
    }
}

#[tokio::test]
async fn each_person_has_only_their_own_facts() {
    let labby = labby().await;
    let text = "Billing questions go to Riley";
    let (status, saved) = labby
        .call("owner", "memory.save", json!({"text": text}))
        .await;
    assert_eq!(status, 200, "{saved}");
    let id = &saved["fact"]["id"];
    let (_, found) = labby
        .call("owner", "memory.search", json!({"query": "billing"}))
        .await;
    assert_eq!(found["facts"][0]["text"], text);

    for (action, params) in [
        ("memory.list", json!({})),
        ("memory.search", json!({"query": "billing"})),
        ("memory.recall", json!({"message": text})),
    ] {
        let (status, seen) = labby.call("eli", action, params).await;
        assert_eq!((status, &seen["facts"]), (200, &json!([])), "{action}");
    }
    let params = json!({"id": id, "text": "Mine", "previous_text": text});
    assert_eq!(labby.call("eli", "memory.edit", params).await.0, 404);
    let params = json!({"id": id, "previous_text": text, "confirm": true});
    let (status, answer) = labby.call("eli", "memory.forget", params.clone()).await;
    assert_eq!((status, answer), (200, json!({"forgotten": false})));
    let (status, answer) = labby.call("owner", "memory.forget", params).await;
    assert_eq!((status, answer), (200, json!({"forgotten": true})));
}

#[tokio::test]
async fn a_request_needs_a_person_their_page_and_enough_scope() {
    let labby = labby().await;
    let fact = json!({"text": "Plans go in the weekly doc"});
    let save = "memory.save";
    assert_eq!(
        labby.send(None, "lab", true, save, fact.clone()).await.0,
        403
    );
    let owner = Some("owner");
    assert_eq!(
        labby.send(owner, "lab", false, save, fact.clone()).await.0,
        403
    );
    let (status, _) = labby
        .send(owner, "lab:read", true, save, fact.clone())
        .await;
    assert_ne!(status, 200, "a caller that may only read saved a fact");
    let off = json!({"on": false});
    let (status, _) = labby
        .send(owner, "lab:read", true, "memory.settings", off)
        .await;
    assert_ne!(status, 200, "a caller that may only read turned memory off");
    for action in ["memory.list", "memory.settings", "help"] {
        let (status, answer) = labby.send(owner, "lab:read", true, action, json!({})).await;
        assert_eq!(status, 200, "{action}: {answer}");
    }
    // Someone who signed in and has no place in this Labby.
    assert_eq!(labby.call("stranger", save, fact).await.0, 404);
}
