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
