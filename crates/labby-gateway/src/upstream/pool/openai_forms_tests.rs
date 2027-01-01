use super::*;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "part": {
                "type": "string",
                "format": "uri",
                "x-openai-input": { "type": "resource", "options": [] }
            }
        },
        "required": ["part"]
    })
}

#[test]
fn an_older_servers_form_reaches_an_older_client_unchanged() {
    let params = json!({ "mode": "form", "message": "Pick", "requestedSchema": schema() });
    let asked = CustomRequest::new(LEGACY_METHOD, Some(params.clone()));
    let Some(InputRequest::Elicitation(form)) = from_older_server(&asked) else {
        unreachable!("a form");
    };
    let ServerRequest::CustomRequest(sent) = for_older_client(form) else {
        unreachable!("the OpenAI method");
    };
    assert_eq!(sent.method, LEGACY_METHOD);
    assert_eq!(sent.params, Some(params));
}

#[test]
fn a_new_client_gets_an_empty_core_schema_and_the_form_in_meta() {
    let form = extended_form("Pick".into(), schema()).expect("form");
    let wire = serde_json::to_value(InputRequest::Elicitation(form)).expect("wire");
    assert_eq!(wire["method"], "elicitation/create");
    assert_eq!(
        wire["params"]["requestedSchema"],
        json!({ "type": "object", "properties": {} })
    );
    assert_eq!(
        wire["params"]["_meta"][ELICITATION_EXTENSION]["requestedSchema"],
        schema()
    );
    // And the form survives Labby reading it from a server.
    let InputRequest::Elicitation(read) = serde_json::from_value(wire).expect("read") else {
        unreachable!("elicitation");
    };
    assert!(is_extended(&read));
}

#[test]
fn a_plain_form_stays_plain() {
    let plain: ElicitRequest = serde_json::from_value(json!({
        "method": "elicitation/create",
        "params": {
            "mode": "form",
            "message": "Sure?",
            "requestedSchema": { "type": "object", "properties": {} }
        }
    }))
    .expect("plain");
    assert!(!is_extended(&plain));
    assert!(matches!(
        for_older_client(plain),
        ServerRequest::ElicitRequest(_)
    ));
}

#[test]
fn support_needs_the_form_mode() {
    let declares = |settings: Value| {
        let mut capabilities = ClientCapabilities::default();
        capabilities.extensions = serde_json::from_value(json!({
            ELICITATION_EXTENSION: settings
        }))
        .expect("extensions");
        supported(&capabilities)
    };
    assert!(declares(json!({ "form": {} })));
    assert!(!declares(json!({})));
    assert!(!supported(&ClientCapabilities::default()));
}

/// Its client declared forms, not links to open.
#[test]
fn a_link_to_open_is_not_a_form_whatever_its_meta_says() {
    let asked: ElicitRequest = serde_json::from_value(json!({
        "method": "elicitation/create",
        "params": {
            "mode": "url",
            "message": "Open",
            "url": "https://example.com",
            "elicitationId": "1",
            "_meta": { (ELICITATION_EXTENSION): { "requestedSchema": schema() } }
        }
    }))
    .expect("request");
    assert!(!is_extended(&asked));
}
