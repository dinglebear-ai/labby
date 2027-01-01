use serde_json::{Value, json};

use super::super::catalogs::{Catalog, Catalogs};
use super::{Report, check};

const BASIC: &str = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

fn surface(components: Value) -> Vec<Value> {
    vec![json!({
        "version": "1.0",
        "createSurface": { "surfaceId": "main", "catalogId": BASIC, "components": components },
    })]
}

fn checked(messages: &[Value]) -> Report {
    check(messages, &Catalogs::with(Vec::new()))
}

fn problems(report: &Report) -> Vec<String> {
    report
        .problems
        .iter()
        .map(|found| format!("{} {}", found.at, found.what))
        .collect()
}

/// The one problem, which must be at `at` and say `what`.
#[track_caller]
fn assert_problem(report: &Report, at: &str, what: &str) {
    let found = problems(report);
    assert!(!report.ok);
    assert!(
        found.len() == 1 && found[0].starts_with(&format!("{at} ")) && found[0].contains(what),
        "expected `{what}` at {at}, got {found:#?}"
    );
}

#[test]
fn a_surface_with_data_functions_and_a_repeated_part_is_fine() {
    let report = checked(&[
        json!({ "version": "1.0", "createSurface": {
            "surfaceId": "main", "catalogId": BASIC,
            "components": [
                { "id": "root", "component": "Column", "children": ["title", "list", "more"] },
                { "id": "title", "component": "Text",
                  "text": { "@call": "formatString", "args": { "value": "Hello ${/name}" } },
                  "@accessibility": { "label": "Title" } },
                { "id": "list", "component": "List",
                  "children": { "path": "/rows", "componentId": "row" } },
                { "id": "row", "component": "Text", "text": { "@path": "label" } },
                { "id": "more", "component": "Button", "child": "more_text",
                  "action": { "functionCall": {
                      "@call": "openUrl", "args": { "url": "https://example.com" } } } },
                { "id": "more_text", "component": "Text", "text": "More" },
            ],
        }}),
        json!({ "version": "1.0", "updateDataModel": {
            "surfaceId": "main", "value": { "name": "Ada", "rows": [{ "label": "One" }] },
        }}),
    ]);
    assert_eq!(problems(&report), Vec::<String>::new());
    assert!(report.ok);
    assert_eq!(report.surfaces, ["main"]);
    assert_eq!(report.catalogs, [BASIC]);
    assert!(report.notes.is_empty(), "{:?}", report.notes);
}

