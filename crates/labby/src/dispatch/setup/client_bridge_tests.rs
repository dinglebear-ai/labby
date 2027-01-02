use super::*;
fn root() -> tempfile::TempDir {
    #[cfg(target_os = "macos")]
    let parent = std::path::PathBuf::from("/private/tmp");
    #[cfg(not(target_os = "macos"))]
    let parent = std::env::temp_dir().canonicalize().unwrap();
    tempfile::Builder::new()
        .prefix("lab-bridge-")
        .tempdir_in(parent)
        .unwrap()
}
#[cfg(unix)]
fn saved(root: &Path, server: &str) {
    labby_runtime::secure_atomic_file::write_secure_atomic(
        &root.join(".env"),
        format!("LABBY_SERVER_URL=\"{server}\"\nLABBY_MCP_HTTP_TOKEN=\"fixture-credential\"\n")
            .as_bytes(),
    )
    .unwrap();
}
#[cfg(unix)]
#[test]
fn saved_credential_is_bound_to_explicit_target_and_not_in_descriptor() {
    let directory = root();
    saved(directory.path(), "http://127.0.0.1:8765");
    assert!(credentials(directory.path(), "https://other.example.com").is_err());
    assert_eq!(
        credentials(directory.path(), "http://127.0.0.1:8765/mcp")
            .unwrap()
            .1
            .as_deref(),
        Some("fixture-credential")
    );
    let descriptor = descriptor(
        directory.path(),
        "http://127.0.0.1:8765",
        &std::env::current_exe().unwrap(),
    )
    .unwrap();
    assert!(
        !serde_json::to_string(&descriptor)
            .unwrap()
            .contains("fixture-credential")
    );
}

#[cfg(unix)]
#[test]
fn saved_oauth_connection_keeps_root_and_target_binding_without_exporting_token() {
    let directory = root();
    labby_runtime::secure_atomic_file::write_secure_atomic(
        &directory.path().join(".env"),
        b"LABBY_SERVER_URL=https://oauth.example\nLABBY_MCP_HTTP_TOKEN=\n",
    )
    .unwrap();
    let bound = credentials(directory.path(), "https://oauth.example/mcp");
    assert!(
        bound.is_ok(),
        "saved OAuth must use the shared CLI profile: {bound:?}"
    );
    assert_eq!(
        serde_json::to_value(bound.unwrap().1).unwrap(),
        serde_json::Value::Null
    );
    assert!(credentials(directory.path(), "https://other.example").is_err());
    let descriptor = descriptor_for_client(
        directory.path(),
        "https://oauth.example/mcp",
        &std::env::current_exe().unwrap(),
        super::super::client_registration::ExternalClient::Codex,
    )
    .unwrap();
    assert!(
        descriptor
            .args
            .windows(2)
            .any(|pair| pair == ["--state-root", directory.path().to_str().unwrap()])
    );
    assert!(
        descriptor
            .args
            .windows(2)
            .any(|pair| pair == ["--gateway-url", "https://oauth.example/"])
    );
    assert!(
        descriptor
            .args
            .windows(2)
            .any(|pair| pair == ["--client", "codex"])
    );
}
#[cfg(unix)]
#[test]
fn bridge_refuses_publicly_readable_credentials_and_symlinks() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = root();
    saved(directory.path(), "http://127.0.0.1:8765");
    std::fs::set_permissions(
        directory.path().join(".env"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert!(credentials(directory.path(), "http://127.0.0.1:8765").is_err());
    std::fs::remove_file(directory.path().join(".env")).unwrap();
    let outside = root();
    saved(outside.path(), "http://127.0.0.1:8765");
    std::os::unix::fs::symlink(outside.path().join(".env"), directory.path().join(".env")).unwrap();
    assert!(credentials(directory.path(), "http://127.0.0.1:8765").is_err());
}

#[cfg(unix)]
#[test]
fn saved_identity_reads_actual_target_and_rejects_duplicate_assignments() {
    let directory = root();
    saved(directory.path(), "http://127.0.0.1:9876");
    let (server, bearer) = saved_connection_identity(directory.path()).unwrap();
    assert_eq!(server, "http://127.0.0.1:9876/");
    assert!(bearer);
    labby_runtime::secure_atomic_file::write_secure_atomic(
        &directory.path().join(".env"),
        b"LABBY_SERVER_URL=https://example.com\nLABBY_MCP_HTTP_TOKEN=\n",
    )
    .unwrap();
    assert_eq!(
        saved_connection_identity(directory.path()).unwrap(),
        ("https://example.com/".to_owned(), false)
    );
    labby_runtime::secure_atomic_file::write_secure_atomic(
        &directory.path().join(".env"),
        b"LABBY_SERVER_URL=https://example.com\nLABBY_SERVER_URL=https://other.example.com\n",
    )
    .unwrap();
    assert!(saved_connection_identity(directory.path()).is_err());
}
