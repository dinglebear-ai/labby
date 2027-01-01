use super::*;
use crate::mcp::elicitation::default_question;

#[test]
fn a_question_names_the_action_once_and_reaches_the_person() {
    assert_eq!(
        default_question("stash", "stash.delete"),
        "Action `stash.delete` is destructive and cannot be undone."
    );
    assert_eq!(
        default_question("gateway", "remove"),
        "Action `gateway.remove` is destructive and cannot be undone."
    );
    let DestructiveConfirmation::InputRequired(result) =
        destructive_confirmation(&elicitation_request(), "Delete it?", "asked", "asker")
    else {
        panic!("expected input_required");
    };
    let requests = serde_json::to_value(result.input_requests).unwrap();
    assert!(
        requests
            .to_string()
            .contains("Delete it? Set `confirm` to true to proceed.")
    );
}

#[cfg(feature = "gateway")]
fn chatgpt_request(action: &str) -> CallToolRequestParams {
    let mut request = elicitation_request();
    let meta = request.meta.as_mut().unwrap();
    let mut capabilities = meta.client_capabilities().unwrap();
    capabilities.extensions =
        serde_json::from_value(json!({ "openai/elicitation": { "form": {} } })).unwrap();
    meta.set_client_capabilities(capabilities);
    request.arguments = json!({ "action": action }).as_object().cloned();
    request
}

/// openai/mcp-extensions, "Accept Options" and "Multi-Round-Trip Elicitation".
#[cfg(feature = "gateway")]
#[test]
fn an_app_with_openai_forms_gets_a_button_named_after_the_action() {
    for (action, label) in [
        ("stash.delete", "Delete"),
        ("stash.grants.create", "Share"),
        ("gateway.oauth.google_revoke", "Google revoke"),
    ] {
        let mut request = chatgpt_request(action);
        let ask = |request: &_| destructive_confirmation(request, "Sure?", action, "chatgpt");
        let DestructiveConfirmation::InputRequired(result) = ask(&request) else {
            panic!("expected input_required");
        };
        let asked = serde_json::to_value(&result.input_requests).unwrap();
        let params = &asked["destructive_confirmation"]["params"];
        assert_eq!(params["message"], "Sure?");
        assert_eq!(
            params["requestedSchema"],
            json!({ "type": "object", "properties": {} })
        );
        let schema = &params["_meta"]["openai/elicitation"]["requestedSchema"];
        let property = schema["x-openai-accept-options-property"].as_str().unwrap();
        assert_eq!(schema["required"], json!([property]));
        let options = &schema["properties"][property]["oneOf"];
        assert_eq!(options[0]["title"], label);

        request.request_state = result.request_state;
        request.input_responses = Some(BTreeMap::from([(
            "destructive_confirmation".to_owned(),
            json!({ "action": "accept", "content": { property: options[0]["const"] } }),
        )]));
        assert!(matches!(ask(&request), DestructiveConfirmation::Proceed));
    }
}

#[cfg(feature = "gateway")]
#[test]
fn accepting_a_button_form_without_its_button_is_not_a_yes() {
    for content in [
        json!({}),
        json!({ "confirm": true }),
        json!({ "decision": "no" }),
    ] {
        let mut request = chatgpt_request("stash.delete");
        let ask = |request: &_| destructive_confirmation(request, "Sure?", "no-button", "chatgpt");
        let DestructiveConfirmation::InputRequired(result) = ask(&request) else {
            panic!("expected input_required");
        };
        request.request_state = result.request_state;
        request.input_responses = Some(BTreeMap::from([(
            "destructive_confirmation".to_owned(),
            json!({ "action": "accept", "content": content }),
        )]));
        assert!(matches!(ask(&request), DestructiveConfirmation::Refused));
    }
}

/// openai/mcp-extensions: an older client declares only the extension, a
/// 2026-07-28 one declares both.
#[cfg(feature = "gateway")]
#[test]
fn only_an_older_client_gets_a_button_from_the_extension_alone() {
    let mut request = chatgpt_request("stash.delete");
    let mut capabilities = request
        .meta
        .as_ref()
        .unwrap()
        .client_capabilities()
        .unwrap();
    capabilities.elicitation = None;
    let ask = |request: &_| destructive_confirmation(request, "Sure?", "older", "chatgpt");
    let meta = request.meta.as_mut().unwrap();
    meta.set_client_capabilities(capabilities.clone());
    assert!(matches!(ask(&request), DestructiveConfirmation::NotAsked));
    let mut older = RequestMetaObject::new();
    older.set_client_capabilities(capabilities);
    request.meta = Some(older);
    assert!(matches!(
        ask(&request),
        DestructiveConfirmation::InputRequired(_)
    ));
}

/// The setting can change between the question and the answer.
#[cfg(feature = "gateway")]
#[test]
fn an_answer_is_read_as_the_form_that_was_shown() {
    let asked = chatgpt_request("stash.delete");
    let ask = |request: &_| destructive_confirmation(request, "Sure?", "switched", "chatgpt");
    let DestructiveConfirmation::InputRequired(result) = ask(&asked) else {
        panic!("expected input_required");
    };
    let mut answer = elicitation_request();
    answer.arguments = asked.arguments;
    answer.request_state = result.request_state;
    answer.input_responses = Some(BTreeMap::from([(
        "destructive_confirmation".to_owned(),
        json!({ "action": "accept", "content": { "decision": "yes" } }),
    )]));
    assert!(matches!(ask(&answer), DestructiveConfirmation::Proceed));
}
