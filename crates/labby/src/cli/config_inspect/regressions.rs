use super::*;

#[test]
fn check_warns_about_a_retired_section_but_not_a_foreign_table() {
    assert_eq!(
        ignored_key_warnings("[phoenix]\nenabled = true\n\n[vendor.example]\nenabled = true\n"),
        [json!({
            "key": "phoenix",
            "message": "config.toml section `phoenix` was removed and is ignored",
        })]
    );
}

#[test]
fn configuration_masks_agent_environment_values_and_arguments() {
    let raw = r#"
[agent_host.house-agent]
command = "house-agent"
args = ["--acp", "postgres://agent:unique-database-password@db.invalid/app"]
env = { HOUSE_LOGIN = "unique-opaque-credential" }

[agent_host.claude]
command = "claude-adapter"
env = { HOUSE_LOGIN = "unique-claude-credential" }

[agent_host.codex]
command = "codex-adapter"
env = { HOUSE_LOGIN = "unique-codex-credential" }
"#;
    let config = crate::config::parse_snapshot(raw).unwrap();
    let output = diagnostic_config(config).unwrap();
    assert!(!output.to_string().contains("unique"), "{output}");
    for name in ["house-agent", "claude", "codex"] {
        assert_eq!(
            output["agent_host"][name]["env"],
            json!({"HOUSE_LOGIN": "[redacted]"})
        );
    }
    let agent = &output["agent_host"]["house-agent"];
    assert_eq!(agent["command"], "house-agent");
    assert_eq!(agent["args"], json!(["--acp", "[REDACTED]db.invalid/app"]));
}
