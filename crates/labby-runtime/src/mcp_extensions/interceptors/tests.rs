use super::*;

fn parse(text: &str) -> InterceptorsConfig {
    toml::from_str(text).expect("valid settings")
}

#[test]
fn nothing_runs_by_default_or_while_switched_off() {
    assert!(!InterceptorsConfig::default().is_active());
    let listed = parse("[[use]]\nserver = \"guard\"\nname = \"pii\"\n");
    assert!(!listed.is_active(), "listed but not enabled");
    assert!(!parse("enabled = true").is_active(), "enabled, none listed");
}

#[test]
fn every_policy_field_reads_from_toml() {
    let config = parse(
        r#"
        enabled = true
        total_timeout_ms = 9000
        [[use]]
        server = "guard"
        name = "pii"
        only_servers = ["github", "labby"]
        mode = "audit"
        fail_open = true
        timeout_ms = 250
        priority = { request = -5 }
        hooks = [{ events = ["tools/call"], phase = "request" }]
        config = { patterns = ["email"] }
        "#,
    );
    config.validate().expect("valid");
    let entry = &config.entries[0];
    assert_eq!(entry.mode, Some(InterceptorMode::Audit));
    let priority = entry.priority.expect("priority");
    assert_eq!(priority.for_phase(InterceptorPhase::Request), -5);
    assert_eq!(priority.for_phase(InterceptorPhase::Response), 0);
    let hook = &entry.hooks.as_ref().expect("hooks")[0];
    assert!(hook.covers("tools/call", InterceptorPhase::Request));
    assert!(!hook.covers("tools/call", InterceptorPhase::Response));
    assert!(!hook.covers("prompts/get", InterceptorPhase::Request));
}

#[test]
fn a_misspelt_setting_is_refused_instead_of_ignored() {
    assert!(toml::from_str::<InterceptorsConfig>("enabeld = true").is_err());
    assert!(
        toml::from_str::<InterceptorsConfig>(
            "[[use]]\nserver = \"g\"\nname = \"n\"\nfailopen = true\n"
        )
        .is_err()
    );
}

#[test]
fn settings_that_could_not_work_are_refused() {
    for (text, setting) in [
        (
            "total_timeout_ms = 0",
            "mcp.extensions.interceptors.total_timeout_ms",
        ),
        (
            "[[use]]\nserver = \"\"\nname = \"n\"",
            "mcp.extensions.interceptors.use",
        ),
        (
            "[[use]]\nserver = \"g\"\nname = \"n\"\n[[use]]\nserver = \"g\"\nname = \"n\"",
            "mcp.extensions.interceptors.use",
        ),
        (
            "[[use]]\nserver = \"g\"\nname = \"n\"\ntimeout_ms = 999999999",
            "mcp.extensions.interceptors.use.timeout_ms",
        ),
        (
            "[[use]]\nserver = \"g\"\nname = \"n\"\nonly_servers = []",
            "mcp.extensions.interceptors.use.only_servers",
        ),
        (
            "[[use]]\nserver = \"g\"\nname = \"n\"\nhooks = []",
            "mcp.extensions.interceptors.use.hooks",
        ),
    ] {
        let error = parse(text).validate().expect_err(text);
        assert_eq!(error.0, setting, "{text}");
    }
}
