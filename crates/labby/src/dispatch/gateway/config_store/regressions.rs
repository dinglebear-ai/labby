use super::*;

#[test]
fn persist_writes_only_the_changed_gateway_settings() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let initial = "\
# Operator header.

# Why alpha is off.
[[upstream]]
name = \"alpha\"
enabled = false # until Monday
url = \"https://alpha.example.com/mcp\"

[code_mode]
enabled = false # sized later
";
    std::fs::write(&path, initial).expect("write initial config");
    let loaded = load_gateway_config(&path).expect("load config");
    let store = LabConfigStore::new(Arc::new(RwLock::new(loaded.clone())), path.clone());

    let mut gw = loaded.to_gateway_config();
    gw.upstream[0].enabled = true;
    store.persist(&gw).expect("persist gateway mutation");

    let expected = initial
        .replace("enabled = false # until", "enabled = true # until")
        .replace("# Why alpha", "config_version = 1\n# Why alpha");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
}

#[test]
fn rollback_returns_the_replaced_text_unless_the_file_changed_since() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let initial = "# Why alpha.\n[[upstream]]\nname = \"alpha\" # first\nurl = \"https://alpha.example.com/mcp\"\nfuture = 1\n\n[mcp]\nport = 8765\n";
    std::fs::write(&path, initial).expect("write initial config");
    let loaded = load_gateway_config(&path).expect("load config");
    let live = Arc::new(RwLock::new(loaded.clone()));
    let store = LabConfigStore::new(Arc::clone(&live), path.clone());
    let previous = loaded.to_gateway_config();
    let mut removed = previous.clone();
    removed.upstream.clear();

    store.persist(&removed).expect("persist");
    assert!(!std::fs::read_to_string(&path).unwrap().contains("alpha"));
    store.roll_back(&previous).expect("roll back");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), initial);
    assert_eq!(live.read().unwrap().upstream.len(), 1);

    store.persist(&removed).expect("persist again");
    let concurrent = std::fs::read_to_string(&path)
        .unwrap()
        .replace("8765", "9876");
    std::fs::write(&path, concurrent).unwrap();
    store.roll_back(&previous).expect("roll back past a save");
    let restored = std::fs::read_to_string(&path).unwrap();
    assert!(restored.contains("port = 9876"), "{restored}");
    assert!(restored.contains("name = \"alpha\""), "{restored}");
}
