use serde_json::json;

use super::guard::{Files, before_write};
use super::record::{self, Change, Phase};
use super::start::{self, Start};
use super::*;
use crate::config::{ConfigScalarPatch, ConfigScalarValue, LabConfig};
use crate::dispatch::setup::settings::in_dotenv;

const UNIT: &str = "labby.service";

fn env(name: &str, value: &str) -> in_dotenv::Change {
    in_dotenv::Change {
        name: name.into(),
        value: Some(value.into()),
    }
}

/// An installation with a port in `.env` and a log format in config.toml.
struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".env"),
            "LABBY_MCP_HTTP_PORT=8765\nLABBY_PUBLIC_URL=https://old.example\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "config_version = 1\n[log]\nformat = \"json\"\n[public_urls]\n",
        )
        .unwrap();
        Self(dir)
    }

    fn root(&self) -> &Path {
        self.0.path()
    }

    fn text(&self, file: &str) -> String {
        std::fs::read_to_string(self.root().join(file)).unwrap()
    }

    /// What Settings does for a change.
    fn change(&self, config: &[ConfigScalarPatch], mut env: Vec<in_dotenv::Change>) {
        let config_path = self.root().join("config.toml");
        let env_path = self.root().join(".env");
        let current: LabConfig = toml::from_str(&self.text("config.toml")).unwrap();
        let files = Files {
            config: &current,
            config_path: &config_path,
            env_path: &env_path,
        };
        before_write(&files, config, &mut env).unwrap();
        crate::config::patch_config_scalars(&config_path, config).unwrap();
        in_dotenv::write(&env_path, &env, None).unwrap();
    }

    fn phase(&self) -> Option<Phase> {
        record::read(self.root())
            .unwrap()
            .map(|record| record.phase)
    }
}

#[test]
fn a_start_that_fails_has_the_next_one_put_the_old_values_back() {
    let home = Home::new();
    let before = (home.text(".env"), home.text("config.toml"));
    home.change(
        &[
            ConfigScalarPatch::new("log.format", ConfigScalarValue::String("text".into())),
            ConfigScalarPatch::new(
                "public_urls.mcp_gateway",
                ConfigScalarValue::String("https://mcp.example".into()),
            ),
        ],
        vec![env("LABBY_MCP_HTTP_PORT", "1"), env("LABBY_LOG", "debug")],
    );
    running::begin_trial(home.root(), UNIT.into()).unwrap();

    assert_eq!(start::at(home.root(), "other.service").unwrap(), Start::Go);
    assert_eq!(start::at(home.root(), UNIT).unwrap(), Start::Go);
    assert!(home.text(".env").contains("PORT=1\n"), "it is on trial");

    let Start::Again(record) = start::at(home.root(), UNIT).unwrap() else {
        panic!("the process before never got to serve");
    };
    assert_eq!(record.changes.len(), 4);
    assert_eq!(home.text(".env").trim_end(), before.0.trim_end());
    assert_eq!(home.text("config.toml"), before.1);

    assert!(matches!(home.phase(), Some(Phase::Undone { .. })));
    assert_eq!(start::at(home.root(), UNIT).unwrap(), Start::Go, "no loop");
}

/// The SDK choice holds at once in config.toml, but not in a variable.
#[test]
fn a_setting_that_waits_only_as_a_variable_is_remembered_too() {
    const KEY: &str = "setup.install_android_sdk";
    const NAME: &str = "LABBY_ENABLE_ANDROID_SDK";
    let home = Home::new();
    let in_config = [ConfigScalarPatch::new(KEY, ConfigScalarValue::Bool(true))];
    home.change(&in_config, Vec::new());
    assert_eq!(home.phase(), None);

    let path = home.root().join(".env");
    std::fs::write(&path, format!("{}\n{NAME}=true\n", home.text(".env"))).unwrap();
    let in_config = [ConfigScalarPatch::new(
        KEY,
        ConfigScalarValue::UnsetOptional,
    )];
    home.change(&in_config, vec![env(NAME, "false")]);
    assert_eq!(home.phase(), Some(Phase::Saved));
    let record = record::read(home.root()).unwrap().unwrap();
    assert_eq!(record.changes.len(), 2);
}

