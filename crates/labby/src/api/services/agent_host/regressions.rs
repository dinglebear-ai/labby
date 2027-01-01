use super::*;

/// Somebody who is an administrator by a grant here, not by the
/// configuration, can lose that, their access or their session.
#[tokio::test]
async fn an_open_socket_ends_with_a_browsers_session_and_rights() {
    use crate::access::test_support::{browser, fixture, secure_tempdir};
    use labby_auth::types::BrowserSessionRow;

    let directory = secure_tempdir();
    let auth_state = with_oauth(&directory, |_| {}).await;
    let store = auth_state.store.clone();
    let (accounts, access, owner) = fixture().await;
    access
        .provision_allowlisted(
            browser("ana"),
            "ana@corp.example".into(),
            crate::access::AllowedUserRole::Member,
            crate::access::AllowlistAdmission::ConfiguredAdminEmail,
        )
        .await
        .unwrap();
    let ana = access.session_authority(browser("ana")).await.unwrap();
    let administrator = || {
        crate::access::PlatformAdministratorInput::new(owner.clone(), &ana.principal_id).unwrap()
    };
    access
        .grant_platform_administrator(administrator())
        .await
        .unwrap();
    let runtime = AccessRuntime::initialize(accounts.path().join("access.db")).await;
    let state = AppState::new()
        .with_access_runtime(Arc::new(runtime))
        .with_oauth_state(auth_state.clone());

    let now = jiff::Timestamp::now().as_second();
    let session = async |id: &str, expires_at: i64| {
        let row = BrowserSessionRow {
            session_id: id.into(),
            subject: "ana".into(),
            email: Some("ana@corp.example".into()),
            csrf_token: "made-up".into(),
            created_at: now - 3600,
            expires_at,
            project_binding: None,
        };
        store.upsert_browser_session(row).await.unwrap();
    };
    let open = async |id: &str| {
        let cookie = format!("{}={id}", auth_state.config.session_cookie_name);
        opened(&state, &headers(&[("cookie", &cookie)])).await
    };
    let allow = async || {
        (store.add_allowed_user("ana@corp.example", "owner", "member", now))
            .await
            .unwrap();
    };
    allow().await;
    for id in ["first", "second", "third"] {
        session(id, now + 3600).await;
    }
    let (first, second) = (open("first").await, open("second").await);
    for open in [&first, &second] {
        assert!(matches!(open.proof, Proof::Request(..)));
        assert_eq!(open.check().await, EventAuthorityDecision::Current);
    }

    access
        .revoke_platform_administrator(administrator())
        .await
        .unwrap();
    assert_ne!(first.check().await, EventAuthorityDecision::Current);
    access
        .grant_platform_administrator(administrator())
        .await
        .unwrap();
    assert_eq!(first.check().await, EventAuthorityDecision::Current);

    // Signing out ends the sockets of that browser and no other.
    store.revoke_browser_session("first").await.unwrap();
    assert_ne!(first.check().await, EventAuthorityDecision::Current);
    assert_eq!(second.check().await, EventAuthorityDecision::Current);
    store.revoke_browser_session("second").await.unwrap();
    session("second", now - 1).await;
    assert_ne!(second.check().await, EventAuthorityDecision::Current);

    let third = open("third").await;
    assert_eq!(third.check().await, EventAuthorityDecision::Current);
    store.remove_allowed_user("ana@corp.example").await.unwrap();
    assert_ne!(third.check().await, EventAuthorityDecision::Current);
    // Being let in again does not bring the old session back.
    allow().await;
    assert_ne!(third.check().await, EventAuthorityDecision::Current);
}

