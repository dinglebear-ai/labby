use super::*;

/// Runs one Labby action through the palette routes as the given caller.
async fn execute_as(
    state: &AppState,
    identity: Option<labby_auth::VerifiedIdentity>,
    scopes: &[&str],
    (service, action): (&str, &str),
    params: Value,
) -> (StatusCode, Value) {
    let id = format!("labby:{service}::{action}");
    let registered = state.registry.service(service).unwrap();
    let spec = super::super::palette_actions(service, registered.actions)
        .iter()
        .find(|spec| spec.name == action)
        .unwrap();
    let fingerprint = labby_action_schema(spec)
        .as_ref()
        .map(stable_json_fingerprint);
    let hash = labby_action_contract_hash(&id, spec, fingerprint.as_deref());
    let auth = AuthContext {
        sub: "palette-user".into(),
        actor_key: None,
        scopes: scopes.iter().map(|scope| (*scope).to_string()).collect(),
        issuer: "test".into(),
        via_session: false,
        csrf_token: None,
        email: None,
    };
    let mut request = Request::builder()
        .method("POST")
        .uri("/execute")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "id": id,
                "params": params,
                "expectedContractHash": hash,
                "confirmDestructive": true,
            })
            .to_string(),
        ))
        .unwrap();
    request.extensions_mut().insert(auth);
    if let Some(identity) = identity {
        request.extensions_mut().insert(identity);
    }
    let response = super::super::routes(state.clone())
        .router
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice::<Value>(&body).unwrap())
}

/// Loadout and protected-route actions carry no admin flag because their
/// policy is decided per caller; the palette applies it like `/v1/gateway`.
#[tokio::test]
async fn palette_gateway_actions_keep_the_callers_authority() {
    let directory = crate::access::test_support::secure_tempdir();
    let config = directory.path().join("config.toml");
    let manager = Arc::new(test_gateway_manager(
        config.clone(),
        GatewayRuntimeHandle::default(),
    ));
    let owner = labby_auth::VerifiedIdentity::local_credential(
        labby_auth::Authenticator::StaticBearer,
        "static-bearer:primary",
    )
    .unwrap();
    let other = labby_auth::VerifiedIdentity::local_credential(
        labby_auth::Authenticator::StaticBearer,
        "static-bearer:other",
    )
    .unwrap();
    let access = Arc::new(
        crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await,
    );
    access
        .bootstrap_owner(
            crate::access::BootstrapOwnerInput::new(owner.clone(), "Local", "Default").unwrap(),
        )
        .await
        .unwrap();
    let state = AppState::from_registry(build_default_registry())
        .with_gateway_manager(Arc::clone(&manager))
        .with_access_runtime(access);
    let list = ("gateway", "gateway.loadout.list");
    let add = ("gateway", "gateway.loadout.add");
    let loadout = json!({"loadout": {"name": "focus", "services": []}});

    for (identity, scopes) in [
        (None, &["lab:admin"][..]),
        (Some(other.clone()), &["lab:read"][..]),
        (Some(other), &["lab"][..]),
        (Some(owner.clone()), &["lab"][..]),
    ] {
        for (action, params) in [(list, json!({})), (add, loadout.clone())] {
            let (status, body) = execute_as(&state, identity.clone(), scopes, action, params).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{scopes:?} {action:?} {body}"
            );
        }
    }
    assert!(!config.exists(), "a refused change must not be written");

    let admin = &["lab:admin"][..];
    let (status, body) = execute_as(&state, Some(owner.clone()), admin, add, loadout.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = execute_as(&state, Some(owner), admin, list, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"][0]["name"], "focus", "{body}");
}
