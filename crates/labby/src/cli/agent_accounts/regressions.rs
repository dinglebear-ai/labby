use super::*;

#[test]
fn a_removal_says_that_running_chats_go_on_until_their_agent_stops() {
    for account in [
        json!({"provider": "claude", "machine_login": false}),
        json!({"provider": "codex", "machine_login": false}),
        json!({"provider": "codex", "machine_login": true}),
    ] {
        let note = removal_note(&account);
        assert!(
            note.contains("go on with the login until their agent stops"),
            "{note}"
        );
    }
}