#[test]
fn a_message_that_is_none_is_named() {
    assert_problem(&checked(&[]), "", "no messages");
    assert_problem(&checked(&[json!("hi")]), "/0", "is an object");
    assert_problem(
        &checked(&[json!({ "version": "1.0", "drawSurface": {} })]),
        "/0",
        "has one of `createSurface`",
    );
    let mut old = surface(json!([{ "id": "root", "component": "Text", "text": "Hi" }]));
    old[0]["version"] = json!("0.9");
    assert_problem(&checked(&old), "/0", r#""version": "1.0""#);
    let mut extra = surface(json!([{ "id": "root", "component": "Text", "text": "Hi" }]));
    extra[0]["createSurface"]["theme"] = json!("dark");
    assert_problem(&checked(&extra), "/0/createSurface", "theme");
}

#[test]
fn a_component_must_fit_its_catalog() {
    assert_problem(
        &checked(&surface(
            json!([{ "id": "root", "component": "Txt", "text": "Hi" }]),
        )),
        "/0/createSurface/components/0/component",
        "has no component `Txt`",
    );
    assert_problem(
        &checked(&surface(json!([{ "id": "root", "component": "Text" }]))),
        "/0/createSurface/components/0",
        "\"text\" is a required property",
    );
    assert_problem(
        &checked(&surface(json!([
            { "id": "root", "component": "Text", "text": "Hi", "colour": "red" },
        ]))),
        "/0/createSurface/components/0",
        "colour",
    );
    assert_problem(
        &checked(&surface(json!([
            { "id": "root", "component": "Text", "text": "Hi", "variant": "shout" },
        ]))),
        "/0/createSurface/components/0/variant",
        "shout",
    );
    assert_problem(
        &checked(&surface(json!([{ "id": "root", "text": "Hi" }]))),
        "/0/createSurface/components/0",
        "says which one",
    );
}

#[test]
fn a_function_call_must_fit_its_catalog() {
    let text = |call: Value| {
        checked(&surface(
            json!([{ "id": "root", "component": "Text", "text": call }]),
        ))
    };
    assert_problem(
        &text(json!({ "@call": "shout", "args": {} })),
        "/0/createSurface/components/0/text",
        "has no function `shout`",
    );
    let report = text(json!({ "@call": "formatString", "args": { "text": "Hi" } }));
    assert!(
        problems(&report)
            .iter()
            .any(|found| found.starts_with("/0/createSurface/components/0/text/args")),
        "{report:#?}"
    );
}

#[test]
fn the_components_must_form_one_tree() {
    assert_problem(
        &checked(&surface(
            json!([{ "id": "top", "component": "Text", "text": "Hi" }]),
        )),
        "/0/createSurface",
        "no component with the id `root`",
    );
    assert_problem(
        &checked(&surface(
            json!([{ "id": "root", "component": "Card", "child": "gone" }]),
        )),
        "/0/createSurface/components/0",
        "no component `gone`",
    );
    assert_problem(
        &checked(&surface(json!([
            { "id": "root", "component": "Card", "child": "inner" },
            { "id": "inner", "component": "Column", "children": ["root"] },
        ]))),
        "/0/createSurface/components/1",
        "inside itself",
    );
    assert_problem(
        &checked(&surface(json!([
            { "id": "root", "component": "Text", "text": "One" },
            { "id": "root", "component": "Text", "text": "Two" },
        ]))),
        "/0/createSurface/components/1",
        "used twice",
    );
    let report = checked(&surface(json!([
        { "id": "root", "component": "Text", "text": "Hi" },
        { "id": "left", "component": "Text", "text": "Out" },
    ])));
    assert!(report.ok);
    assert_eq!(report.notes[0].component.as_deref(), Some("left"));
}

#[test]
fn a_part_held_in_a_nested_list_counts() {
    let report = checked(&surface(json!([
        { "id": "root", "component": "Tabs", "tabs": [{ "title": "One", "child": "gone" }] },
    ])));
    assert_problem(
        &report,
        "/0/createSurface/components/0",
        "no component `gone`",
    );
}

#[test]
fn messages_apply_in_order() {
    let root = json!([{ "id": "root", "component": "Text", "text": "Hi" }]);
    let update = json!({ "version": "1.0", "updateComponents": {
        "surfaceId": "main", "components": root,
    }});
    assert_problem(
        &checked(std::slice::from_ref(&update)),
        "/0/updateComponents",
        "no surface `main`",
    );
    let bare = json!({ "version": "1.0", "createSurface": {
        "surfaceId": "main", "catalogId": BASIC,
    }});
    assert!(checked(&[bare.clone(), update.clone()]).ok);
    assert_problem(
        &checked(&[bare.clone(), update.clone(), bare.clone()]),
        "/2/createSurface",
        "there already",
    );
    let delete = json!({ "version": "1.0", "deleteSurface": { "surfaceId": "main" } });
    let report = checked(&[bare, update, delete]);
    assert!(report.ok && report.surfaces.is_empty(), "{report:?}");
}

/// A catalog of another app: its `$id` is a URN and it allows no extra keys.
fn own_catalog() -> Catalog {
    Catalog::parse(
        &json!({
            "$id": "urn:example:parts:v1",
            "catalogId": "urn:example:parts:v1",
            "protocolVersion": "1.0",
            "components": {
                "Menu": {
                    "type": "object",
                    "allowedChildren": ["MenuItem"],
                    "properties": {
                        "component": { "const": "Menu" },
                        "items": { "$ref": "#/$defs/Items" },
                    },
                    "required": ["component"],
                    "additionalProperties": false,
                },
                "MenuItem": {
                    "type": "object",
                    "allowedParents": ["Menu"],
                    "properties": {
                        "component": { "const": "MenuItem" },
                        "label": { "$ref": "common_types.json#/$defs/DynamicString" },
                    },
                    "required": ["component", "label"],
                    "additionalProperties": false,
                },
            },
            "$defs": { "Items": { "$ref": "common_types.json#/$defs/ChildList" } },
        })
        .to_string(),
        Some("parts.json".to_owned()),
    )
    .unwrap()
}

#[test]
fn another_apps_catalog_and_its_nesting_rules_apply() {
    let check = |components: Value| {
        let messages = [json!({ "version": "1.0", "createSurface": {
            "surfaceId": "main", "catalogId": "urn:example:parts:v1", "components": components,
        }})];
        check(&messages, &Catalogs::with(vec![own_catalog()]))
    };
    let report = check(json!([
        { "id": "root", "component": "Menu", "items": ["one"] },
        { "id": "one", "component": "MenuItem", "label": "One" },
    ]));
    assert!(report.ok, "{report:#?}");
    assert_problem(
        &check(json!([
            { "id": "root", "component": "Menu", "items": ["one"] },
            { "id": "one", "component": "Text", "@catalogId": BASIC, "text": "One" },
        ])),
        "/0/createSurface/components/1",
        "`Text` cannot be inside `Menu`",
    );
    assert_problem(
        &check(json!([{ "id": "root", "component": "MenuItem", "label": "One" }])),
        "/0/createSurface/components/0",
        "`MenuItem` cannot be inside `Surface`",
    );
}

#[test]
fn a_catalog_that_labby_lacks_is_named_once() {
    let messages = [json!({ "version": "1.0", "createSurface": {
        "surfaceId": "main", "catalogId": "urn:example:gone",
        "components": [{ "id": "root", "component": "Text", "text": "Hi" }],
    }})];
    let report = checked(&messages);
    assert_problem(&report, "/0/createSurface/catalogId", "no catalog");
    assert_eq!(report.catalogs, ["urn:example:gone"]);
}

#[test]
fn a_long_list_of_problems_is_cut() {
    let components: Vec<_> = (0..200)
        .map(|index| json!({ "id": format!("c{index}"), "component": "Nope" }))
        .collect();
    let report = checked(&surface(json!(components)));
    assert_eq!(report.problems.len(), super::MAX_FINDINGS);
    assert!(report.more);
}

#[test]
fn a_deep_tree_is_followed_without_recursion() {
    let mut components: Vec<_> = (0..20_000)
        .map(|index| {
            let id = if index == 0 {
                "root".to_owned()
            } else {
                format!("c{index}")
            };
            json!({ "id": id, "component": "Card", "child": format!("c{}", index + 1) })
        })
        .collect();
    components.push(json!({ "id": "c20000", "component": "Text", "text": "End" }));
    assert!(checked(&surface(json!(components))).ok);
}

#[test]
fn a_schema_may_not_lead_outside() {
    for reference in [
        "https://example.com/other.json#/$defs/A",
        "file:///etc/passwd",
    ] {
        let error = super::CatalogSchemas::new(&json!({
            "components": { "A": { "$ref": reference } },
        }))
        .err()
        .unwrap();
        assert!(error.contains("refers to"), "{error}");
    }
}

#[test]
fn a_function_is_called_only_by_who_may() {
    let open = json!({ "@call": "openUrl", "args": { "url": "https://example.com" } });
    // While the client draws, no person has asked for anything.
    assert_problem(
        &checked(&surface(
            json!([{ "id": "root", "component": "Text", "text": open }]),
        )),
        "/0/createSurface/components/0/text",
        "only an action of the person",
    );
    assert_problem(
        &checked(&surface(json!([
            { "id": "root", "component": "Text", "text": "Hi",
              "@accessibility": { "label": { "@call": "shout", "args": {} } } },
        ]))),
        "/0/createSurface/components/0/@accessibility/label",
        "has no function `shout`",
    );
    let message = json!({ "version": "1.0", "callRendererFunction": {
        "functionCallId": "one", "surfaceId": "main",
        "callFunction": { "@call": "openUrl", "catalogId": BASIC,
            "args": { "url": "https://example.com" } },
    }});
    let mut messages = surface(json!([{ "id": "root", "component": "Text", "text": "Hi" }]));
    messages.push(message);
    let report = checked(&messages);
    assert!(
        problems(&report)
            .iter()
            .any(|found| found.contains("only the client can call")),
        "{report:#?}"
    );
}

#[test]
fn a_function_without_a_catalog_is_the_surfaces() {
    let menu = |default: Option<&str>| {
        let mut create = json!({
            "surfaceId": "main",
            "components": [
                { "id": "root", "component": "Menu", "@catalogId": "urn:example:parts:v1",
                  "items": ["one"] },
                { "id": "one", "component": "MenuItem", "@catalogId": "urn:example:parts:v1",
                  "label": { "@call": "formatString", "args": { "value": "One" } } },
            ],
        });
        if let Some(default) = default {
            create["catalogId"] = json!(default);
        }
        check(
            &[json!({ "version": "1.0", "createSurface": create })],
            &Catalogs::with(vec![own_catalog()]),
        )
    };
    let report = menu(Some(BASIC));
    assert!(report.ok, "{report:#?}");
    assert_problem(
        &menu(None),
        "/0/createSurface/components/1/label",
        "has no catalog",
    );
}

#[test]
fn a_schema_that_refers_to_itself_ends() {
    let catalog = Catalog::parse(
        &json!({
            "catalogId": "urn:example:loop", "protocolVersion": "1.0",
            "components": { "Tree": {
                "type": "object",
                "properties": {
                    "component": { "const": "Tree" },
                    "rows": { "$ref": "#/$defs/Rows" },
                },
                "required": ["component"],
            }},
            "$defs": { "Rows": { "anyOf": [
                { "$ref": "common_types.json#/$defs/ComponentId" },
                { "type": "array", "items": { "$ref": "#/$defs/Rows" } },
                { "type": "object", "additionalProperties": { "$ref": "#/$defs/Rows" } },
            ]}},
        })
        .to_string(),
        None,
    )
    .unwrap();
    let messages = [json!({ "version": "1.0", "createSurface": {
        "surfaceId": "main", "catalogId": "urn:example:loop",
        "components": [{ "id": "root", "component": "Tree", "rows": [["gone"]] }],
    }})];
    assert_problem(
        &check(&messages, &Catalogs::with(vec![catalog])),
        "/0/createSurface/components/0",
        "no component `gone`",
    );
}
