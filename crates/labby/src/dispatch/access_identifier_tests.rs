//! Creating something under an id that is already in use is a conflict, not an
//! outage of the access store.

use serde_json::{Value, json};

use super::{AccessDispatchContext, dispatch};
use crate::access::test_support::fixture;
use crate::access::{AccessStore, AuthorityCeiling};
use crate::dispatch::error::ToolError;

async fn as_owner(
    store: &AccessStore,
    owner: &labby_auth::VerifiedIdentity,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    let context = AccessDispatchContext {
        store: store.clone(),
        sign_ins: None,
        identity: owner.clone(),
        ceiling: AuthorityCeiling::trusted_local(),
        installation_id: "installation".into(),
        #[cfg(feature = "gateway")]
        gateway_manager: None,
    };
    dispatch(context, action, params).await
}

fn assert_conflict(error: &ToolError, existing: &str) {
    let envelope = error.to_agent_value();
    assert_eq!(envelope["kind"], "conflict", "{envelope}");
    assert_eq!(envelope["existing_id"], existing, "{envelope}");
    assert_eq!(envelope["recovery"]["action"], "revise_and_retry");
    let message = envelope["message"].as_str().unwrap();
    assert!(message.contains("already exists"), "{message}");
}

#[tokio::test]
async fn a_team_id_in_use_is_a_conflict() {
    let (_directory, store, owner) = fixture().await;
    let create = async |team_id: &str, name: &str| {
        let params = json!({"team_id": team_id, "name": name});
        as_owner(&store, &owner, "access.team.create", params).await
    };
    create("design", "Design").await.unwrap();
    assert_conflict(&create("design", "Other").await.unwrap_err(), "team");
    // Names may repeat; only the id is unique.
    create("design-2", "Design").await.unwrap();

    let teams = as_owner(&store, &owner, "access.team.list", json!({}))
        .await
        .unwrap()
        .to_string();
    assert!(!teams.contains("Other"), "{teams}");
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn a_binding_id_in_use_is_a_conflict() {
    let (_directory, store, owner) = fixture().await;
    let bind = async |upstream: &str, binding_id: &str| {
        let params = json!({
            "team_id": "bootstrap-initial-team",
            "upstream_name": upstream,
            "binding_id": binding_id,
        });
        as_owner(&store, &owner, "access.gateway_credential.bind", params).await
    };
    bind("github", "binding-1").await.unwrap();
    let taken = bind("linear", "binding-1").await.unwrap_err();
    assert_conflict(&taken, "gateway_credential_binding");

    // The same upstream may keep its id when its credential rotates, and may
    // not take over the id of another upstream.
    let rotated = bind("github", "binding-1").await.unwrap();
    assert_eq!(rotated["generation"], 2, "{rotated}");
    bind("linear", "binding-2").await.unwrap();
    let taken = bind("linear", "binding-1").await.unwrap_err();
    assert_conflict(&taken, "gateway_credential_binding");
}
