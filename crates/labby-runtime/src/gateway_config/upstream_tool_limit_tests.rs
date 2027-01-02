use super::*;

#[test]
fn configured_upstream_tool_limit_range_and_toml() {
    assert!(validate_upstream_max_tools(None).is_ok());
    for valid in [
        1,
        DEFAULT_UPSTREAM_TOOL_LIMIT,
        MAX_CONFIGURABLE_UPSTREAM_TOOLS,
    ] {
        assert!(validate_upstream_max_tools(Some(valid)).is_ok());
    }
    for invalid in [0, MAX_CONFIGURABLE_UPSTREAM_TOOLS + 1] {
        assert!(matches!(validate_upstream_max_tools(Some(invalid)),
            Err(ConfigError::InvalidUpstreamMaxTools { value }) if value == invalid));
    }
    let prefs: GatewayPreferences = toml::from_str("upstream_max_tools = 3072").unwrap();
    assert_eq!(prefs.upstream_max_tools, Some(3072));
    assert!(
        toml::to_string(&prefs)
            .unwrap()
            .contains("upstream_max_tools = 3072")
    );
}