#[test]
fn a_restart_by_somebody_else_does_not_use_up_the_trial() {
    let home = Home::new();
    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "9000")]);
    running::begin_trial(home.root(), UNIT.into()).unwrap();
    for _ in 0..3 {
        assert_eq!(start::at(home.root(), UNIT).unwrap(), Start::Go);
        running::start_trial_over(home.root(), UNIT).unwrap();
    }
    assert!(home.text(".env").contains("PORT=9000"));
}

#[test]
fn a_restart_from_outside_accepts_what_was_saved() {
    let home = Home::new();
    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "9000")]);
    assert_eq!(start::at(home.root(), UNIT).unwrap(), Start::Go);
    assert_eq!(home.phase(), None);
    assert!(home.text(".env").contains("PORT=9000"));
}

#[test]
fn the_value_that_holds_is_the_one_remembered() {
    let home = Home::new();
    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "9000")]);
    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "9001")]);
    let record = record::read(home.root()).unwrap().unwrap();
    assert_eq!(
        record.changes,
        [Change {
            place: Place::Dotenv,
            name: "LABBY_MCP_HTTP_PORT".into(),
            old: Some(json!("8765")),
        }]
    );
    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "8765")]);
    assert_eq!(home.phase(), None, "changed back: nothing waits");
}

#[test]
fn labby_goes_on_answering_to_its_old_address() {
    let home = Home::new();
    home.change(&[], vec![env("LABBY_PUBLIC_URL", "https://new.example")]);
    assert!(
        home.text(".env")
            .contains("LABBY_MCP_ALLOWED_HOSTS=old.example\n")
    );
    home.change(
        &[],
        vec![env("LABBY_PUBLIC_URL", "https://new.example/labby")],
    );
    assert!(
        home.text(".env")
            .contains("LABBY_MCP_ALLOWED_HOSTS=old.example\n"),
        "the same host"
    );
}

#[test]
fn nothing_changes_during_a_trial() {
    let home = Home::new();
    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "9000")]);
    changeable(home.root()).unwrap();
    running::begin_trial(home.root(), UNIT.into()).unwrap();
    assert_eq!(changeable(home.root()).unwrap_err().kind(), "conflict");
}

#[test]
fn an_address_is_tried_before_it_is_saved() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    assert!(running::listenable("127.0.0.1", port, 1).is_err());
    running::listenable("127.0.0.1", port, port).expect("its own port");
    // Reserved for documentation, so no machine has it.
    assert!(running::listenable("192.0.2.1", 8765, 8765).is_err());
    running::listenable("[127.0.0.1]", 0, 1).expect("brackets");
}

#[cfg(target_os = "linux")]
#[test]
fn the_unit_is_the_last_service_of_the_cgroup() {
    let unit = running::unit_in;
    assert_eq!(
        unit("0::/system.slice/labby.service\n").as_deref(),
        Some(UNIT)
    );
    assert_eq!(unit("0::/user.slice/session-1.scope\n"), None);
}

#[test]
fn a_start_without_systemd_takes_the_saved_values() {
    let home = Home::new();
    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "9000")]);
    let record = || record::read(home.root()).unwrap().unwrap();
    running::started_unsupervised(home.root(), &record()).unwrap();
    assert!(home.phase().is_none());

    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "9001")]);
    running::begin_trial(home.root(), UNIT.into()).unwrap();
    running::started_unsupervised(home.root(), &record()).unwrap();
    assert!(home.phase().is_some(), "the trial is the unit's");
}

