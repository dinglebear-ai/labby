use rmcp::model::{MetaObject, ToolAnnotations};

use super::*;

fn rules(irreversible: &[&str], reversible: &[&str]) -> LabelRules {
    let list = |patterns: &[&str]| patterns.iter().map(|one| (*one).to_owned()).collect();
    LabelRules::new(&LabelsPreferences {
        enabled: Some(true),
        irreversible: list(irreversible),
        reversible: list(reversible),
        sensitive: Vec::new(),
    })
}

fn tool(meta: Value) -> Tool {
    let mut tool = Tool::new("send", "Sends", std::sync::Arc::new(Map::new()));
    tool.meta = serde_json::from_value::<Option<MetaObject>>(meta).unwrap();
    tool
}

fn schemes(schemes: Value) -> Value {
    json!({ PRIMITIVE_ANNOTATIONS_KEY: { "schemes": schemes } })
}

fn label(rules: &LabelRules, tool: &Tool) -> Option<(Undo, &'static str, LabelSource)> {
    undo_label(rules, "mail", "mail::send", tool)
        .map(|label| (label.undo, label.scheme, label.source))
}

fn server() -> LabelSource {
    LabelSource::Server("mail".to_owned())
}

#[test]
fn a_server_can_say_that_a_call_cannot_be_undone() {
    let none = LabelRules::default();
    for (meta, scheme) in [
        (
            json!({ ACTION_METADATA_KEY: {"outcome": "irreversible"} }),
            ACTION_METADATA_KEY,
        ),
        (
            schemes(json!({ UNDO_SCHEME: {"undo": "impossible"} })),
            UNDO_SCHEME,
        ),
        // Saying both is saying that it cannot.
        (
            json!({
                ACTION_METADATA_KEY: {"outcome": "irreversible"},
                PRIMITIVE_ANNOTATIONS_KEY: {"schemes": {
                    UNDO_COST_SCHEME: {"undo": {"tool": "unsend"}}
                }}
            }),
            ACTION_METADATA_KEY,
        ),
    ] {
        assert_eq!(
            label(&none, &tool(meta)),
            Some((Undo::Impossible, scheme, server()))
        );
    }
}

#[test]
fn nothing_short_of_that_counts_as_impossible() {
    let none = LabelRules::default();
    let mut destructive = tool(json!({
        ACTION_METADATA_KEY: {"outcome": "consequential", "requiresReview": true}
    }));
    destructive.annotations = Some(ToolAnnotations::new().destructive(true));
    for silent in [
        destructive,
        tool(Value::Null),
        tool(json!({ ACTION_METADATA_KEY: "irreversible" })),
        tool(schemes(json!({ UNDO_SCHEME: {"undo": "maybe"} }))),
        tool(schemes(json!({ UNDO_COST_SCHEME: {} }))),
        tool(schemes(
            json!({ "webmcp.tool-annotations.v1": {"effectHint": "consequential"} }),
        )),
    ] {
        assert_eq!(label(&none, &silent), None);
    }
    assert_eq!(
        label(
            &none,
            &tool(schemes(
                json!({ UNDO_COST_SCHEME: {"undo": {"tool": "unsend"}} })
            ))
        ),
        Some((Undo::Possible, UNDO_COST_SCHEME, server()))
    );
}

#[test]
fn the_settings_decide_over_the_server_and_impossible_wins() {
    let claimed = tool(json!({ ACTION_METADATA_KEY: {"outcome": "irreversible"} }));
    let plain = tool(Value::Null);
    let settings = |undo| Some((undo, UNDO_SCHEME, LabelSource::Settings));
    assert_eq!(
        label(&rules(&["mail::se*"], &[]), &plain),
        settings(Undo::Impossible)
    );
    assert_eq!(
        label(&rules(&[], &["mail::send"]), &claimed),
        settings(Undo::Possible)
    );
    assert_eq!(
        label(&rules(&["*::send"], &["mail::*"]), &plain),
        settings(Undo::Impossible)
    );
    assert_eq!(label(&rules(&["mail::sen"], &["post::send"]), &plain), None);
}

#[test]
fn a_tool_behind_a_link_matches_under_either_name() {
    let plain = tool(Value::Null);
    for pattern in ["tracker::send", "main::send"] {
        let found = undo_label(&rules(&[pattern], &[]), "main", "tracker::send", &plain);
        assert_eq!(found.map(|label| label.undo), Some(Undo::Impossible));
    }
}

#[test]
fn the_question_hides_secrets_and_says_when_it_is_cut() {
    let label = UndoLabel {
        undo: Undo::Impossible,
        scheme: ACTION_METADATA_KEY,
        value: Value::Null,
        source: server(),
    };
    let arguments = json!({"to": "bo", "password": "hunter2hunter2", "body": ["x".repeat(400), "y".repeat(400), "z".repeat(400), "w".repeat(400), "v".repeat(400)]});
    let question = question("mail::send", arguments.as_object().unwrap(), &label);
    let message = question["params"]["message"].as_str().unwrap();
    assert!(message.contains("`mail::send`"), "{message}");
    assert!(
        message.contains("The server `mail` says so itself"),
        "{message}"
    );
    assert!(!message.contains("hunter2"), "{message}");
    assert!(message.contains("(Shortened: "), "{message}");
    assert!(message.chars().count() < 2000);
    let field = &question["params"]["requestedSchema"];
    assert_eq!(field["properties"]["confirm"]["default"], false);
    assert!(field.get("required").is_none());
}
