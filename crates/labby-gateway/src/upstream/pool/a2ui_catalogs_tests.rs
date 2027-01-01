use super::super::a2ui::A2UI_EXTENSION_ID;
use super::super::extensions::bounded_passthrough_map;
use super::*;

fn settings(value: Value) -> JsonObject {
    value.as_object().unwrap().clone()
}

#[test]
fn catalogs_of_all_servers_are_advertised_together() {
    let server = |ids: &[&str], inline: bool| {
        settings(
            json!({ "agentCapabilities": { "1.0": { "supportedCatalogIds": ids, "acceptsInlineCatalogs": inline } } }),
        )
    };
    let own = ["basic".to_owned()];
    let (one, two) = (server(&["basic", "one"], true), server(&["two"], true));

    assert_eq!(
        Value::Object(advertised_settings(Some(&own), [&one, &two]).unwrap()),
        json!({ "agentCapabilities": { "1.0": {
            "supportedCatalogIds": ["basic", "one", "two"], "acceptsInlineCatalogs": false
        } } })
    );
    let upstreams_only = advertised_settings(None, [&one, &two]).unwrap();
    assert_eq!(
        upstreams_only["agentCapabilities"]["1.0"]["acceptsInlineCatalogs"],
        true
    );
    // A server that lists no catalogs still has the extension.
    assert_eq!(
        advertised_settings(None, [&JsonObject::new()]),
        Some(JsonObject::new())
    );
    assert_eq!(advertised_settings(None, []), None);
}

#[test]
fn large_inline_catalogs_do_not_take_the_catalog_ids_with_them() {
    let inline = json!([{ "catalogId": "mine", "description": "x".repeat(super::super::extensions::MAX_PASSTHROUGH_SETTINGS_BYTES) }]);
    let client = settings(json!({ "rendererCapabilities": { "1.0": {
        "supportedCatalogIds": ["basic"], "inlineCatalogs": inline
    } } }));
    let kept =
        bounded_passthrough_map(Some([(A2UI_EXTENSION_ID.to_owned(), client)].into())).unwrap();
    assert_eq!(
        kept[A2UI_EXTENSION_ID]["rendererCapabilities"]["1.0"],
        json!({ "supportedCatalogIds": ["basic", "mine"] })
    );

    let small = settings(json!({ "rendererCapabilities": { "1.0": { "inlineCatalogs": [{}] } } }));
    let kept =
        bounded_passthrough_map(Some([(A2UI_EXTENSION_ID.to_owned(), small.clone())].into()))
            .unwrap();
    assert_eq!(kept[A2UI_EXTENSION_ID], small);
}

#[test]
fn a_client_that_names_its_catalogs_only_inline_still_says_which_it_draws() {
    let limit = super::super::extensions::MAX_PASSTHROUGH_SETTINGS_BYTES;
    let bounded = |version: Value| {
        let client = settings(json!({ "rendererCapabilities": { "1.0": version } }));
        bounded_passthrough_map(Some([(A2UI_EXTENSION_ID.to_owned(), client)].into())).unwrap()
            [A2UI_EXTENSION_ID]["rendererCapabilities"]["1.0"]
            .clone()
    };
    let text = "x".repeat(limit);
    assert_eq!(
        bounded(json!({ "inlineCatalogs": [
            { "catalogId": "mine", "description": text },
            { "catalogId": "mine" }, { "catalogId": 7 }, {}, { "catalogId": "other" }
        ] })),
        json!({ "supportedCatalogIds": ["mine", "other"] })
    );

    // More ids than fit: as many as do, and the settings still pass.
    let many: Vec<Value> = (0..2_000)
        .map(|id| json!({ "catalogId": format!("catalog-{id}") }))
        .collect();
    let kept = bounded(json!({ "supportedCatalogIds": ["basic"], "inlineCatalogs": many }));
    let ids = kept["supportedCatalogIds"].as_array().unwrap();
    assert_eq!(ids[..2], [json!("basic"), json!("catalog-0")]);
    assert!(ids.len() > 200, "{}", ids.len());
}
