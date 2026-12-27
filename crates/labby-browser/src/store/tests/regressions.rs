use super::*;

#[test]
fn accepts_everything_the_extension_is_allowed_to_send() {
    let store = BlockingStore::memory().unwrap();
    let request = store
        .request_pairing("Chrome", extension_id(), vec![7; 32])
        .unwrap();
    let browser = store
        .approve_pairing(&request.id, &request.pairing_fingerprint())
        .unwrap();
    // A leaf 32 levels down, the extension's own depth limit.
    let deep = (0..32).fold(serde_json::json!("leaf"), |inner, _| {
        serde_json::json!([inner])
    });
    let mut observation = CatalogObservation {
        tab_id: 1,
        document_id: "doc".into(),
        origin: "https://example.com".into(),
        sanitized_path: "/".into(),
        // 200 and 128 UTF-16 units are the extension's cuts.
        page_title: "\u{4f60}".repeat(200),
        catalog_revision: 1,
        catalog_fingerprint: "a".repeat(64),
        tools: vec![crate::protocol::ToolDescriptor {
            title: String::new(),
            origin: String::new(),
            name: "\u{4f60}".repeat(128),
            description: "\u{4f60}".repeat(1_000),
            input_schema: deep.clone(),
            annotations: serde_json::Value::Null,
        }],
    };
    store.observe(&browser.id, &observation).unwrap();

    // A catalog just under the byte limit is not pushed over it by its envelope.
    observation.tools[0].input_schema = serde_json::json!({
        "description": "x".repeat(MAX_CATALOG_BYTES - 4_096)
    });
    store.observe(&browser.id, &observation).unwrap();

    for refused in [
        CatalogObservation {
            page_title: "\u{4f60}".repeat(MAX_TITLE_UNITS + 1),
            ..observation.clone()
        },
        CatalogObservation {
            tools: vec![crate::protocol::ToolDescriptor {
                input_schema: serde_json::json!([deep]),
                ..observation.tools[0].clone()
            }],
            ..observation.clone()
        },
        CatalogObservation {
            tools: vec![observation.tools[0].clone(), observation.tools[0].clone()],
            ..observation.clone()
        },
    ] {
        assert_eq!(
            store.observe(&browser.id, &refused).unwrap_err().kind(),
            "invalid_request"
        );
    }
}
