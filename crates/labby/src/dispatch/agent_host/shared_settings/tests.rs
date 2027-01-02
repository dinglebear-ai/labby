use std::sync::Mutex;

use serde_json::json;

use super::*;

struct Labby {
    folder: tempfile::TempDir,
    settings: SharedSettings,
    offers: Arc<Mutex<Vec<bool>>>,
}

fn labby(config: Option<&str>) -> Labby {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("config.toml");
    if let Some(config) = config {
        std::fs::write(&file, config).unwrap();
    }
    let offers: Arc<Mutex<Vec<bool>>> = Arc::default();
    let heard = Arc::clone(&offers);
    let offer = Arc::new(move |offer| heard.lock().unwrap().push(offer));
    Labby {
        folder,
        settings: SharedSettings::new(file, offer),
        offers,
    }
}

impl Labby {
    fn file(&self) -> String {
        std::fs::read_to_string(self.folder.path().join("config.toml")).unwrap_or_default()
    }

    async fn take(&self, given: Given) -> Result<Taken, String> {
        let held = self.settings.hold().await;
        self.settings.take(given, held).await
    }

    fn offers(&self) -> Vec<bool> {
        self.offers.lock().unwrap().clone()
    }
}

fn only(name: &str, value: Value) -> Given {
    Given::from([(name.to_owned(), value)])
}

const MAIN: &str = r#"
upstream_request_timeout_ms = 90000

[mcp]
port = 8765

[agent_host]
name = "main"
acp_v2 = false
idle_stop_minutes = 45

[code_mode]
enabled = true
timeout_ms = 120000

[mcp_apps]
manager = true

[[upstream]]
name = "secret-place"
url = "https://upstream.example/mcp"
"#;

const MACHINE: &str = r#"
upstream_relay_timeout_ms = 700000

# This machine's own words.
[mcp]
port = 9999

[agent_host]
name = "laptop"

[code_mode]
timeout_ms = 60000
"#;

#[tokio::test]
async fn a_machine_takes_the_shared_settings_and_keeps_its_own() {
    let (main, machine) = (labby(Some(MAIN)), labby(Some(MACHINE)));
    let given = main.settings.given().await.unwrap();
    // Nothing that is not on the list leaves the main Labby.
    assert_eq!(given.keys().collect::<Vec<_>>(), SETTINGS);
    let sent = serde_json::to_string(&given).unwrap();
    for kept in ["secret-place", "8765", "enabled", "\"main\""] {
        assert!(!sent.contains(kept), "{kept}: {sent}");
    }

    let taken = machine.take(given.clone()).await.unwrap();
    assert_eq!(
        taken.changed,
        [
            ACP_V2,
            IDLE_STOP,
            "code_mode.timeout_ms",
            "mcp_apps.manager",
            "upstream_relay_timeout_ms",
            "upstream_request_timeout_ms",
        ]
    );
    assert_eq!(taken.at_restart, [IDLE_STOP]);
    assert!(taken.refused.is_empty(), "{:?}", taken.refused);
    assert_eq!(machine.settings.given().await.unwrap(), given);
    assert_eq!(machine.offers(), [false]);
    let file = machine.file();
    for own in [
        "This machine's own words",
        "port = 9999",
        "name = \"laptop\"",
    ] {
        assert!(file.contains(own), "{own}: {file}");
    }
    assert!(!file.contains("enabled"), "{file}");

    // The same again changes nothing.
    let again = machine.take(given).await.unwrap();
    assert_eq!(again, Taken::default());
    assert_eq!(machine.file(), file);
    assert_eq!(machine.offers(), [false]);
}

#[tokio::test]
async fn a_setting_the_main_labby_leaves_out_is_left_out_here_too() {
    let machine = labby(Some("[agent_host]\nacp_v2 = false\n"));
    let given = labby(None).settings.given().await.unwrap();
    let taken = machine.take(given).await.unwrap();
    assert_eq!(taken.changed, [ACP_V2]);
    // As it is built in.
    let standard = crate::config::LabConfig::default().agent_host.acp_v2;
    assert_eq!(machine.offers(), [standard]);
    // An older main Labby that does not know a setting says nothing of it.
    let machine = labby(Some("[agent_host]\nacp_v2 = false\n"));
    let taken = machine.take(Given::new()).await.unwrap();
    assert_eq!(taken, Taken::default());
    assert!(machine.file().contains("acp_v2 = false"));
}

