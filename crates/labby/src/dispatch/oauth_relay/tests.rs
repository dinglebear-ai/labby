use std::sync::Arc;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::view::{Configured, RelaySource};
use super::{ACTIONS, dispatch_with_manager};
use crate::config::LabConfig;
use crate::dispatch::helpers::TestLabHomeGuard;
use crate::oauth::public_relay::{PublicRelayRegistryManager, PublicRelayRegistryStore};

/// A disposable Labby home and the registry a server would hold in it.
struct Rig {
    home: TempDir,
    live: Option<Arc<PublicRelayRegistryManager>>,
    _guard: TestLabHomeGuard,
}

impl Rig {
    async fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let guard = TestLabHomeGuard::set(home.path().to_path_buf());
        let store = PublicRelayRegistryStore::new(PublicRelayRegistryStore::default_path());
        let manager = PublicRelayRegistryManager::load(store).await.unwrap();
        Self {
            home,
            live: Some(Arc::new(manager)),
            _guard: guard,
        }
    }

    fn config(&self, toml: &str) {
        std::fs::write(self.home.path().join("config.toml"), toml).unwrap();
    }

    async fn call(&self, action: &str, params: Value) -> Value {
        dispatch_with_manager(self.live.clone(), action, params)
            .await
            .unwrap_or_else(|error| panic!("{action}: {error:?}"))
    }

    async fn refused(&self, action: &str, params: Value) -> (String, String) {
        let error = dispatch_with_manager(self.live.clone(), action, params)
            .await
            .expect_err(action);
        (error.kind().to_string(), error.user_message().to_string())
    }
}

const CONFIG: &str = r#"
[public_urls]
app = "https://labby.example.com"

[oauth.machines.laptop]
target_url = "http://100.99.0.9:38935/callback/laptop?token=hidden#hidden"
description = "travel"

[oauth.machines.broken]
target_url = "http://operator:hidden@100.99.0.8:38935/callback/broken"
"#;

#[tokio::test]
async fn a_labby_without_relays_lists_none() {
    let rig = Rig::new().await;

    let list = rig.call("oauth_relay.list", Value::Null).await;

    assert_eq!(list, json!({"machines": []}));
}

#[tokio::test]
async fn both_sources_are_listed_and_told_apart_without_secrets() {
    let rig = Rig::new().await;
    rig.config(CONFIG);
    rig.call(
        "oauth_relay.add",
        json!({"machine_id": "devhost", "target": " 100.99.0.1 ", "description": " workstation "}),
    )
    .await;

    let list = rig.call("oauth_relay.list", json!({})).await;

    assert_eq!(
        list,
        json!({"machines": [
            {
                "machine_id": "devhost",
                "target": "devhost@100.99.0.1",
                "disabled": false,
                "description": "workstation",
                "source": "registry",
                "target_url": "http://100.99.0.1:38935/callback/devhost",
                "callback_url": "https://labby.example.com/callback/devhost",
            },
            {
                "machine_id": "broken",
                "target": "broken@invalid",
                "disabled": false,
                "description": null,
                "source": "config",
            },
            {
                "machine_id": "laptop",
                "target": "laptop@100.99.0.9",
                "disabled": false,
                "description": "travel",
                "source": "config",
                "target_url": "http://100.99.0.9:38935/callback/laptop",
            },
        ]})
    );
    assert!(!list.to_string().contains("hidden"));
}

#[tokio::test]
async fn an_unreadable_config_keeps_the_registry_and_says_so_without_quoting_it() {
    let rig = Rig::new().await;
    rig.call(
        "oauth_relay.add",
        json!({"machine_id": "devhost", "target": "100.99.0.1"}),
    )
    .await;
    rig.config("token = \"hidden\nnot toml");

    let list = rig.call("oauth_relay.list", json!({})).await;

    assert_eq!(list["config_unreadable"], true);
    assert_eq!(list["machines"][0]["machine_id"], "devhost");
    assert!(!list.to_string().contains("hidden"));
}

