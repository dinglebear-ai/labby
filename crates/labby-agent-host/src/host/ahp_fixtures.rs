//! The AHP project's shared reducer fixtures, run through the host's own
//! commit path.
//!
//! Every AHP SDK runs `types/test-cases/reducers/*.json` against its own
//! reducers. This runs them against `Core`. Each fixture's initial state is
//! put on a channel. Except for watches and the catalogue, its actions go
//! in as the mapper's (`dispatch_server`), and the host must accept each one
//! (or find it has no effect, or refuse an action type it does not know) and
//! end in the fixture's expected state, with no action of its own on the
//! channel, so a client mirroring the channel holds the same state.
//! The cases are downloaded on first use (see `ahp_test_cases`).

use std::path::{Path, PathBuf};
use std::process::Command;

use ahp_types::actions::StateAction;
use serde_json::Value;

use super::Limits;
use super::state::{Core, NO_EFFECT};

/// The AHP 1.1.0 release commit, the release of the `ahp` crates the host
/// uses. Bump it with them.
const AHP_RELEASE: &str = "a501ea480fde1adc2675243039cb6195085f4b96";
const AHP_REPO: &str = "https://github.com/microsoft/agent-host-protocol.git";

fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .map_err(|e| format!("git {args:?}: {e}"))?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("git {args:?} failed: {status}"))
}

/// `types/test-cases` of the AHP repository at `AHP_RELEASE`, fetched with
/// git into the temp dir on first use and kept there.
pub(super) fn ahp_test_cases() -> PathBuf {
    static CASES: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    CASES.get_or_init(download).clone()
}

fn download() -> PathBuf {
    let cache = std::env::temp_dir().join(format!("ahp-test-cases-{AHP_RELEASE}"));
    let cases = cache.join("types/test-cases");
    if cases.is_dir() {
        return cases;
    }
    let partial = cache.with_extension(format!("part-{}", std::process::id()));
    let fetched = std::fs::create_dir_all(&partial)
        .map_err(|e| e.to_string())
        .and_then(|()| git(&partial, &["init", "-q"]))
        .and_then(|()| {
            git(
                &partial,
                &["sparse-checkout", "set", "--no-cone", "types/test-cases"],
            )
        })
        .and_then(|()| {
            git(
                &partial,
                &[
                    "fetch",
                    "-q",
                    "--depth",
                    "1",
                    "--filter=blob:none",
                    AHP_REPO,
                    AHP_RELEASE,
                ],
            )
        })
        .and_then(|()| git(&partial, &["checkout", "-q", "FETCH_HEAD"]));
    if fetched.is_err() {
        drop(std::fs::remove_dir_all(&partial));
    }
    assert!(
        fetched.is_ok(),
        "could not download AHP's test cases from {AHP_REPO}: {fetched:?}"
    );
    // Another test process may have finished first; either copy will do.
    if std::fs::rename(&partial, &cache).is_err() {
        drop(std::fs::remove_dir_all(&partial));
    }
    cases
}

fn fixture_dir() -> PathBuf {
    ahp_test_cases().join("reducers")
}

/// The fixtures compare with null members removed, as the AHP runners do.
fn strip_nulls(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k, strip_nulls(v)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(strip_nulls).collect()),
        other => other,
    }
}

/// Runs one fixture; `Err` says how the host differed.
fn run(fixture: &Value) -> Result<(), String> {
    let reducer = fixture["reducer"].as_str().unwrap_or_default();
    let channel = match reducer {
        "root" => ahp_types::common::ROOT_RESOURCE_URI,
        "session" => "ahp-session:/fixture",
        "chat" => "ahp-chat:/fixture",
        "automation" => return run_catalogue(fixture),
        "automationRun" => "ahp-automation-run:/fixture",
        "annotations" => "ahp-annotations:/fixture",
        "canvas" => "ahp-canvas:/fixture",
        "changeset" => "ahp-changeset:/fixture",
        "resourceWatch" => return run_watch(fixture),
        "terminal" => "ahp-terminal:/fixture",
        other => return Err(format!("no channel is known for {other}")),
    };
    let mut core = Core::new(Limits::default(), Vec::new());
    core.seed_for_test(channel, fixture["initial"].clone())?;
    for raw in fixture["actions"].as_array().into_iter().flatten() {
        let action: StateAction =
            serde_json::from_value(raw.clone()).map_err(|e| format!("action decodes: {e}"))?;
        let before = core.seq_for_test();
        let unknown = matches!(action, StateAction::Unknown(_));
        match core.dispatch_server(channel, action) {
            Ok(seq) => {
                let own = core.committed_since(channel, seq);
                if let Some(extra) = own.first() {
                    return Err(format!(
                        "host added {} after {}",
                        extra["action"]["type"], raw["type"]
                    ));
                }
            }
            // The fixtures only ask that an unknown action leave the state
            // alone; the host refuses one outright, which does.
            Err(reason) if reason == NO_EFFECT || unknown => {
                if core.seq_for_test() != before {
                    return Err(format!("{} was broadcast without effect", raw["type"]));
                }
            }
            Err(reason) => return Err(format!("host refused {}: {reason}", raw["type"])),
        }
    }
    let actual = match reducer {
        "root" => serde_json::to_value(core.root_state()),
        "session" => serde_json::to_value(core.session_state(channel)),
        "chat" => serde_json::to_value(core.chat_state(channel)),
        "automationRun" => serde_json::to_value(core.run(channel).map(|run| run.state)),
        "annotations" => {
            Ok(serde_json::json!({"annotations": core.annotations("ahp-session:/fixture")}))
        }
        "terminal" => Ok(core.terminal_state(channel).unwrap_or_default()),
        "changeset" => Ok(core.changeset_state(channel).unwrap_or_default()),
        "canvas" => serde_json::to_value(core.canvas_state(channel)),
        other => return Err(format!("{other} state is not compared yet")),
    }
    .map_err(|e| e.to_string())?;
    compare(actual, fixture)
}

