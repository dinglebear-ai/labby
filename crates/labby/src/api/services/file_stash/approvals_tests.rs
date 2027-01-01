use super::*;
use labby_auth::Authenticator;
use tower::ServiceExt as _;

struct Labby {
    state: AppState,
    identity: VerifiedIdentity,
    person: crate::access::AccessPrincipalId,
    _directory: tempfile::TempDir,
}

async fn labby() -> Labby {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = std::fs::canonicalize(directory.path()).unwrap();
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
    let person = access
        .resolve_file_stash_principal(identity.clone())
        .await
        .unwrap();
    let stash = Arc::new(crate::file_stash::FileStashRuntime::initialize(root.join("stash")).await);
    let state = AppState::new()
        .with_access_runtime(access)
        .with_file_stash_runtime(stash);
    Labby {
        state,
        identity,
        person,
        _directory: directory,
    }
}

impl Labby {
    fn ask(&self, person: &str) -> String {
        let asked = self
            .state
            .file_stash_runtime
            .approvals()
            .ask(person, "call", "Delete it?");
        let crate::file_stash::Asked::Waiting { id, .. } = asked else {
            panic!("not waiting: {asked:?}");
        };
        id
    }

    /// The status and the body of a request by someone who did or did not sign
    /// in with a browser.
    async fn send(
        &self,
        via_session: bool,
        id: &str,
        body: Option<&str>,
        csrf: bool,
    ) -> (u16, serde_json::Value) {
        let auth = AuthContext {
            sub: "owner".into(),
            issuer: "https://accounts.google.com".into(),
            scopes: vec!["lab".into(), "lab:admin".into()],
            actor_key: None,
            email: None,
            via_session,
            csrf_token: via_session.then(|| "token".into()),
        };
        let mut request = axum::http::Request::builder()
            .uri(format!("/v1/stash/approvals/{id}"))
            .header("content-type", "application/json");
        if body.is_some() {
            request = request.method("POST");
        }
        if csrf {
            request = request.header("x-csrf-token", "token");
        }
        let body = Body::from(body.unwrap_or_default().to_owned());
        let response = axum::Router::new()
            .nest("/v1/stash", routes(self.state.clone()).router)
            .with_state(self.state.clone())
            .layer(axum::Extension(self.identity.clone()))
            .layer(axum::Extension(auth))
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }
}

const YES: Option<&str> = Some(r#"{"approve":true}"#);

#[tokio::test]
async fn only_the_person_in_a_signed_in_browser_answers() {
    let labby = labby().await;
    let id = labby.ask(labby.person.as_str());
    let foreign = labby.ask("someone-else");

    // An agent's token, whatever its scopes, finds nothing to answer.
    assert_eq!(labby.send(false, &id, None, false).await.0, 404);
    assert_eq!(labby.send(false, &id, YES, true).await.0, 404);
    // Nor does the person for what someone else was asked.
    assert_eq!(labby.send(true, &foreign, None, false).await.0, 404);
    assert_eq!(labby.send(true, &foreign, YES, true).await.0, 404);
    // Another site cannot answer through the person's browser.
    let (status, _) = labby.send(true, &id, YES, false).await;
    assert!((400..500).contains(&status), "{status}");

    let (status, seen) = labby.send(true, &id, None, false).await;
    assert_eq!(status, 200, "{seen}");
    assert_eq!(seen["question"], "Delete it?");
    assert_eq!(seen["state"], "waiting");
    let (status, answered) = labby.send(true, &id, YES, true).await;
    assert_eq!(status, 200, "{answered}");
    assert_eq!(answered["state"], "approved");
    labby.state.file_stash_runtime.shutdown().await;
}
