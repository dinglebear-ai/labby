#[path = "question.rs"]
mod question;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ElicitationCapability, FormElicitationCapability,
    Implementation, ProtocolVersion, RequestMetaObject,
};
use serde_json::json;

use super::{
    DestructiveConfirmation, MAX_CONFIRMATIONS_PER_OWNER, destructive_confirmation,
    pending_confirmations,
};

fn elicitation_request() -> CallToolRequestParams {
    let capabilities = ClientCapabilities::builder()
        .enable_elicitation_with(
            ElicitationCapability::new().with_form(FormElicitationCapability::new()),
        )
        .build();
    let mut request = CallToolRequestParams::new("danger");
    request.meta = Some(RequestMetaObject::with_client_context(
        ProtocolVersion::V_2026_07_28,
        Implementation::new("test-client", "1.0.0"),
        capabilities,
    ));
    request
}

#[test]
fn destructive_confirmation_state_uses_sdk_signed_format() {
    let DestructiveConfirmation::InputRequired(challenge) = destructive_confirmation(
        &elicitation_request(),
        "Delete it?",
        "signed-binding",
        "signed-owner",
    ) else {
        panic!("expected confirmation");
    };
    assert!(challenge.request_state.unwrap().starts_with("rs2."));
}

#[test]
fn destructive_confirmation_verifies_signature_even_with_matching_pending_entry() {
    let mut request = elicitation_request();
    let DestructiveConfirmation::InputRequired(challenge) =
        destructive_confirmation(&request, "Delete it?", "tamper-binding", "tamper-owner")
    else {
        panic!("expected confirmation");
    };
    let original = challenge.request_state.unwrap();
    let mut tampered = original.clone().into_bytes();
    let index = tampered.iter().rposition(|byte| *byte == b'.').unwrap() + 1;
    tampered[index] = if tampered[index] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).unwrap();
    {
        let mut pending = pending_confirmations().lock().unwrap();
        let entry = pending.remove(&original).unwrap();
        pending.insert(tampered.clone(), entry);
    }
    request.request_state = Some(tampered.clone());
    request.input_responses = Some(BTreeMap::from([(
        "destructive_confirmation".into(),
        json!({"action":"accept", "content":{"confirm":true}}),
    )]));
    assert!(matches!(
        destructive_confirmation(&request, "Delete it?", "tamper-binding", "tamper-owner",),
        DestructiveConfirmation::Refused
    ));
    assert!(
        !pending_confirmations()
            .lock()
            .unwrap()
            .contains_key(&tampered)
    );
}

#[test]
fn destructive_confirmation_uses_server_owned_request_state() {
    let request = elicitation_request();

    let DestructiveConfirmation::InputRequired(result) =
        destructive_confirmation(&request, "Delete it?", "binding-a", "owner-a")
    else {
        panic!("expected input_required");
    };

    assert!(result.request_state.is_some());
    let requests = result.input_requests.expect("inputRequests");
    assert_eq!(requests.len(), 1);
    assert!(requests.contains_key("destructive_confirmation"));
}

#[test]
fn destructive_confirmation_accepts_the_retried_elicitation_response() {
    let mut request = elicitation_request();
    let DestructiveConfirmation::InputRequired(challenge) =
        destructive_confirmation(&request, "Delete it?", "binding-b", "owner-b")
    else {
        panic!("expected input_required");
    };
    request.request_state = challenge.request_state;
    request.input_responses = Some(BTreeMap::from([(
        "destructive_confirmation".to_string(),
        json!({"action": "accept", "content": {"confirm": true}}),
    )]));

    assert!(matches!(
        destructive_confirmation(&request, "Delete it?", "binding-b", "owner-b"),
        DestructiveConfirmation::Proceed
    ));
    assert!(matches!(
        destructive_confirmation(&request, "Delete it?", "binding-b", "owner-b"),
        DestructiveConfirmation::Refused
    ));
}

#[test]
fn confirmation_capacity_is_partitioned_per_owner() {
    let request = elicitation_request();
    let owner = format!("quota-owner-{}", ulid::Ulid::new());
    let mut states = Vec::new();
    for index in 0..MAX_CONFIRMATIONS_PER_OWNER {
        let DestructiveConfirmation::InputRequired(challenge) =
            destructive_confirmation(&request, "Delete it?", &format!("binding-{index}"), &owner)
        else {
            panic!("owner quota rejected too early");
        };
        states.push((challenge.request_state.unwrap(), format!("binding-{index}")));
    }
    assert!(matches!(
        destructive_confirmation(&request, "Delete it?", "overflow", &owner),
        DestructiveConfirmation::AtCapacity
    ));
    let other_owner = format!("other-owner-{}", ulid::Ulid::new());
    assert!(matches!(
        destructive_confirmation(&request, "Delete it?", "other-binding", &other_owner),
        DestructiveConfirmation::InputRequired(_)
    ));

    for (state, binding) in states {
        let mut response = elicitation_request();
        response.request_state = Some(state);
        response.input_responses = Some(BTreeMap::from([(
            "destructive_confirmation".to_string(),
            json!({"action": "decline"}),
        )]));
        assert!(matches!(
            destructive_confirmation(&response, "Delete it?", &binding, &owner),
            DestructiveConfirmation::Refused
        ));
    }
}

#[test]
fn destructive_confirmation_burns_state_on_binding_mismatch() {
    let mut request = elicitation_request();
    let DestructiveConfirmation::InputRequired(challenge) =
        destructive_confirmation(&request, "Delete it?", "binding-original", "owner-c")
    else {
        panic!("expected input_required");
    };
    request.request_state = challenge.request_state;
    request.input_responses = Some(BTreeMap::from([(
        "destructive_confirmation".to_string(),
        json!({"action": "accept", "content": {"confirm": true}}),
    )]));
    assert!(matches!(
        destructive_confirmation(&request, "Delete it?", "binding-changed", "owner-c"),
        DestructiveConfirmation::Refused
    ));
    assert!(matches!(
        destructive_confirmation(&request, "Delete it?", "binding-original", "owner-c"),
        DestructiveConfirmation::Refused
    ));
}

#[test]
fn destructive_confirmation_fails_closed_without_elicitation() {
    let request = CallToolRequestParams::new("danger");

    assert!(matches!(
        destructive_confirmation(&request, "Delete it?", "binding-c", "owner-d"),
        DestructiveConfirmation::NotAsked
    ));
}

#[test]
fn destructive_confirmation_refuses_expired_request_state() {
    let mut request = elicitation_request();
    let DestructiveConfirmation::InputRequired(challenge) =
        destructive_confirmation(&request, "Delete it?", "binding-expired", "owner-expired")
    else {
        panic!("expected input_required");
    };
    let state = challenge.request_state.expect("request state");
    pending_confirmations()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_mut(&state)
        .expect("pending confirmation")
        .expires = Instant::now()
        .checked_sub(Duration::from_millis(1))
        .expect("test clock supports an already-expired confirmation");
    request.request_state = Some(state);
    request.input_responses = Some(BTreeMap::from([(
        "destructive_confirmation".to_string(),
        json!({"action": "accept", "content": {"confirm": true}}),
    )]));

    assert!(matches!(
        destructive_confirmation(&request, "Delete it?", "binding-expired", "owner-expired"),
        DestructiveConfirmation::Refused
    ));
}