/// Watch changes go straight to subscribers without entering the replay log.
fn run_watch(fixture: &Value) -> Result<(), String> {
    use super::window::Out;
    use serde_json::json;

    let uri = "ahp-resource-watch:/fixture";
    let initial = &fixture["initial"];
    let mut core = Core::new(Limits::default(), vec![]);
    core.seed_for_test(
        "ahp-session:/fixture",
        json!({
            "provider": "claude", "title": "fixture", "status": 1, "lifecycle": "ready",
            "activeClients": [], "chats": [], "workingDirectories": [initial["root"]],
        }),
    )?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let conn = core.add_conn(
        crate::OwnerId::new("fixture"),
        tx,
        Default::default(),
        Default::default(),
    );
    let grant = core.grants(conn, None).pop().ok_or("no watch folder")?;
    let folder = grant.folder.clone();
    let (stop, _keep) = tokio::sync::oneshot::channel();
    core.add_watch(conn, uri.to_owned(), (grant, folder), initial.clone(), stop)
        .map_err(|e| format!("add watch: {e:?}"))?;
    core.subscribe(conn, uri, None).ok_or("no watch")?;
    for raw in fixture["actions"].as_array().ok_or("no actions")? {
        let action = serde_json::from_value(raw.clone()).map_err(|e| e.to_string())?;
        match action {
            StateAction::ResourceWatchChanged(_) => {
                let items = raw["changes"]["items"].as_array().ok_or("no changes")?;
                if !core.watch_changed(uri, items) {
                    return Err("watch ended".into());
                }
                let Ok(Out::Text(text)) = rx.try_recv() else {
                    return Err("missing watch notification".into());
                };
                let sent: Value = serde_json::from_str(&text.take()).map_err(|e| e.to_string())?;
                if sent["params"]["channel"] != uri || sent["params"]["action"] != *raw {
                    return Err(format!("wrong watch notification: {sent}"));
                }
            }
            StateAction::Unknown(_) => {
                core.dispatch_server(uri, action)
                    .expect_err("unknown watch action");
            }
            _ => return Err(format!("unexpected watch action: {raw}")),
        }
    }
    if !rx.is_empty() {
        return Err("extra watch notification".into());
    }
    let snapshot = core.subscribe(conn, uri, None).ok_or("watch gone")?;
    compare(snapshot["state"].clone(), fixture)
}

/// The catalogue is an owner's, so its actions go in by owner.
fn run_catalogue(fixture: &Value) -> Result<(), String> {
    let mut core = Core::new(Limits::default(), Vec::new());
    let owner = crate::OwnerId::new("fixture");
    core.seed_for_test("ahp-automations://", fixture["initial"].clone())?;
    for raw in fixture["actions"].as_array().into_iter().flatten() {
        let action: StateAction =
            serde_json::from_value(raw.clone()).map_err(|e| format!("action decodes: {e}"))?;
        core.commit_catalogue(&owner, &action, None);
    }
    let actual = serde_json::to_value(core.catalogue_for_test("fixture"));
    compare(actual.map_err(|e| e.to_string())?, fixture)
}

fn compare(actual: Value, fixture: &Value) -> Result<(), String> {
    let expected = fixture["expected"].clone();
    let (actual, expected) = (strip_nulls(actual), strip_nulls(expected));
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "state differs\nactual:   {actual}\nexpected: {expected}"
        ))
    }
}

#[test]
fn shared_reducer_fixtures_hold_on_the_host() {
    let mut fixtures: Vec<(PathBuf, Value)> = std::fs::read_dir(fixture_dir())
        .expect("fixture dir")
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| {
            let text = std::fs::read_to_string(&path).expect("fixture reads");
            (
                path,
                serde_json::from_str::<Value>(&text).expect("fixture parses"),
            )
        })
        .collect();
    fixtures.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(fixtures.len(), 351, "the fixtures of the release");
    let mut failures = Vec::new();
    for (path, fixture) in &fixtures {
        if let Err(why) = run(fixture) {
            failures.push(format!(
                "{} ({}): {why}",
                path.file_name().unwrap_or_default().to_string_lossy(),
                fixture["description"].as_str().unwrap_or_default()
            ));
        }
    }
    eprintln!(
        "{} AHP reducer fixtures: {} pass, {} fail",
        fixtures.len(),
        fixtures.len() - failures.len(),
        failures.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
