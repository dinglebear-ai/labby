use super::*;

#[test]
fn a_declined_confirmation_reports_a_cancellation_without_side_effects() {
    let error = cancelled_by_user("`gateway.remove`").to_agent_value();
    assert_eq!(error["kind"], "cancelled");
    assert_eq!(
        error["message"],
        "You cancelled `gateway.remove`. Nothing was changed."
    );
    assert_eq!(error["origin"], "policy");
    assert_eq!(error["side_effects"], "none_expected");
    assert_eq!(error["recovery"]["action"], "do_not_retry");
    assert_eq!(error["recovery"]["same_arguments"], "never");
}

#[test]
fn confirmation_names_the_server_it_reaches() {
    assert_eq!(
        confirmation_prompt(None, "snippets", "snippets.remove"),
        "snippets action `snippets.remove` is destructive. Continue?"
    );
    assert_eq!(
        confirmation_prompt(Some("http://labby.test/"), "snippets", "snippets.remove"),
        "snippets action `snippets.remove` on the Labby server http://labby.test/ is destructive. Continue?"
    );
}

#[test]
fn previews_mask_bare_secrets_in_stdio_commands_and_keep_other_arguments_exact() {
    let script = "set -e\n  exec   server --port 80";
    let params = serde_json::json!({
        "command": "env postgres://user:unique-command-password@db/app",
        "argv": ["glpat-uniqueArgvToken1234567"],
        "args": [
            "postgres://user:unique-database-password@db/app",
            "--dsn=mysql://user:unique-flag-password@db/app",
            "sk-ant-api03-uniqueProviderKey",
            "ghp_uniqueGithubToken",
            "",
            script,
        ],
    });
    let preview = diagnostic_value(&params, 16 * 1024);
    assert!(!preview.to_string().contains("unique"), "{preview}");
    assert_eq!(preview["command"], "env [REDACTED]db/app");
    assert_eq!(
        preview["args"],
        json!([
            "[REDACTED]db/app",
            "--dsn=[REDACTED]db/app",
            "[REDACTED]",
            "[REDACTED]",
            "",
            script,
        ])
    );
}

#[test]
fn previews_mask_credentials_in_websocket_addresses() {
    let params = serde_json::json!({
        "url": "wss://user:unique-password@example.invalid/mcp?token=unique-token&page=2",
        "agent_host_url": "ws://user:unique-password@example.invalid/v1/agent-host",
    });
    assert_eq!(
        diagnostic_value(&params, 16 * 1024),
        json!({
            "url": "wss://example.invalid/mcp?token=[redacted]&page=2",
            "agent_host_url": "ws://example.invalid/v1/agent-host",
        })
    );
    for exact in [
        "example.invalid/mcp",
        "git@example.invalid:team/skills.git",
        "ssh://git@example.invalid/team/skills.git",
    ] {
        let params = serde_json::json!({"url": exact});
        assert_eq!(diagnostic_value(&params, 1024), params);
    }
    assert_eq!(
        diagnostic_value(
            &serde_json::json!({"url": "ssh://git:unique-password@example.invalid/skills"}),
            1024
        ),
        json!({"url": "[REDACTED]example.invalid/skills"})
    );
}
