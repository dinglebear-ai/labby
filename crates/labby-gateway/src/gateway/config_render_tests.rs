use super::*;
use labby_runtime::gateway_config::GatewayConfig;

const KEYS: &[&str] = &[
    "code_mode",
    "upstream_request_timeout_ms",
    "upstream",
    "loadouts",
    "gateway",
];

const HAND_WRITTEN: &str = r#"# Household gateway. Ask before changing.

# Slow links need more time.
upstream_request_timeout_ms = 45000 # ms

# The media server.
[[upstream]]
name = "alpha" # keep first
url = "http://127.0.0.1:1/mcp"
future_key = "kept"

[code_mode]
# Off until the runner is sized.
enabled = false

[vendor.example]
answer = 42 # not ours

# The backup server.
[[upstream]]
name  =  "beta"
url = "http://127.0.0.1:2/mcp"
expose_tools = ["one"] # reviewed
# end of file
"#;

fn parse(raw: &str) -> anyhow::Result<GatewayConfig> {
    Ok(toml::from_str(raw)?)
}

fn edit(raw: &str, change: impl FnOnce(&mut GatewayConfig)) -> String {
    let mut candidate = parse(raw).unwrap();
    change(&mut candidate);
    let rendered = render_owned_config(raw, &candidate, KEYS, &[], parse).unwrap();
    assert_eq!(
        toml::to_string(&parse(&rendered).unwrap()).unwrap(),
        toml::to_string(&candidate).unwrap(),
        "{rendered}"
    );
    rendered
}

fn upstream(name: &str) -> labby_runtime::gateway_config::UpstreamConfig {
    toml::from_str(&format!(
        "name = \"{name}\"\nurl = \"http://127.0.0.1:9/mcp\""
    ))
    .unwrap()
}

#[test]
fn an_edit_that_changes_nothing_leaves_every_byte() {
    assert_eq!(edit(HAND_WRITTEN, |_| {}), HAND_WRITTEN);
}

#[test]
fn a_changed_value_keeps_its_comment_and_everything_else() {
    let rendered = edit(HAND_WRITTEN, |cfg| {
        cfg.upstream_request_timeout_ms = Some(60_000);
        cfg.code_mode.enabled = true;
        cfg.upstream[1].expose_tools = Some(vec!["one".into(), "two".into()]);
    });
    let expected = HAND_WRITTEN
        .replace("45000 # ms", "60000 # ms")
        .replace("enabled = false", "enabled = true")
        .replace("[\"one\"] # reviewed", "[\"one\", \"two\"] # reviewed");
    assert_eq!(rendered, expected);
}

#[test]
fn adding_then_removing_an_entry_restores_the_file() {
    let added = edit(HAND_WRITTEN, |cfg| cfg.upstream.push(upstream("gamma")));
    assert!(added.contains("name = \"gamma\""), "{added}");
    assert!(!added.contains("task_after_ms"), "{added}");
    for line in HAND_WRITTEN.lines() {
        assert!(added.contains(line), "lost {line:?} in\n{added}");
    }
    let removed = edit(&added, |cfg| {
        cfg.upstream.pop();
    });
    assert_eq!(removed, HAND_WRITTEN);
}

#[test]
fn removing_the_first_entry_keeps_the_file_header_and_other_entries() {
    let raw = "# Header.\n\n# About alpha.\n[[upstream]]\nname = \"alpha\"\nurl = \"http://127.0.0.1:1/mcp\"\n\n# About beta.\n[[upstream]]\nname = \"beta\"\nurl = \"http://127.0.0.1:2/mcp\"\n";
    let rendered = edit(raw, |cfg| {
        cfg.upstream.remove(0);
    });
    assert_eq!(
        rendered,
        "# Header.\n\n\n# About beta.\n[[upstream]]\nname = \"beta\"\nurl = \"http://127.0.0.1:2/mcp\"\n"
    );
    let rendered = edit(&rendered, |cfg| cfg.upstream.clear());
    assert_eq!(rendered, "# Header.\n\n\n");
}

#[test]
fn a_renamed_entry_is_edited_in_place() {
    let rendered = edit(HAND_WRITTEN, |cfg| cfg.upstream[0].name = "omega".into());
    assert_eq!(rendered, HAND_WRITTEN.replace("\"alpha\"", "\"omega\""));
}

#[test]
fn a_section_missing_from_the_file_gains_only_the_changed_value() {
    let rendered = edit("# Notes only", |cfg| cfg.code_mode.enabled = false);
    assert_eq!(rendered, "# Notes only\n[code_mode]\nenabled = false\n");
}

#[test]
fn a_cleared_optional_value_is_removed() {
    let rendered = edit(HAND_WRITTEN, |cfg| {
        cfg.upstream_request_timeout_ms = None;
        cfg.upstream[1].expose_tools = None;
    });
    assert!(
        !rendered.contains("upstream_request_timeout_ms"),
        "{rendered}"
    );
    assert!(!rendered.contains("expose_tools"), "{rendered}");
    assert!(rendered.contains("# The media server."), "{rendered}");
}

#[test]
fn inline_and_dotted_spellings_are_edited() {
    let raw = "# Inline.\n\ncode_mode.enabled = false\ngateway = { extra_stdio_commands = [\"a\"] }\nupstream = [{ name = \"alpha\", url = \"http://127.0.0.1:1/mcp\" }]\n";
    let rendered = edit(raw, |cfg| {
        cfg.code_mode.enabled = true;
        cfg.gateway.disable_spawn_guard = true;
        cfg.upstream.push(upstream("beta"));
    });
    assert!(rendered.starts_with("# Inline.\n\n"), "{rendered}");
    assert!(rendered.contains("code_mode.enabled = true"), "{rendered}");
}

#[test]
fn reordered_entries_are_written_in_their_new_order() {
    let rendered = edit(HAND_WRITTEN, |cfg| cfg.upstream.reverse());
    assert!(rendered.starts_with("# Household gateway."), "{rendered}");
    assert!(rendered.contains("answer = 42 # not ours"), "{rendered}");
    assert!(
        rendered.contains("# Off until the runner is sized."),
        "{rendered}"
    );
}

#[test]
fn an_explicit_key_goes_below_the_header() {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Versioned {
        #[serde(default = "one")]
        config_version: u32,
    }
    fn one() -> u32 {
        1
    }
    let rendered = render_owned_config(
        "# Header.\n\n[other]\na = 1\n",
        &Versioned { config_version: 1 },
        &["config_version"],
        &["config_version"],
        |raw| Ok(toml::from_str(raw)?),
    )
    .unwrap();
    assert!(
        rendered.starts_with("# Header.\n\nconfig_version = 1\n"),
        "{rendered}"
    );
    assert!(rendered.ends_with("[other]\na = 1\n"), "{rendered}");
}
