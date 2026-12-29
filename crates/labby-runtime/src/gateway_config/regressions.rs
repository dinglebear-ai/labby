use super::*;

#[test]
fn a_rejected_route_address_is_shown_without_its_credentials() {
    let mut config: GatewayConfig = toml::from_str(
        "[[protected_mcp_routes]]\nname = \"r\"\npublic_host = \"mcp.example.com\"\n\
             public_path = \"/r\"\n\
             backend_url = \"https://user:unique-pass@h.example/mcp?token=unique-token\"\n",
    )
    .unwrap();
    let error = config
        .normalize_protected_mcp_routes()
        .unwrap_err()
        .to_string();
    assert!(error.contains("'r' has invalid backend_url"), "{error}");
    assert!(error.contains("h.example/mcp"), "{error}");
    assert!(!error.contains("unique-"), "{error}");
}

#[test]
fn a_blank_config_is_a_problem_only_beside_a_last_good_copy_with_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert_eq!(emptied_config_problem(&path, ""), None, "first run");
    std::fs::write(last_good_config_path(&path), " \n").unwrap();
    assert_eq!(emptied_config_problem(&path, ""), None, "nothing to lose");
    std::fs::write(last_good_config_path(&path), "config_version = 1\n").unwrap();
    for blank in ["", " \r\n\t\n"] {
        let problem = emptied_config_problem(&path, blank).expect("a failed save");
        assert!(problem.contains("config.toml.last-good"), "{problem}");
    }
    assert_eq!(emptied_config_problem(&path, "# start over\n"), None);
}

fn portable_file() -> serde_json::Value {
    let design = include_str!("../../../../docs/design/LOADOUT_FILES.md");
    serde_json::from_str(
        design
            .split("```json")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn loadout_file_example_is_valid_and_round_trips() {
    let example = portable_file();
    let file: LoadoutFile = serde_json::from_value(example.clone()).unwrap();
    file.validate().unwrap();
    let mut sentence = example.clone();
    sentence["app"]["pages"][0]["a2ui"][0]["createSurface"]["components"][1]["text"] =
        serde_json::json!("Good morning, reader! Two books left.");
    serde_json::from_value::<LoadoutFile>(sentence)
        .unwrap()
        .validate()
        .unwrap();
    assert_eq!(serde_json::to_value(&file).unwrap(), example);
    let saved = toml::to_string(&file).unwrap();
    assert_eq!(toml::from_str::<LoadoutFile>(&saved).unwrap(), file);
}

#[test]
fn loadout_file_rejects_unsafe_content_and_invalid_references() {
    use serde_json::json;
    for (path, value) in [
        ("/name", json!("https://example.invalid")),
        ("/app/icon", json!("../icon")),
        (
            "/app/servers/0",
            json!({"id":"library","connect":"bearer","token":"invalid"}),
        ),
        (
            "/app/servers/0",
            json!({"id":"library","connect":"plugin","command":"run"}),
        ),
        ("/app/servers/0", json!({"id":"library","connect":"plugin"})),
        ("/app/pages/0/tools/0", json!("other::queue")),
        ("/app/pages/0/tools/0", json!("library::*")),
        (
            "/app/pages/0/a2ui/0/createSurface/components/0/children/0",
            json!("root"),
        ),
        (
            "/app/pages/0/a2ui/0/createSurface/components/1/text",
            json!("192.0.2.1"),
        ),
        (
            "/app/pages/0/a2ui/0/createSurface/components/1",
            json!({"component":"Text","id":"title","text":"Hi","action":{}}),
        ),
    ] {
        let mut file = portable_file();
        *file.pointer_mut(path).unwrap() = value;
        if let Ok(parsed) = serde_json::from_value::<LoadoutFile>(file) {
            assert!(parsed.validate().is_err(), "{path}");
        }
    }
    for field in ["servers", "pages"] {
        let mut file = portable_file();
        let rows = file["app"][field].as_array_mut().unwrap();
        rows.push(rows[0].clone());
        assert!(
            serde_json::from_value::<LoadoutFile>(file)
                .unwrap()
                .validate()
                .is_err()
        );
    }
}
