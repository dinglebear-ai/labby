use labby_runtime::mcp_extensions::McpExtension;

#[test]
fn every_extension_has_a_switch_in_the_configuration_file() {
    let mut raw = String::new();
    for extension in McpExtension::ALL {
        raw.push_str(&format!(
            "[mcp.extensions.{}]\nenabled = {}\n",
            extension.spec().setting,
            !extension.spec().on_by_default
        ));
    }
    let config: crate::config::LabConfig = toml::from_str(&raw).unwrap();
    for extension in McpExtension::ALL {
        assert_ne!(
            config.mcp.extensions.enabled(extension),
            extension.spec().on_by_default,
            "{extension:?}"
        );
    }
    assert!(
        toml::from_str::<crate::config::LabConfig>("[mcp.extensions.unknown]\nenabled = true\n")
            .is_err()
    );
}

/// The pool stops passing on a connected server's declaration only while
/// Labby serves the extension itself.
#[cfg(feature = "gateway")]
#[test]
fn labby_owns_a_key_only_while_its_extension_is_on() {
    use labby_gateway::upstream::pool::extensions::{
        is_labby_owned_extension, withholds_client_extension,
    };
    use labby_runtime::mcp_extensions::{
        ExtensionSwitch, LabelsPreferences, McpExtensionsPreferences, SWITCHES_TEST_LOCK, install,
        restore,
    };
    let _switches = SWITCHES_TEST_LOCK.lock().unwrap();
    let key = McpExtension::Filesystems.spec().server_keys[0];
    assert!(!is_labby_owned_extension(key));
    let before = install(&McpExtensionsPreferences {
        filesystems: ExtensionSwitch {
            enabled: Some(true),
        },
        labels: LabelsPreferences {
            enabled: Some(true),
            ..Default::default()
        },
        ..Default::default()
    });
    assert!(is_labby_owned_extension(key));
    assert!(withholds_client_extension(key));
    let label = McpExtension::Labels.spec().server_keys[0];
    assert!(is_labby_owned_extension(label));
    assert!(
        !withholds_client_extension(label),
        "connected servers need to know that the app reads labels"
    );
    restore(before);
    assert!(!is_labby_owned_extension(key));
}
