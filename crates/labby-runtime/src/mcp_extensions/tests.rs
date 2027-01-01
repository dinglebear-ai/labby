use super::*;

/// One test, because the switch is process-wide and plain `cargo test` shares
/// the process.
#[test]
fn the_configuration_decides_which_extensions_are_on() {
    let _switches = SWITCHES_TEST_LOCK.lock().unwrap();
    assert!(enabled(McpExtension::OpenAi));
    for extension in [
        McpExtension::Interceptors,
        McpExtension::Filesystems,
        McpExtension::Labels,
        McpExtension::Dpop,
    ] {
        assert!(!enabled(extension), "{extension:?} is experimental");
    }
    assert!(!owns_server_key("io.modelcontextprotocol/interceptors"));

    let before = install(&McpExtensionsPreferences {
        openai: ExtensionSwitch {
            enabled: Some(false),
        },
        interceptors: InterceptorsConfig {
            enabled: Some(true),
            ..Default::default()
        },
        ..Default::default()
    });
    assert!(enabled(McpExtension::Interceptors));
    assert!(owns_server_key("io.modelcontextprotocol/interceptors"));
    assert!(!enabled(McpExtension::OpenAi));
    assert!(!owns_server_key("openai/mentions"));
    assert!(!enabled(McpExtension::Filesystems));
    assert!(
        !owns_server_key("openai/elicitation"),
        "a client key is never Labby's"
    );

    restore(before);
    assert!(enabled(McpExtension::OpenAi));
    assert!(!enabled(McpExtension::Interceptors));
}

#[test]
fn settings_and_server_keys_are_unique() {
    let mut settings = McpExtension::ALL.map(|extension| extension.spec().setting);
    settings.sort_unstable();
    assert!(settings.windows(2).all(|pair| pair[0] != pair[1]));
    let mut keys = McpExtension::ALL
        .into_iter()
        .flat_map(|extension| extension.spec().server_keys)
        .collect::<Vec<_>>();
    keys.sort_unstable();
    assert!(keys.windows(2).all(|pair| pair[0] != pair[1]));
}