/// Whoever holds the main Labby's address gets to say only what is listed.
#[tokio::test]
async fn nothing_else_is_taken() {
    let machine = labby(Some(MACHINE));
    let before = machine.file();
    for (name, value) in [
        ("code_mode.enabled", json!(true)),
        ("gateway.disable_spawn_guard", json!(true)),
        ("gateway.extra_stdio_commands", json!(["sh"])),
        ("mcp.host", json!("0.0.0.0")),
        ("mcp.port", json!(1)),
        ("agent_host.name", json!("x")),
        ("upstream", json!([])),
        ("agent_host", json!({"acp_v2": false})),
        ("agent_host.acp_v2.x", json!(false)),
        ("", json!(1)),
    ] {
        let taken = machine.take(only(name, value)).await.unwrap();
        assert_eq!(taken, Taken::default(), "{name}");
    }
    assert_eq!(machine.file(), before);
}

#[tokio::test]
async fn a_value_that_cannot_be_used_does_not_hold_up_the_others() {
    let machine = labby(Some(MACHINE));
    let mut given = only("code_mode.timeout_ms", json!(-5));
    given.insert(ACP_V2.into(), json!("yes"));
    given.insert(IDLE_STOP.into(), json!(0));
    given.insert("mcp_apps.manager".into(), json!(7));
    given.insert("upstream_request_timeout_ms".into(), json!({"$gt": 0}));
    given.insert("mcp_apps.settings".into(), json!(true));
    let taken = machine.take(given).await.unwrap();
    assert_eq!(taken.changed, ["mcp_apps.settings"]);
    assert_eq!(taken.refused.len(), 5, "{:?}", taken.refused);
    assert_eq!(machine.offers(), [false; 0]);
    let file = machine.file();
    assert!(file.contains("timeout_ms = 60000"), "{file}");
}

#[tokio::test]
async fn a_file_that_is_broken_is_left_alone_and_not_quoted() {
    let broken = "[agent_host]\nacp_v2 = \"sk-very-secret\n";
    let machine = labby(Some(broken));
    let said = machine.settings.given().await.unwrap_err();
    assert!(!said.contains("secret"), "{said}");
    let given = only(ACP_V2, json!(false));
    machine.take(given).await.unwrap_err();
    assert_eq!(machine.file(), broken);
    assert_eq!(machine.offers(), [false; 0]);
}

/// Whoever stops it waits for what is under way, so nothing is written after.
#[tokio::test]
async fn a_choice_waits_for_the_settings_being_taken() {
    let machine = labby(Some(MACHINE));
    let held = machine.settings.hold().await;
    let taking = machine.settings.take(only(ACP_V2, json!(false)), held);
    // Given up on halfway: what it began is still done before anybody chooses.
    drop(tokio::time::timeout(std::time::Duration::ZERO, taking).await);
    let _held = machine.settings.hold().await;
    let after = machine.file();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(machine.file(), after);
}

#[test]
fn a_rule_in_another_form_does_not_hold_the_others_up() {
    let rule = json!({"id": "a", "tool": "Bash", "match": "git log", "on": true,
        "agent": "claude", "made_at": 1, "new_field": [1]});
    let given = vec![json!({"id": 7}), rule, json!("made up")];
    let read: Vec<String> = (readable(given).into_iter())
        .map(|rule| rule.matches)
        .collect();
    assert_eq!(read, ["git log"]);
}

/// A rule that is being saved is saved before its owner's next choice, which
/// then clears it, also when nobody waits for it any more.
#[tokio::test]
async fn a_choice_waits_for_the_rules_being_taken() {
    let machine = labby(Some(MACHINE));
    let folder = machine.folder.path();
    let approvals = Approvals::new(folder.join("rules.sqlite3"), folder.to_owned());
    let settings = machine.settings.clone().with_approvals(approvals.clone());
    let owner = OwnerId::new("ana");
    let rule = json!({"id": "a", "tool": "Bash", "match": "git log", "on": true,
        "agent": "claude", "made_at": 1});
    for _ in 0..20 {
        let held = settings.hold().await;
        let taking = settings.take_rules(&owner, Some(readable(vec![rule.clone()])), &held);
        drop(tokio::time::timeout(std::time::Duration::ZERO, taking).await);
        drop(held);
        let held = settings.hold().await;
        settings.take_rules(&owner, None, &held).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        assert_eq!(approvals.list(&owner).await.unwrap().rules, []);
    }
}