/// A project credential is asked about itself.
#[tokio::test]
async fn an_open_socket_ends_with_its_project_credential() {
    let (_directory, access, adapter, bound) =
        crate::access::test_support::checked_credential(r#"["lab:admin"]"#).await;
    let state = AppState::new().with_access_credential_adapter(adapter);
    let mut auth = unreadable().1;
    auth.via_session = false;
    let mut extensions = Extensions::new();
    extensions.insert(bound);
    let open = SignedIn::new(&state, &HeaderMap::new(), &auth, &extensions)
        .ok()
        .unwrap();
    assert!(matches!(open.proof, Proof::Product(..)));
    assert_eq!(open.check().await, EventAuthorityDecision::Current);
    let store = access.store().await.unwrap();
    store
        .execute_test_statement(
            "UPDATE project_credentials SET status='revoked',revoked_at=updated_at",
        )
        .await
        .unwrap();
    assert_eq!(open.check().await, EventAuthorityDecision::Revoked);
    assert_eq!(open.ended().await, SIGNED_OUT);
}

/// At a login anyone can use, being suspended ends a client's connection
/// as it ends the renewal of its token.
#[tokio::test]
async fn an_open_socket_ends_when_its_person_is_suspended() {
    use crate::access::test_support::{fixture, secure_tempdir, signed_in_at};
    use labby_auth::config::{GoogleConfig, InboundProviderKind, OidcConfig};

    const LOGIN: &str = "https://login.example.test";
    let directory = secure_tempdir();
    let auth_state = with_oauth(&directory, |config| {
        config.google = GoogleConfig::default();
        config.inbound_provider = Some(InboundProviderKind::Oidc);
        config.oidc = Some(OidcConfig {
            issuer_url: LOGIN.parse().unwrap(),
            client_id: "labby".into(),
        });
    })
    .await;
    let issuer = auth_state.inbound_provider_binding().identity_issuer;
    let now = jiff::Timestamp::now().as_second();
    (auth_state.store)
        .upsert_verified_inbound_identity(&issuer, "owner-subject", "owner@corp.example", now)
        .await
        .unwrap();
    let (accounts, access, _) = fixture().await;
    access
        .provision_allowlisted(
            signed_in_at(LOGIN, "owner-subject"),
            "owner@corp.example".into(),
            crate::access::AllowedUserRole::Member,
            crate::access::AllowlistAdmission::ConfiguredAdminEmail,
        )
        .await
        .unwrap();
    let family = granted(&auth_state).await;
    let runtime = AccessRuntime::initialize(accounts.path().join("access.db")).await;
    let state = AppState::new()
        .with_access_runtime(Arc::new(runtime))
        .with_oauth_state(auth_state.clone());
    let mut open = opened(&state, &access_token(&auth_state, family, 600)).await;
    assert!(matches!(open.proof, Proof::Grant(_)));
    assert_eq!(open.check().await, EventAuthorityDecision::Current);

    access
            .execute_test_statement(
                "UPDATE team_memberships SET status='suspended' WHERE principal_id LIKE 'team-member-%'",
            )
            .await
            .unwrap();
    assert_eq!(open.check().await, EventAuthorityDecision::Revoked);
    access
        .execute_test_statement(
            "UPDATE team_memberships SET status='active' WHERE principal_id LIKE 'team-member-%'",
        )
        .await
        .unwrap();
    assert_eq!(open.check().await, EventAuthorityDecision::Current);
    // While accounts cannot be read, nobody is taken for suspended.
    open.state = unreadable().0.with_oauth_state(auth_state);
    assert_eq!(open.check().await, EventAuthorityDecision::RefreshRequired);
}

/// Its messages would wait in memory for as long as it stays connected.
#[tokio::test]
async fn a_client_that_does_not_read_loses_its_socket() {
    let (inbound, mut from_client) = tokio::sync::mpsc::channel(1);
    let (to_client, outbound) = tokio::sync::mpsc::channel::<String>(1);
    let connection = Connection {
        inbound,
        outbound: outbound.into(),
        dropped: Arc::default(),
    };
    let once = Arc::new(std::sync::Mutex::new(Some(connection)));
    let route = axum::routing::any(move |upgrade: WebSocketUpgrade| async move {
        let connection = once.lock().unwrap().take().unwrap();
        upgrade.on_upgrade(|socket| pump(socket, connection, std::future::pending()))
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let server =
        tokio::spawn(
            async move { axum::serve(listener, axum::Router::new().route("/", route)).await },
        );
    let (_silent, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let more = async { while to_client.send("x".repeat(1 << 20)).await.is_ok() {} };
    // Until the socket is full.
    tokio::time::timeout(std::time::Duration::from_secs(3), more)
        .await
        .unwrap_err();
    assert!(!to_client.is_closed());
    tokio::time::pause();
    tokio::time::sleep(std::time::Duration::from_mins(15)).await;
    assert!(to_client.is_closed());
    assert!(from_client.recv().await.is_none());
    server.abort();
}
/// A Labby whose administrators sign in with OAuth.
async fn with_oauth(
    directory: &tempfile::TempDir,
    change: impl FnOnce(&mut labby_auth::config::AuthConfig),
) -> labby_auth::state::AuthState {
    use labby_auth::config::{AuthConfig, AuthMode, GoogleConfig};

    let root = directory.path().canonicalize().unwrap();
    let key = labby_auth::at_rest::TokenEncryptionKey::from_encoded(&"11".repeat(32));
    let mut config = AuthConfig {
        mode: AuthMode::OAuth,
        public_url: Some("https://lab.example.com".parse().unwrap()),
        sqlite_path: root.join("auth.db"),
        key_path: root.join("auth-key.pem"),
        admin_emails: vec!["owner@corp.example".into()],
        google: GoogleConfig {
            client_id: "client".into(),
            client_secret: "secret".into(),
            callback_url: None,
            callback_path: "/auth/google/callback".into(),
            scopes: vec!["openid".into()],
        },
        token_encryption_key: Some(key.unwrap()),
        ..Default::default()
    };
    change(&mut config);
    labby_auth::state::AuthState::new(config).await.unwrap()
}

const RESOURCE: &str = "https://lab.example.com/mcp";

/// `owner-subject` allowed a client to act for them. Gives the grant.
async fn granted(auth_state: &labby_auth::state::AuthState) -> Option<String> {
    use labby_auth::types::{RefreshTokenRow, RegisteredClient};

    let store = &auth_state.store;
    let now = jiff::Timestamp::now().as_second();
    let client = RegisteredClient {
        client_id: "vml".into(),
        redirect_uris: vec!["http://127.0.0.1:7777/callback".into()],
        created_at: now,
        token_endpoint_auth_method: "none".into(),
        token_endpoint_auth_methods: Vec::new(),
        jwks: None,
        jwks_uri: None,
        dpop_bound_access_tokens: false,
    };
    store.register_client(client).await.unwrap();
    let saved = RefreshTokenRow {
        refresh_token: "made-up".into(),
        client_id: "vml".into(),
        subject: "owner-subject".into(),
        resource: RESOURCE.into(),
        scope: "lab:admin".into(),
        provider_refresh_token: None,
        created_at: now,
        expires_at: now + 3600,
    };
    store.upsert_refresh_token(saved).await.unwrap();
    store.refresh_grant_family("made-up").await.unwrap()
}

/// The header of an access token of `owner-subject` that ends in LASTS
/// seconds.
fn access_token(
    auth_state: &labby_auth::state::AuthState,
    grant_family: Option<String>,
    lasts: i64,
) -> HeaderMap {
    let now = jiff::Timestamp::now().as_second();
    let token = auth_state
        .signing_keys
        .issue_access_token(&labby_auth::jwt::AccessClaims {
            iss: "https://lab.example.com".into(),
            sub: "owner-subject".into(),
            aud: RESOURCE.into(),
            exp: usize::try_from(now + lasts).unwrap(),
            iat: usize::try_from(now - 3600).unwrap(),
            jti: "made-up".into(),
            scope: "lab:admin".into(),
            azp: "vml".into(),
            identity_issuer: Some(auth_state.inbound_provider_binding().identity_issuer),
            grant_family,
            ..Default::default()
        })
        .unwrap();
    headers(&[("authorization", &format!("Bearer {token}"))])
}

/// What a socket opened with SENT asks while it is open.
async fn opened(state: &AppState, sent: &HeaderMap) -> SignedIn {
    let auth_state = state.oauth_state.clone().unwrap();
    let layer = AuthLayer::from_state(auth_state).with_allow_session_cookie(true);
    let mut request = axum::extract::Request::default();
    *request.headers_mut() = sent.clone();
    let mut request = layer.authenticate(request).await.unwrap();
    elevate_request(state, &mut request).await;
    let mut extensions = request.extensions().clone();
    extensions.insert(layer);
    let auth = extensions.get::<AuthContext>().cloned().map(Extension);
    let auth = require_admin(auth).ok().unwrap();
    SignedIn::new(state, sent, &auth, &extensions).ok().unwrap()
}

/// An OAuth client is asked about its grant, not its short-lived token.
#[tokio::test]
async fn an_open_socket_ends_with_its_grant() {
    let directory = crate::access::test_support::secure_tempdir();
    let auth_state = with_oauth(&directory, |_| {}).await;
    let store = auth_state.store.clone();
    let address = async |email: &str| {
        store
            .upsert_google_provider_credential("owner-subject", Some(email), "made-up")
            .await
            .unwrap();
    };
    address("owner@corp.example").await;
    let family = granted(&auth_state).await;
    let state = unreadable().0.with_oauth_state(auth_state.clone());
    let open = async |grant_family: Option<String>| {
        opened(&state, &access_token(&auth_state, grant_family, 600)).await
    };
    let named = open(family).await;
    assert!(matches!(named.proof, Proof::Grant(_)));
    // One that does not name its grant lasts as long as the token.
    let unnamed = open(None).await;
    assert!(matches!(unnamed.proof, Proof::Request(..)));
    let mut over = open(None).await;
    let Proof::Request(_, sent) = &mut over.proof else {
        unreachable!("it names no grant either");
    };
    *sent = access_token(&auth_state, None, -600);
    assert_ne!(over.check().await, EventAuthorityDecision::Current);

    assert_eq!(named.check().await, EventAuthorityDecision::Current);
    address("gone@corp.example").await;
    assert_eq!(named.check().await, EventAuthorityDecision::Revoked);
    address("owner@corp.example").await;
    assert_eq!(named.check().await, EventAuthorityDecision::Current);
    assert!(named.admit().await.is_ok());

    // The access token itself still has minutes to go.
    store.revoke_refresh_token("made-up").await.unwrap();
    assert_eq!(named.check().await, EventAuthorityDecision::Revoked);
    let refused = named.admit().await.unwrap_err().error;
    assert_eq!(refused.kind(), "auth_failed");
    assert!(refused.user_message().contains("signed out"));
    // Both routes ask before they open anything.
    let Proof::Grant(grant) = &named.proof else {
        unreachable!("checked above");
    };
    let router = axum::Router::new()
        .route("/", get(upgrade))
        .route("/peers/{name}", get(peer_upgrade))
        .layer(Extension(grant.clone()))
        .layer(Extension(unreadable().1))
        .with_state(named.state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    for path in ["", "peers/other"] {
        let refused = tokio_tungstenite::connect_async(format!("ws://{address}/{path}")).await;
        let Err(tokio_tungstenite::tungstenite::Error::Http(refused)) = refused else {
            panic!("a sign-in that is over opened /{path}");
        };
        assert_eq!(refused.status(), 401, "/{path}");
    }
    server.abort();
    let list = || {
        let request = serde_json::json!({ "action": "agent_host.accounts.list" });
        Json(serde_json::from_value(request).unwrap())
    };
    let state = State(named.state.clone());
    let admin = Some(Extension(unreadable().1));
    let sent = Some(Extension(grant.clone()));
    let to_device = device_action(
        state.clone(),
        Path("other".into()),
        admin.clone(),
        None,
        sent.clone(),
        list(),
    );
    assert_eq!(to_device.await.unwrap_err().error.kind(), "auth_failed");
    let here = handle_action(state, None, HeaderMap::new(), admin, None, sent, list());
    assert_eq!(here.await.unwrap_err().error.kind(), "auth_failed");
    assert_eq!(unnamed.check().await, EventAuthorityDecision::Current);
    assert_eq!(named.ended().await, SIGNED_OUT);
}

/// What agents may do unasked is a person's to say: not an agent's, whatever
/// it was given.
#[tokio::test]
async fn approval_rules_are_changed_by_a_person_who_signed_in() {
    use crate::access::test_support::browser;

    const REFUSED: &str = "not with an access credential";
    let ask = async |action: &str, scope: &str, session: bool, who: Option<VerifiedIdentity>| {
        let (state, mut auth) = unreadable();
        auth.scopes = vec![scope.into()];
        auth.via_session = session;
        let params = if action == "relay.join" {
            // Another Labby's rules come with its settings.
            serde_json::json!({"code": "made-up", "follow_settings": true})
        } else {
            serde_json::json!({"tool": "Bash", "match": "git status"})
        };
        let request =
            serde_json::json!({"action": format!("agent_host.{action}"), "params": params});
        let request = Json(serde_json::from_value(request).unwrap());
        let (auth, who) = (Some(Extension(auth)), who.map(Extension));
        let refused = handle_action(
            State(state),
            None,
            HeaderMap::new(),
            auth,
            who,
            None,
            request,
        );
        refused
            .await
            .map(|_| ())
            .map_err(|error| error.error.to_string())
    };
    let credential =
        || VerifiedIdentity::local_credential(Authenticator::ProductCredential, "made-up").unwrap();
    for change in [
        "approvals.add",
        "approvals.set",
        "approvals.remove",
        "approvals.import",
        "relay.follow_settings",
        "relay.join",
    ] {
        // An access credential, and a browser's session that came from one.
        // Nor an old token that does not say whose it is.
        for (session, who) in [(false, Some(credential())), (true, None), (false, None)] {
            let refused = ask(change, "lab:admin", session, who).await.unwrap_err();
            assert!(refused.contains(REFUSED), "{change}: {refused}");
        }
        // What an agent's own token and a reader's have.
        for scope in ["lab", "lab:read", "mcp:tools"] {
            let refused = ask(change, scope, true, Some(browser("ana")))
                .await
                .unwrap_err();
            assert!(refused.contains("lab:admin"), "{change}: {refused}");
        }
        // Someone who signed in gets as far as being looked up.
        let other = ask(change, "lab:admin", true, Some(browser("ana")))
            .await
            .unwrap_err();
        assert!(
            !other.contains(REFUSED) && !other.contains("requires"),
            "{change}: {other}"
        );
    }
    // To look is no change.
    let list = ask("approvals.list", "lab:admin", false, Some(credential())).await;
    assert!(list.err().is_none_or(|refused| !refused.contains(REFUSED)));
}

#[test]
fn only_a_person_who_signed_in_answers_an_agent_for_good() {
    use labby_agent_host::host::Rights;
    let credential =
        VerifiedIdentity::local_credential(Authenticator::ProductCredential, "made-up").unwrap();
    let token = VerifiedIdentity::local_credential(Authenticator::StaticBearer, "made-up").unwrap();
    let caller = |via_session: bool| AuthContext {
        sub: "made-up".into(),
        actor_key: None,
        scopes: vec!["lab:admin".into()],
        issuer: "local".into(),
        via_session,
        csrf_token: None,
        email: None,
    };
    for (session, who, may) in [
        (false, Some(&credential), Rights::Once),
        // A browser's session that came from one.
        (true, None, Rights::Once),
        (true, Some(&credential), Rights::Once),
        // This Labby's own token.
        (false, Some(&token), Rights::ForGood),
        // A browser that signed in with it.
        (true, Some(&token), Rights::ForGood),
        // An old token that does not say whose it is.
        (false, None, Rights::Once),
    ] {
        let none = HeaderMap::new();
        assert_eq!(
            rights(&caller(session), who, &none),
            may,
            "{session} {who:?}"
        );
        // A Labby that opens this one for somebody who may not says so.
        let once = HeaderMap::from_iter([(
            axum::http::HeaderName::from_static(accounts::devices::ONCE),
            axum::http::HeaderValue::from_static("1"),
        )]);
        assert_eq!(rights(&caller(session), who, &once), Rights::Once);
    }
}
