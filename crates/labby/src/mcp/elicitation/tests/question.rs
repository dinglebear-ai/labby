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
