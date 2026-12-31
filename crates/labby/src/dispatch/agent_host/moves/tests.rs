use super::*;
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<String>>>;

/// A host that notes each step and answers with what `answer` gives: a
/// result, an error, or nothing and the end of the connection.
async fn side(
    name: &'static str,
    log: &Log,
    answer: impl Fn(&str) -> Option<Result<Value, i64>> + Send + 'static,
) -> Side {
    let (inbound, mut asked) = mpsc::channel::<String>(4);
    let (tell, outbound) = mpsc::channel(4);
    let log = Arc::clone(log);
    tokio::spawn(async move {
        while let Some(text) = asked.recv().await {
            let message: Value = serde_json::from_str(&text).unwrap();
            let method = message["method"].as_str().unwrap();
            let step = method.rsplit('/').next().unwrap();
            if step != "initialize" {
                log.lock().unwrap().push(format!("{name} {step}"));
            }
            let mut reply = json!({"jsonrpc": "2.0", "id": message["id"]});
            match answer(step) {
                None => return,
                Some(Ok(result)) => reply["result"] = result,
                Some(Err(code)) => reply["error"] = json!({"code": code, "message": "no"}),
            }
            tell.send(reply.to_string()).await.unwrap();
        }
    });
    Side::open(name, Ends { inbound, outbound }).await.unwrap()
}

/// Of a move that no other test has.
fn progress() -> Progress {
    let owner = OwnerId::new(uuid::Uuid::new_v4().to_string());
    Progress::start(&owner, "ahp-session:/s", "mac", true).unwrap()
}

fn plain(step: &str) -> Option<Result<Value, i64>> {
    Some(Ok(match step {
        "offer" => json!({
            "manifest": {"move": "m", "chats": [{"agentSession": "a"}], "files": [{"size": 0}]},
            "extras": [{}], "skipped": 0,
        }),
        "read" => json!({"data": ""}),
        "receive" => json!({"workingDirectories": ["file:///x"]}),
        _ => Value::Null,
    }))
}

/// Move with one step answered otherwise. Returns the steps after the copy
/// and the outcome.
async fn run(
    odd: &'static str,
    answer: fn() -> Option<Result<Value, i64>>,
) -> (Vec<String>, Result<Value, ToolError>) {
    let log = Log::default();
    let respond = move |step: &str| if step == odd { answer() } else { plain(step) };
    let mut from = side("from", &log, respond).await;
    let mut to = side("to", &log, respond).await;
    let progress = progress();
    let moved = carry("ahp-session:/s", json!({}), &mut from, &mut to, &progress).await;
    let log = log.lock().unwrap();
    let after = log.iter().position(|step| step == "to check");
    (log[after.map_or(0, |at| at + 1)..].to_vec(), moved)
}

#[tokio::test]
async fn the_session_is_given_up_before_it_is_taken() {
    let (steps, moved) = run("", || None).await;
    assert_eq!(steps, ["from commit", "to finish"]);
    assert_eq!(moved.unwrap()["working_directories"], json!(["file:///x"]));
}

#[tokio::test]
async fn the_copy_goes_only_when_the_session_surely_stayed() {
    let (steps, moved) = run("commit", || Some(Err(CONFLICT))).await;
    assert_eq!(steps, ["from commit", "to cancel"]);
    assert_eq!(moved.unwrap_err().kind(), "conflict");
    // Failed, or never answered: it may be gone there.
    for answer in [|| Some(Err(-32603)), || None] {
        let (steps, moved) = run("commit", answer).await;
        assert_eq!(steps, ["from commit"]);
        assert_eq!(moved.unwrap_err().kind(), "agent_host_move_unfinished");
    }
}

#[tokio::test]
async fn a_copy_that_fails_ends_the_move_on_both_sides() {
    let (steps, moved) = run("check", || Some(Err(CONFLICT))).await;
    assert_eq!(steps, ["to cancel", "from cancel"]);
    assert_eq!(moved.unwrap_err().kind(), "conflict");
}

