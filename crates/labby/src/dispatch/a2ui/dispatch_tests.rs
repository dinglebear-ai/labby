use serde_json::{Value, json};

use super::{dispatch, take_surface};
use crate::dispatch::helpers::TestLabHomeGuard;

const BASIC: &str = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

fn hello() -> Value {
    json!([{ "version": "1.0", "createSurface": {
        "surfaceId": "main", "catalogId": BASIC,
        "components": [{ "id": "root", "component": "Text", "text": "Hello" }],
    }}])
}

#[tokio::test]
async fn catalogs_are_listed_with_the_folder_for_more() {
    let home = tempfile::tempdir().unwrap();
    let _home = TestLabHomeGuard::set(home.path().to_path_buf());
    let folder = home.path().join("a2ui/catalogs");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("parts.json"),
        json!({ "catalogId": "urn:example:parts", "protocolVersion": "1.0",
            "title": "Parts", "components": {} })
        .to_string(),
    )
    .unwrap();
    std::fs::write(folder.join("broken.json"), "{").unwrap();
    let listed = dispatch("a2ui.catalogs", json!({})).await.unwrap();
    assert_eq!(listed["folder"], "$LABBY_HOME/a2ui/catalogs");
    assert_eq!(listed["catalogs"][0]["id"], BASIC);
    assert_eq!(listed["catalogs"][0]["components"], 18);
    assert!(listed["catalogs"][0].get("file").is_none());
    assert_eq!(listed["catalogs"][2]["file"], "parts.json");
    assert_eq!(listed["unusable"][0]["file"], "broken.json");
}

#[tokio::test]
async fn a_catalog_is_read_in_short_by_parts_or_whole() {
    let home = tempfile::tempdir().unwrap();
    let _home = TestLabHomeGuard::set(home.path().to_path_buf());
    let read = |more: Value| {
        let mut params = json!({ "catalog": BASIC });
        params
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        dispatch("a2ui.catalog", params)
    };
    let short = read(json!({})).await.unwrap();
    assert!(short["components"]["Text"].is_string());
    assert!(short["functions"]["openUrl"].is_string());
    assert!(short["instructions"].as_str().unwrap().contains("Column"));
    let parts = read(json!({ "components": ["Text"], "functions": ["openUrl"] }))
        .await
        .unwrap();
    assert!(parts["components"]["Text"]["properties"]["text"].is_object());
    assert_eq!(parts["components"].as_object().unwrap().len(), 1);
    assert!(parts["functions"]["openUrl"].is_object());
    assert!(parts["$defs"]["Weight"].is_object(), "{}", parts["$defs"]);
    let whole = read(json!({ "whole": true })).await.unwrap();
    assert_eq!(whole["catalogId"], BASIC);
    for wrong in [json!({ "components": ["Txt"] }), json!({ "parts": [] })] {
        assert_eq!(read(wrong).await.unwrap_err().kind(), "invalid_param");
    }
    let gone = dispatch("a2ui.catalog", json!({ "catalog": "urn:gone" })).await;
    assert!(gone.unwrap_err().user_message().contains(BASIC));
}

#[tokio::test]
async fn messages_may_come_as_text() {
    let home = tempfile::tempdir().unwrap();
    let _home = TestLabHomeGuard::set(home.path().to_path_buf());
    for messages in [hello(), json!(hello().to_string())] {
        let report = dispatch("a2ui.check", json!({ "messages": messages }))
            .await
            .unwrap();
        assert_eq!(report["ok"], true, "{report}");
    }
    for wrong in [json!("not json"), json!({}), json!(null)] {
        let error = dispatch("a2ui.check", json!({ "messages": wrong }))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_param");
    }
}

#[tokio::test]
async fn only_a_surface_without_problems_is_shown() {
    let home = tempfile::tempdir().unwrap();
    let _home = TestLabHomeGuard::set(home.path().to_path_buf());
    let show = |messages: Value, text: &str| {
        dispatch("a2ui.show", json!({ "messages": messages, "text": text }))
    };
    let mut shown = show(hello(), "Hello").await.unwrap();
    let (messages, catalogs) = take_surface(&mut shown).unwrap();
    assert_eq!(json!(messages), hello());
    assert!(catalogs.contains(BASIC));
    assert_eq!(shown["text"], "Hello");
    assert!(shown.get("messages").is_none());

    let mut broken = hello();
    broken[0]["createSurface"]["components"][0]["component"] = json!("Txt");
    let error = show(broken, "Hello").await.unwrap_err();
    assert!(error.user_message().contains("(`root`)"), "{error}");
    assert!(show(hello(), " ").await.is_err());
    let nothing = json!([{ "version": "1.0", "deleteSurface": { "surfaceId": "main" } }]);
    assert!(show(nothing, "Nothing").await.is_err());
}

#[tokio::test]
async fn a_surface_that_waits_for_an_answer_is_not_shown() {
    let home = tempfile::tempdir().unwrap();
    let _home = TestLabHomeGuard::set(home.path().to_path_buf());
    let show = |change: fn(&mut Value)| {
        let mut messages = json!([{ "version": "1.0", "createSurface": {
            "surfaceId": "main", "catalogId": BASIC,
            "components": [
                { "id": "root", "component": "Button", "child": "label",
                  "action": { "functionCall": { "@call": "openUrl",
                      "args": { "url": "https://example.com" } } } },
                { "id": "label", "component": "Text", "text": "More" },
            ],
        }}]);
        change(&mut messages);
        dispatch("a2ui.show", json!({ "messages": messages, "text": "Hi" }))
    };
    show(|_| ()).await.unwrap();
    // Data may look like an event.
    show(|messages| {
        messages[0]["createSurface"]["dataModel"] =
            json!({ "event": { "name": "x" }, "sendDataModel": true });
    })
    .await
    .unwrap();
    let error = show(|messages| {
        messages[0]["createSurface"]["components"][0]["action"] =
            json!({ "event": { "name": "save" } });
    })
    .await
    .unwrap_err();
    assert!(error.user_message().contains("sends an event"), "{error}");
    let error = show(|messages| messages[0]["createSurface"]["sendDataModel"] = json!(true))
        .await
        .unwrap_err();
    assert!(error.user_message().contains("sendDataModel"), "{error}");
}

#[tokio::test]
async fn a_part_comes_with_the_definitions_it_refers_to_in_any_form() {
    let home = tempfile::tempdir().unwrap();
    let _home = TestLabHomeGuard::set(home.path().to_path_buf());
    let folder = home.path().join("a2ui/catalogs");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("parts.json"),
        json!({ "catalogId": "urn:example:parts", "protocolVersion": "1.0",
            "components": { "Card": { "type": "object", "properties": {
                "tone": { "$ref": "catalog.json#/$defs/Tone" },
                "size": { "$ref": "#/$defs/Sizes/properties/small" },
            }}},
            "$defs": {
                "Tone": { "enum": ["good"] },
                "Sizes": { "properties": { "small": { "const": 1 } } },
                "Other": {},
            },
        })
        .to_string(),
    )
    .unwrap();
    let read = dispatch(
        "a2ui.catalog",
        json!({ "catalog": "urn:example:parts", "components": ["Card"] }),
    )
    .await
    .unwrap();
    let mut names: Vec<_> = read["$defs"].as_object().unwrap().keys().collect();
    names.sort();
    assert_eq!(names, ["Sizes", "Tone"]);
}
