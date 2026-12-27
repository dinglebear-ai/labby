use serde_json::json;

use super::*;

/// A config folder with a record of `session` for the process `pid`.
fn config(pid: u32, record: &Value) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    std::fs::write(sessions.join(format!("{pid}.json")), record.to_string()).unwrap();
    std::fs::write(sessions.join(format!("{pid}.abc.key")), "secret").unwrap();
    dir
}

#[test]
fn the_config_folder_follows_the_adapters_environment() {
    let dir = |vars: &[(&str, &str)]| {
        config_dir(|name| {
            let found = vars.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| (*value).to_owned())
        })
    };
    assert_eq!(dir(&[("HOME", "/h")]), Some("/h/.claude".into()));
    let both = [("HOME", "/h"), ("CLAUDE_CONFIG_DIR", "/c")];
    assert_eq!(dir(&both), Some("/c".into()));
    let empty = [("HOME", "/h"), ("CLAUDE_CONFIG_DIR", "")];
    assert_eq!(dir(&empty), Some("/h/.claude".into()));
    assert_eq!(dir(&[]), None);
}

#[test]
fn reads_what_the_system_tells_of_a_process() {
    let mut stat = "7 (a b) c) S 5 6 6 0".to_owned();
    for field in 8..=21 {
        stat.push_str(&format!(" {field}"));
    }
    stat.push_str(" 4242 0");
    let expected = Process {
        parent: 5,
        group: 6,
        start: "4242".to_owned(),
    };
    assert_eq!(from_stat(&stat), Some(expected));
    assert_eq!(from_stat(&stat.replace(") S ", ") Z ")), None);
    assert_eq!(from_stat("nonsense"), None);

    let listed =
        from_ps("  7   5   6 S+   Thu Dec 24 09:05:01 2026\n  8 5 6 Z Thu Dec 24 09:05:01 2026\n");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[&7].start, "Thu Dec 24 09:05:01 2026");
    assert_eq!((listed[&7].parent, listed[&7].group), (5, 6));
}

/// `sleep`, as another Claude Code, in a process group of its own.
#[cfg(unix)]
struct Other(std::process::Child);

#[cfg(unix)]
impl Other {
    fn start() -> Self {
        use std::os::unix::process::CommandExt as _;
        let mut sleep = std::process::Command::new("sleep");
        Self(sleep.arg("60").process_group(0).spawn().unwrap())
    }

    fn record(&self) -> Value {
        let start = system::Processes::read().get(self.0.id()).unwrap().start;
        json!({
            "pid": self.0.id(),
            "sessionId": "s-1",
            "pidDomain": system::domain(),
            "procStart": start,
        })
    }
}

#[cfg(unix)]
impl Drop for Other {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

#[cfg(unix)]
#[test]
fn only_a_live_process_that_the_adapter_did_not_start_holds_a_session() {
    let other = Other::start();
    let pid = other.0.id();
    let held = |record: &Value, session: &str, adapter| {
        held_elsewhere(config(pid, record).path(), session, adapter)
    };
    let record = other.record();
    assert!(held(&record, "s-1", None));
    assert!(held(&record, "s-1", Some(1_999_999_999)));
    assert!(!held(&record, "s-2", None), "another session");
    assert!(!held(&record, "s-1", Some(pid)), "the adapter itself");
    // The test started it, as a launcher under the adapter would.
    assert!(!held(&record, "s-1", Some(std::process::id())));

    let with = |key: &str, value: Value| {
        let mut record = record.clone();
        record[key] = value;
        record
    };
    let reused = with("procStart", json!("1"));
    assert!(!held(&reused, "s-1", None), "a reused process id");
    let elsewhere = with("pidDomain", json!("linux:other:pid:[1]"));
    assert!(!held(&elsewhere, "s-1", None), "another machine's");
    let mut undated = with("procStart", Value::Null);
    assert!(!held(&undated, "s-1", None), "nothing says it is recent");
    undated["updatedAt"] = json!(jiff::Timestamp::now().as_millisecond());
    assert!(held(&undated, "s-1", None));
    let moved = with("pid", json!(pid + 1));
    assert!(!held(&moved, "s-1", None), "a record under another's name");

    let folder = config(pid, &record);
    drop(other);
    assert!(!held_elsewhere(folder.path(), "s-1", None), "it ended");
    let missing = folder.path().join("none");
    assert!(!held_elsewhere(&missing, "s-1", None));
}
