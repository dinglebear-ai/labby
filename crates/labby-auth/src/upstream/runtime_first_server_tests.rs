//! Labby starts without any server that needs a sign-in; one is added later.

use super::build_upstream_oauth_runtime;
use crate::config::AuthConfig;

/// 32 zero bytes in base64.
const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

fn auth(dir: &tempfile::TempDir, public_url: Option<&str>) -> AuthConfig {
    AuthConfig {
        public_url: public_url.map(|url| url.parse().unwrap()),
        sqlite_path: dir.path().join("auth.db"),
        ..AuthConfig::default()
    }
}

#[tokio::test]
async fn sign_in_is_ready_before_the_first_server_that_needs_it_is_added() {
    let dir = tempfile::tempdir().unwrap();
    let auth = auth(&dir, Some("https://lab.example.com"));
    let runtime = build_upstream_oauth_runtime(&[], &auth, Some(KEY))
        .await
        .unwrap()
        .expect("the public address and the key are set, so a server can be signed in to");
    assert!(runtime.managers.is_empty());
    assert_eq!(
        runtime.redirect_uri,
        "https://lab.example.com/auth/upstream/callback"
    );
}

/// Nothing needs a sign-in yet, so nothing about it may stop the start.
#[tokio::test]
async fn unusable_sign_in_settings_do_not_stop_a_gateway_that_needs_none() {
    let dir = tempfile::tempdir().unwrap();
    for (public_url, key) in [
        (Some("https://lab.example.com"), None),
        (Some("https://lab.example.com"), Some("not a key")),
        (Some("http://lab.example.com"), Some(KEY)),
        (None, Some(KEY)),
    ] {
        let auth = auth(&dir, public_url);
        let runtime = build_upstream_oauth_runtime(&[], &auth, key).await;
        assert!(runtime.unwrap().is_none(), "{public_url:?} {key:?}");
    }
    assert!(!dir.path().join("auth.db").exists());
}
