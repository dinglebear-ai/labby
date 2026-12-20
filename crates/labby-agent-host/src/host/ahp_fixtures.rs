//! The AHP project's shared reducer fixtures, run through the host's own
//! commit path.
//!
//! Every AHP SDK runs `types/test-cases/reducers/*.json` against its own
//! reducers. This runs the root, session and chat ones against `Core`
//! instead: each fixture's initial state is put on a channel, its actions go
//! in as the mapper's (`dispatch_server`), and the host must accept each one
//! (or find it has no effect, or refuse an action type it does not know) and
//! end in the fixture's expected state, with no action of its own on the
//! channel, so a client mirroring the channel holds the same state.
//! The fixtures are vendored in `testdata/ahp-test-cases` (see its SOURCE).

use std::path::PathBuf;

use ahp_types::actions::StateAction;
use serde_json::Value;

use super::Limits;
use super::state::{Core, NO_EFFECT};

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/ahp-test-cases/reducers")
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
        other => return Err(format!("{other} channels are not served")),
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
        _ => serde_json::to_value(core.chat_state(channel)),
    }
    .map_err(|e| e.to_string())?;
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
    let mut paths: Vec<PathBuf> = std::fs::read_dir(fixture_dir())
        .expect("fixture dir")
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    assert!(paths.len() > 200, "fixtures missing: {}", paths.len());
    let mut failures = Vec::new();
    for path in &paths {
        let text = std::fs::read_to_string(path).expect("fixture reads");
        let fixture: Value = serde_json::from_str(&text).expect("fixture parses");
        match run(&fixture) {
            Ok(()) => {}
            Err(why) => failures.push(format!(
                "{} ({}): {why}",
                path.file_name().unwrap_or_default().to_string_lossy(),
                fixture["description"].as_str().unwrap_or_default()
            )),
        }
    }
    eprintln!(
        "{} AHP reducer fixtures: {} pass, {} fail",
        paths.len(),
        paths.len() - failures.len(),
        failures.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