#[tokio::test]
async fn a_move_that_was_given_up_is_only_finished() {
    let committed = || Some(Ok(json!({"committed": "m", "agentSession": "a"})));
    let (steps, moved) = run("offer", committed).await;
    assert_eq!(steps, ["from offer", "to finish"]);
    assert_eq!(moved.unwrap()["resumed_move"], true);
    let log = Log::default();
    let mut from = side("from", &log, move |_| committed()).await;
    let mut to = side("to", &log, |step| match step {
        "finish" => Some(Err(CONFLICT)),
        _ => plain(step),
    })
    .await;
    let progress = progress();
    let moved = carry("ahp-session:/s", json!({}), &mut from, &mut to, &progress).await;
    assert_eq!(moved.unwrap_err().kind(), "agent_host_move_unfinished");
}

#[test]
fn a_move_is_listed_for_its_owner_until_it_is_finished() {
    let (alice, eve) = (OwnerId::new("list-alice"), OwnerId::new("list-eve"));
    let start = || Progress::start(&alice, "ahp-session:/s", "mac", true);
    let list = |owner| list(owner, &json!({})).unwrap();
    let state = || list(&alice)[0]["state"].clone();
    let failed = |kind: &str| -> Result<Value, ToolError> {
        Err(ToolError::Sdk {
            sdk_kind: kind.into(),
            message: "no".into(),
        })
    };
    let first = start().unwrap();
    assert_eq!(
        (state(), list(&alice)[0]["to"].clone()),
        (json!("moving"), json!("mac"))
    );
    assert_eq!(list(&eve), json!([]));
    assert_eq!(start().err().unwrap().kind(), "conflict");
    assert_eq!(state(), "moving", "the first one goes on");
    first.end(&failed("conflict"));
    assert_eq!(state(), "failed");
    assert_eq!(list(&alice)[0]["error"]["message"], "no");
    start().unwrap().end(&failed(UNFINISHED));
    assert_eq!(state(), "unfinished");
    // Another try that does not even reach the other side changes nothing.
    start().unwrap().end(&failed("agent_host_peer_unreachable"));
    assert_eq!(state(), "unfinished");
    // Nor does one that asks the wrong Labby.
    let elsewhere = Progress::start(&alice, "ahp-session:/s", "tower", false);
    elsewhere.unwrap().end(&failed(UNFINISHED));
    assert_eq!(state(), "unfinished");
    let shown = list(&alice)[0].clone();
    assert_eq!((&shown["to"], shown.get("from")), (&json!("mac"), None));
    drop(start().unwrap());
    assert_eq!(state(), "unfinished");
    start().unwrap().end(&Ok(Value::Null));
    assert_eq!(state(), "done");
    assert!(list(&alice)[0].get("error").is_none());
    // Two tries can be told apart.
    assert_ne!(list(&alice)[0]["id"], shown["id"]);
    // One that stops on its own does not look busy for ever.
    drop(start().unwrap());
    assert_eq!(state(), "failed");
}

#[test]
fn a_move_is_forgotten_when_its_owner_says_so() {
    let (alice, eve) = (OwnerId::new("forget-alice"), OwnerId::new("forget-eve"));
    let forget = json!({"forget": "ahp-session:/s"});
    let count = |owner: &OwnerId, params: &Value| {
        let listed = list(owner, params).unwrap();
        listed.as_array().unwrap().len()
    };
    let going = Progress::start(&alice, "ahp-session:/s", "mac", true).unwrap();
    assert_eq!(count(&alice, &forget), 1, "it goes on");
    going.end(&Err(unfinished(&ToolError::Sdk {
        sdk_kind: "x".into(),
        message: "no".into(),
    })));
    assert_eq!(count(&eve, &forget), 0);
    assert_eq!(count(&alice, &json!({})), 1);
    assert_eq!(count(&alice, &forget), 0);
    assert_eq!(count(&alice, &json!({})), 0);
}