#[tokio::test]
async fn changes_reach_the_live_registry_and_the_file() {
    let rig = Rig::new().await;
    let devhost = json!({"machine_id": "devhost"});
    let first = |list: &Value| list["machines"][0].clone();

    rig.call(
        "oauth_relay.add",
        json!({"machine_id": "devhost", "target": "http://100.99.0.1:38935/callback/devhost"}),
    )
    .await;
    let list = rig.call("oauth_relay.disable", devhost.clone()).await;
    assert_eq!(first(&list)["disabled"], true);
    assert_eq!(list["restart_required"], false);

    let list = rig
        .call(
            "oauth_relay.update",
            json!({"machine_id": "devhost", "target": "100.99.0.2", "description": "moved"}),
        )
        .await;
    assert_eq!(first(&list)["target"], "devhost@100.99.0.2");
    assert_eq!(first(&list)["description"], "moved");
    assert_eq!(first(&list)["disabled"], true, "an edit keeps it off");

    let list = rig
        .call(
            "oauth_relay.update",
            json!({"machine_id": "devhost", "description": ""}),
        )
        .await;
    assert_eq!(first(&list)["target"], "devhost@100.99.0.2");
    assert_eq!(first(&list)["description"], Value::Null);

    let list = rig.call("oauth_relay.enable", devhost.clone()).await;
    assert_eq!(first(&list)["disabled"], false);

    // Another process sees the same, and its own changes ask for a restart.
    let list = dispatch_with_manager(None, "oauth_relay.disable", devhost.clone())
        .await
        .unwrap();
    assert_eq!(first(&list)["target"], "devhost@100.99.0.2");
    assert_eq!(list["restart_required"], true);

    let list = rig.call("oauth_relay.remove", devhost.clone()).await;
    assert_eq!(list["machines"], json!([]));
    assert_eq!(
        rig.refused("oauth_relay.remove", devhost).await.0,
        "not_found"
    );
}

#[tokio::test]
async fn unsafe_or_unclear_targets_are_refused_in_plain_words() {
    let rig = Rig::new().await;
    for (machine_id, target, says) in [
        ("devhost", "10.0.0.5", "100.64.0.0 to 100.127.255.255"),
        ("devhost", "127.0.0.1", "100.64.0.0 to 100.127.255.255"),
        ("devhost", "::1", "not a Tailscale IP"),
        ("devhost", "devhost.example.com", "Tailscale IP"),
        ("devhost", "", "Tailscale IP"),
        ("devhost", "100.99.0.1:38935", "Tailscale IP"),
        (
            "devhost",
            "https://100.99.0.1:38935/callback/devhost",
            "http",
        ),
        ("devhost", "http://100.99.0.1:38935/callback/other", "path"),
        ("dev host", "100.99.0.1", "letters, digits"),
    ] {
        let params = json!({"machine_id": machine_id, "target": target});
        let (kind, message) = rig.refused("oauth_relay.add", params).await;
        assert_eq!(kind, "invalid_param", "{target}");
        assert!(message.contains(says), "{target}: {message}");
    }
    let credentials = "http://me:hidden@100.99.0.1:38935/callback/devhost";
    let (_, message) = rig
        .refused(
            "oauth_relay.add",
            json!({"machine_id": "devhost", "target": credentials}),
        )
        .await;
    assert!(!message.contains("hidden"));

    let list = rig.call("oauth_relay.list", json!({})).await;
    assert_eq!(list["machines"], json!([]));
}

#[tokio::test]
async fn a_check_says_whether_the_machine_answers() {
    let rig = Rig::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    rig.config(&format!(
        "[oauth.machines.here]\ntarget_url = \"http://127.0.0.1:{port}/callback/here\"\n"
    ));
    let here = json!({"machine_id": "here", "source": "config"});

    let check = rig.call("oauth_relay.check", here.clone()).await;
    assert_eq!(check["status"], "answering");
    assert_eq!(check["source"], "config");
    assert!(check["message"].as_str().unwrap().contains("answers"));

    drop(listener);
    let check = rig.call("oauth_relay.check", here).await;
    assert_eq!(check["status"], "not_listening");
    assert!(check["message"].as_str().unwrap().contains("normal"));

    // Without a source the registry is asked first, then config.toml.
    let check = rig
        .call("oauth_relay.check", json!({"machine_id": "here"}))
        .await;
    assert_eq!(check["source"], "config");
    for params in [
        json!({"machine_id": "elsewhere"}),
        json!({"machine_id": "here", "source": "registry"}),
    ] {
        let (kind, _) = rig.refused("oauth_relay.check", params).await;
        assert_eq!(kind, "not_found");
    }
}

#[test]
fn the_callback_address_is_built_on_the_public_url_and_its_path() {
    let mut config = LabConfig::default();
    config.public_urls = Some(crate::config::PublicUrlsConfig {
        app: Some("https://labby.example.com/base/?x=1".into()),
        ..Default::default()
    });
    let configured = Configured::of(&config);
    let entry = crate::oauth::public_relay::PublicRelayEntry::new(
        crate::oauth::public_relay::MachineId::parse("devhost").unwrap(),
        "http://100.99.0.1:38935/callback/devhost",
        None,
        false,
    );
    let view = super::view::RelayView::registered(&entry, configured.public_url.as_ref());
    assert_eq!(view.source, RelaySource::Registry);
    assert_eq!(
        view.callback_url.as_deref(),
        Some("https://labby.example.com/base/callback/devhost")
    );
}

#[test]
fn only_a_removal_is_destructive() {
    let destructive = ACTIONS
        .iter()
        .filter(|action| action.destructive)
        .map(|action| action.name)
        .collect::<Vec<_>>();
    assert_eq!(destructive, ["oauth_relay.remove"]);
}
