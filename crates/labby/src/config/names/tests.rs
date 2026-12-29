use serde_json::json;

use super::*;

fn from(vars: &'static [(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    move |name| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    }
}

#[test]
fn a_value_only_in_the_file_reaches_the_code_that_reads_the_variable() {
    let file = json!({"code_mode": {"runner": {"pool_size": 4}, "journal": false}});
    let settled = work_out(&file, from(&[]));
    assert_eq!(
        settled.variables,
        vec![
            ("LABBY_CODE_MODE_POOL_SIZE", "4".to_owned()),
            ("LABBY_CODE_MODE_JOURNAL_DISABLED", "1".to_owned()),
        ]
    );
}

#[test]
fn a_variable_wins_over_the_file_and_no_value_is_named() {
    let settled = work_out(
        &json!({"mcp": {"port": 9000}}),
        from(&[("LABBY_MCP_HTTP_PORT", "8765")]),
    );
    assert!(settled.variables.is_empty());
    let text: String = settled.notes.iter().map(ToString::to_string).collect();
    assert!(text.contains("Labby uses LABBY_MCP_HTTP_PORT"));
    assert!(!text.contains("8765") && !text.contains("9000"));
}

#[test]
fn an_unreadable_number_falls_to_the_file() {
    let settled = work_out(
        &json!({"mcp": {"port": 9000}}),
        from(&[("LABBY_MCP_HTTP_PORT", "87x")]),
    );
    assert_eq!(
        settled.variables,
        vec![("LABBY_MCP_HTTP_PORT", "9000".to_owned())]
    );
}