#[test]
fn a_value_from_outside_is_the_one_that_is_tried() {
    use crate::dispatch::helpers::{with_env_keys_set_outside_dotenv, with_env_override};

    let home = Home::new();
    let config: LabConfig = toml::from_str("[mcp]\nhost = \"192.0.2.1\"\n").unwrap();
    let files = Files {
        config: &config,
        config_path: &home.root().join("config.toml"),
        env_path: &home.root().join(".env"),
    };
    let host = "LABBY_MCP_HTTP_HOST".to_owned();
    let process = std::collections::HashMap::from([(host.clone(), "127.0.0.1".to_owned())]);
    let value = || guard::value_after(&files, &host, "mcp.host").unwrap();
    with_env_override(process, || {
        assert_eq!(value().as_deref(), Some("192.0.2.1"));
        with_env_keys_set_outside_dotenv([host.clone()].into(), || {
            assert_eq!(value().as_deref(), Some("127.0.0.1"));
        });
    });
}

/// A typing error that was never used is no name of Labby's.
#[test]
fn only_the_address_in_use_stays_allowed() {
    const NAMES: &str = "LABBY_MCP_ALLOWED_HOSTS";
    let home = Home::new();
    let before = home.text(".env");
    let address = |value| home.change(&[], vec![env("LABBY_PUBLIC_URL", value)]);

    address("https://mistyped.example");
    assert!(home.text(".env").contains(&format!("{NAMES}=old.example")));
    address("https://new.example");
    assert!(!home.text(".env").contains("mistyped"));
    assert!(home.text(".env").contains(&format!("{NAMES}=old.example")));
    address("https://old.example");
    assert_eq!(home.text(".env").trim_end(), before.trim_end());
    assert_eq!(home.phase(), None, "nothing waits");

    // Names that somebody added in the meantime stay.
    address("https://new.example");
    home.change(&[], vec![env(NAMES, "old.example,mine.example")]);
    address("https://old.example");
    assert!(home.text(".env").contains("mine.example"));
}

#[test]
fn a_trial_that_nobody_confirms_is_taken_back() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let home = Home::new();
    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "9000")]);
    running::begin_trial(home.root(), UNIT.into()).unwrap();
    let id = record::read(home.root()).unwrap().unwrap().id;
    let leaving = AtomicBool::new(false);
    assert!(!running::take_back(home.root(), "another", &leaving));
    assert!(!leaving.load(Ordering::Acquire));

    assert!(running::take_back(home.root(), &id, &leaving));
    assert!(leaving.load(Ordering::Acquire));
    assert!(home.text(".env").contains("PORT=8765"));
    assert!(matches!(home.phase(), Some(Phase::Undone { .. })));
    assert!(!running::take_back(home.root(), &id, &leaving), "only once");
}

/// A save that is half done and a start must not mix.
#[test]
fn a_start_waits_for_a_save() {
    let home = Home::new();
    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "9000")]);
    running::begin_trial(home.root(), UNIT.into()).unwrap();
    let saving = lock(home.root()).unwrap();
    std::thread::scope(|scope| {
        let start = scope.spawn(|| start::at(home.root(), UNIT).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!start.is_finished());
        drop(saving);
        assert_eq!(start.join().unwrap(), Start::Go);
    });
}

/// The Labby from before still answers for a moment, and that proves nothing.
#[test]
fn only_a_labby_that_started_with_the_values_is_confirmed() {
    let home = Home::new();
    home.change(&[], vec![env("LABBY_MCP_HTTP_PORT", "9000")]);
    let id = record::read(home.root()).unwrap().unwrap().id;
    let confirm = || running::take_as_read(home.root(), &id).is_ok();
    assert!(!confirm(), "it only waits for a restart");
    running::begin_trial(home.root(), UNIT.into()).unwrap();
    assert!(!confirm(), "nothing has started yet");
    assert_eq!(start::at(home.root(), UNIT).unwrap(), Start::Go);
    assert!(running::take_as_read(home.root(), "another").is_err());
    assert!(confirm());
    assert_eq!(home.phase(), None);
}