#[tokio::test]
async fn a_session_that_is_offered_again_is_not_unfinished() {
    let log = Log::default();
    let respond = |step: &str| match step {
        "receive" => Some(Err(CONFLICT)),
        step => plain(step),
    };
    let mut from = side("from", &log, respond).await;
    let mut to = side("to", &log, respond).await;
    let owner = OwnerId::new("offered again");
    let start = || Progress::start(&owner, "ahp-session:/s", "mac", true).unwrap();
    start().end(&Err(unfinished(&ToolError::Sdk {
        sdk_kind: "x".into(),
        message: "no".into(),
    })));
    let progress = start();
    let moved = carry("ahp-session:/s", json!({}), &mut from, &mut to, &progress).await;
    progress.end(&moved);
    assert_eq!(list(&owner, &json!({})).unwrap()[0]["state"], "failed");
}

#[tokio::test]
async fn what_is_copied_is_counted() {
    let log = Log::default();
    let respond = |step: &str| match step {
        "offer" => Some(Ok(json!({
            "manifest": {
                "move": "m", "chats": [{"agentSession": "a", "title": "Mine"}],
                "files": [{"size": 0}, {"size": MOVE_PART_BYTES + 5}],
            },
        }))),
        step => plain(step),
    };
    let mut from = side("from", &log, respond).await;
    let mut to = side("to", &log, respond).await;
    let owner = OwnerId::new("counted");
    let progress = Progress::start(&owner, "ahp-session:/s", "mac", false).unwrap();
    let moved = carry("ahp-session:/s", json!({}), &mut from, &mut to, &progress).await;
    progress.end(&moved);
    let shown = &list(&owner, &json!({})).unwrap()[0];
    assert_eq!(shown["total_bytes"], MOVE_PART_BYTES + 5);
    assert_eq!(shown["copied_bytes"], shown["total_bytes"]);
    assert_eq!(
        (&shown["title"], &shown["from"]),
        (&json!("Mine"), &json!("mac"))
    );
}

#[test]
fn a_restart_lists_the_moves_that_gave_a_session_up() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("unfinished-moves.json");
    assert_eq!(read_notes(&file).unwrap(), [], "none were ever noted");
    let owner = OwnerId::new("noted");
    let mut moves = Moves::new();
    let mut add = |session: &str, state, step, given_up| {
        let about = About {
            id: session.into(),
            session: session.into(),
            title: Some("Mine".into()),
            to: Some("mac".into()),
            from: None,
            state,
            step,
            copied_bytes: 0,
            total_bytes: 0,
            error: None,
            given_up,
        };
        let changed = Instant::now();
        moves.insert((owner.clone(), session.into()), Shown { changed, about });
    };
    // Where the copy is, not where a later try looked.
    let first = Some((None, Some("tower".to_owned())));
    add("a-commits", State::Moving, "finishing", None);
    add("b-tried-again", State::Moving, "stopping", first);
    add("c-unfinished", State::Unfinished, "finishing", None);
    add("d-copies", State::Moving, "copying", None);
    add("e-stayed", State::Failed, "finishing", None);
    add("f-is-there", State::Done, "finishing", None);
    write_notes(&file, &given_up(&moves)).unwrap();

    let noted = read_notes(&file).unwrap();
    let places: Vec<_> = (noted.iter())
        .map(|note| {
            (
                note.session.as_str(),
                note.to.as_deref(),
                note.from.as_deref(),
            )
        })
        .collect();
    let to_mac = |session| (session, Some("mac"), None);
    let from_tower = ("b-tried-again", None, Some("tower"));
    assert_eq!(
        places,
        [to_mac("a-commits"), from_tower, to_mac("c-unfinished")]
    );

    let mut after = Moves::new();
    take_up(&mut after, noted.clone());
    assert_eq!(given_up(&after), noted, "and after the next restart");
    let shown = &after[&(owner, "a-commits".to_owned())].about;
    assert_eq!(shown.state, State::Unfinished);
    assert_eq!(shown.title.as_deref(), Some("Mine"));
    // One that this process knows more about stays as it is.
    take_up(&mut moves, noted);
    let known = moves
        .values()
        .filter(|one| one.about.state == State::Moving);
    assert_eq!(known.count(), 3);
}

#[cfg(unix)]
#[test]
fn only_this_user_reads_the_noted_moves() {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("unfinished-moves.json");
    write_notes(&file, &[]).unwrap();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0);
    std::fs::write(&file, "{").unwrap();
    read_notes(&file).unwrap_err();
}
