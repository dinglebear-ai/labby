use std::collections::BTreeSet;

use serde_json::json;

use super::super::{SettingsControl, SettingsWritePolicy, schema_response, settings_fields};
use super::*;

#[test]
fn every_setting_has_a_group_and_an_explanation() {
    let groups = GROUPS
        .iter()
        .map(|(name, _)| *name)
        .collect::<BTreeSet<_>>();
    for field in settings_fields() {
        let key = field.key;
        assert_ne!(field.label, key, "{key} has no name in explanations.rs");
        assert_ne!(field.description.trim(), "", "{key} has no explanation");
        let group = field
            .group
            .unwrap_or_else(|| panic!("{key} is in no group"));
        assert!(
            groups.contains(group),
            "{key} is in no known group: {group}"
        );
    }
}

#[test]
fn every_explanation_belongs_to_one_setting() {
    let mut seen = BTreeSet::new();
    for explanation in explanations() {
        assert!(seen.insert(explanation.key), "twice: {}", explanation.key);
    }
    // Some settings exist only in builds with the gateway.
    #[cfg(feature = "gateway")]
    {
        let fields = settings_fields();
        for key in seen {
            assert!(fields.iter().any(|field| field.key == key), "{key}");
        }
    }
}

#[test]
fn two_settings_never_share_a_name() {
    let mut seen = BTreeSet::new();
    for field in settings_fields() {
        assert!(seen.insert(field.label.clone()), "{}", field.label);
    }
}

#[test]
fn a_related_setting_exists_and_is_not_the_setting_itself() {
    let fields = settings_fields();
    for field in &fields {
        // Builds without the gateway leave out what points to its settings.
        if let Some(related) = field.related {
            assert_ne!(related, field.key);
            assert!(
                fields.iter().any(|other| other.key == related),
                "{} points to {related}",
                field.key
            );
        }
    }
}

#[test]
fn numbers_and_defaults_are_ones_the_setting_takes() {
    for field in settings_fields() {
        let key = field.key;
        let numbers = field.presets.iter().map(|preset| preset.value).chain(
            field
                .default
                .as_ref()
                .filter(|_| field.control == SettingsControl::Number)
                .map(|value| value.as_i64().expect("a number")),
        );
        for number in numbers {
            super::super::validate_number_field(&field, number).expect(key);
        }
        if field.control == SettingsControl::Number
            && field.write_policy == SettingsWritePolicy::Editable
        {
            assert!(field.unit.is_some() && field.step.is_some(), "{key}");
        }
        let texts = field
            .options
            .iter()
            .map(|option| option.value)
            .chain(field.default.as_ref().and_then(Value::as_str));
        for text in texts {
            super::super::validate_string_field(&field, text).expect(key);
        }
    }
}

/// A default that is only written down here would go stale unseen.
#[test]
fn defaults_match_the_configuration() {
    let config = crate::config::LabConfig::default();
    let millis = |duration: std::time::Duration| json!(duration.as_millis() as u64);
    for field in settings_fields() {
        let Some(default) = field.default else {
            continue;
        };
        let key = field.key;
        let actual = match key {
            // Unset in the file, with the value filled in where it is read.
            "log.filter" => json!(crate::log_fmt::live_filter::DEFAULT_LOG_FILTER),
            "upstream_request_timeout_ms" => millis(config.upstream_request_timeout()),
            "upstream_relay_timeout_ms" => millis(config.upstream_relay_timeout()),
            _ => crate::config::config_json_value_for_path(&config, key),
        };
        if actual.is_null() {
            // `serve` and the CLI fill these in from literals of their own.
            let known = [
                "mcp.host",
                "mcp.port",
                "mcp.transport",
                "mcp.allowed_hosts",
                "log.format",
                "setup.install_android_sdk",
                "web.disable_auth",
            ];
            assert!(known.contains(&key), "check the default of {key}");
        } else {
            assert_eq!(default, actual, "{key}");
        }
    }
}

#[test]
fn a_variable_says_which_setting_it_wins_over() {
    let fields = settings_fields();
    for (name, key) in IN_ENV {
        let of = |key: &str| fields.iter().find(|field| field.key == key).unwrap();
        let (variable, setting) = (of(name), of(key));
        assert_eq!(setting.env_override, Some(*name));
        assert_eq!(variable.related, Some(*key));
        // config.toml holds without it, so it has no default of its own.
        assert_eq!(variable.default, None);
        assert!(variable.label.starts_with(&*setting.label));
        assert!(variable.description.contains(&*setting.description));
        assert_eq!(
            (variable.group, variable.unit, &variable.options),
            (setting.group, setting.unit, &setting.options)
        );
    }
}

/// Apps read these names, and an older app must still find what it knew.
#[test]
fn the_answer_has_all_a_page_needs() {
    let schema = serde_json::to_value(schema_response()).unwrap();
    assert_eq!(schema["schema_version"], 1);
    let field = schema["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["key"] == "upstream_request_timeout_ms")
        .unwrap();
    for (name, value) in [
        ("label", json!("How long to wait for a server")),
        ("group", json!("Servers")),
        ("advanced", json!(false)),
        ("default", json!(30_000)),
        ("unit", json!("ms")),
        ("step", json!(5_000)),
        ("related", json!("upstream_relay_timeout_ms")),
        ("example", json!("30000")),
    ] {
        assert_eq!(field[name], value, "{name}");
    }
    assert_eq!(
        field["presets"][0],
        json!({"value": 10_000, "label": "10 seconds"})
    );
    assert!(
        schema["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|group| group["name"] == "Servers" && group["description"] != "")
    );
}

/// These did nothing and left Settings. A file that still has them must load,
/// keep them through a save, and say nothing of them here.
#[test]
fn retired_settings_still_load_and_are_not_offered() {
    const OLD: &str = r#"config_version = 1
[output]
format = "json"
[services]
built_in_upstream_apis_enabled = false
[services.tailscale]
tailnet = "example"
[local_logs]
store_path = "/tmp/example.db"
retention_days = 7
max_bytes = 1024
queue_capacity = 16
subscriber_capacity = 4
[deploy]
target = "example"
"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, OLD).unwrap();
    crate::config::load_toml(std::slice::from_ref(&path)).expect("an old file loads");

    crate::config::patch_config_scalars(
        &path,
        &[crate::config::ConfigScalarPatch::new(
            "log.format",
            crate::config::ConfigScalarValue::String("json".into()),
        )],
    )
    .expect("an old file can still be changed");
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.starts_with(OLD.trim_end()), "{saved}");

    for field in settings_fields() {
        let key = field.key;
        let section = key.split('.').next().unwrap();
        assert!(
            !["services", "local_logs", "deploy"].contains(&section) && key != "output.format",
            "{key} does nothing"
        );
    }
}
