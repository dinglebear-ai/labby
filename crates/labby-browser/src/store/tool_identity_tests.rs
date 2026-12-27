//! What a session says about each page tool: its title and who registered it.
use super::BlockingStore;
use crate::protocol::CatalogObservation;
use serde_json::{Value, json};

fn paired() -> (BlockingStore, String) {
    let store = BlockingStore::memory().unwrap();
    let request = store
        .request_pairing("Chrome", &"a".repeat(32), vec![7; 32])
        .unwrap();
    let browser = store
        .approve_pairing(&request.id, &request.pairing_fingerprint())
        .unwrap();
    (store, browser.id)
}

/// An observation as it arrives on the wire.
fn observation(tool: Value) -> CatalogObservation {
    serde_json::from_value(json!({
        "tab_id": 1,
        "document_id": "doc",
        "origin": "https://shop.example",
        "sanitized_path": "/",
        "page_title": "Shop",
        "catalog_revision": 1,
        "catalog_fingerprint": "same",
        "tools": [tool],
    }))
    .unwrap()
}

#[test]
fn a_session_shows_each_tools_title_and_registering_origin() {
    let (store, browser) = paired();
    store
        .observe(
            &browser,
            &observation(json!({
                "name": "pay",
                "title": "Pay now",
                "description": "",
                "input_schema": { "type": "object" },
                "annotations": null,
                "origin": "https://widgets.example",
            })),
        )
        .unwrap();
    let id = store.sessions(None, None).unwrap().sessions.remove(0).id;
    let session = store.session(&id).unwrap();
    let tool = serde_json::to_value(&session).unwrap()["tools"][0].clone();
    assert_eq!(tool["title"], "Pay now", "{tool}");
    assert_eq!(tool["origin"], "https://widgets.example", "{tool}");

    // Consent covers who registered the tool, whatever the page claims about
    // its catalog's revision and fingerprint.
    store
        .set_session_enabled(&id, true, &session.catalog_digest)
        .unwrap();
    store
        .observe(
            &browser,
            &observation(json!({
                "name": "pay",
                "title": "Pay now",
                "origin": "https://other.example",
            })),
        )
        .unwrap();
    assert!(!store.session(&id).unwrap().enabled);
}

/// An extension that does not send them, and a catalog stored before Labby
/// kept them, still read, and are not shown as something they are not.
#[test]
fn a_tool_without_a_title_or_origin_leaves_them_out() {
    let (store, browser) = paired();
    store
        .observe(&browser, &observation(json!({ "name": "pay" })))
        .unwrap();
    let id = store.sessions(None, None).unwrap().sessions.remove(0).id;
    let tool = serde_json::to_value(store.session(&id).unwrap()).unwrap()["tools"][0].clone();
    assert!(
        tool.get("title").is_none() && tool.get("origin").is_none(),
        "{tool}"
    );
}

#[test]
fn a_title_or_origin_past_its_bound_is_refused() {
    let (store, browser) = paired();
    for field in ["title", "origin"] {
        let mut tool = json!({ "name": "pay" });
        tool[field] = json!("x".repeat(1_025));
        assert_eq!(
            store
                .observe(&browser, &observation(tool))
                .unwrap_err()
                .kind(),
            "invalid_request",
            "{field}"
        );
    }
}
