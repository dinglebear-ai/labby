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
    side_told(name, log, move |step, _| answer(step)).await
}

/// [`side`] whose `answer` also sees the parameters.
async fn side_told(
    name: &'static str,
    log: &Log,
    answer: impl Fn(&str, &Value) -> Option<Result<Value, i64>> + Send + 'static,
) -> Side {
    let (inbound, mut asked) = mpsc::channel::<String>(4);
    let (tell, outbound) = mpsc::channel(4);
    let log = Arc::clone(log);
    tokio::spawn(async move {
        while let Some(text) = asked.recv().await {
            let message: Value = serde_json::from_str(&text).unwrap();
            let method = message["method"].as_str().unwrap();
            let step = method.rsplit('/').next().unwrap();
            if step == "unsubscribe" {
                assert!(message.get("id").is_none(), "{message}");
                continue;
            }
            if !["initialize", "subscribe", "resolveSessionConfig"].contains(&step) {
                log.lock().unwrap().push(format!("{name} {step}"));
            }
            let mut reply = json!({"jsonrpc": "2.0", "id": message["id"]});
            match answer(step, &message["params"]) {
                None => return,
                // A refusal that says more than its code.
                Some(Ok(result)) if result.get("refused").is_some() => {
                    reply["error"] =
                        json!({"code": CONFLICT, "message": "no", "data": result["refused"]});
                }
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
            "manifest": {"move": "m", "chats": [{"provider": "claude", "agentSession": "a"}], "files": [{"size": 0}]},
            "extras": [{}], "skipped": 0, "accounts": ["work"],
        }),
        "subscribe" => runs_on("work"),
        "resolveSessionConfig" => offers(&[("home", "Home"), ("work", "Work")]),
        "read" => json!({"data": ""}),
        "receive" => json!({"workingDirectories": ["file:///x"]}),
        _ => Value::Null,
    }))
}

/// What a host says of a Claude session that runs on ACCOUNT.
fn runs_on(account: &str) -> Value {
    json!({"snapshot": {"state": {"provider": "claude", "_meta": {"account": account}}}})
}

/// The accounts of a host, by id and name. The first is the default.
fn offers(accounts: &[(&str, &str)]) -> Value {
    let (ids, names): (Vec<_>, Vec<_>) = accounts.iter().copied().unzip();
    let account = json!({"default": ids.first(), "enum": ids, "enumLabels": names});
    json!({"schema": {"properties": {"account": account}}})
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
    let moved = carry(
        "ahp-session:/s",
        Wanted::default(),
        &mut from,
        &mut to,
        &progress,
    )
    .await;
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
    let moved = carry(
        "ahp-session:/s",
        Wanted::default(),
        &mut from,
        &mut to,
        &progress,
    )
    .await;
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
    let moved = carry(
        "ahp-session:/s",
        Wanted::default(),
        &mut from,
        &mut to,
        &progress,
    )
    .await;
    progress.end(&moved);
    assert_eq!(list(&owner, &json!({})).unwrap()[0]["state"], "failed");
}

#[tokio::test]
async fn what_is_copied_is_counted() {
    let log = Log::default();
    let respond = |step: &str| match step {
        "offer" => Some(Ok(json!({
            "manifest": {
                "move": "m", "chats": [{"provider": "claude", "agentSession": "a", "title": "Mine"}],
                "files": [{"size": 0}, {"size": MOVE_PART_BYTES + 5}],
            },
        }))),
        step => plain(step),
    };
    let mut from = side("from", &log, respond).await;
    let mut to = side("to", &log, respond).await;
    let owner = OwnerId::new("counted");
    let progress = Progress::start(&owner, "ahp-session:/s", "mac", false).unwrap();
    let moved = carry(
        "ahp-session:/s",
        Wanted::default(),
        &mut from,
        &mut to,
        &progress,
    )
    .await;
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

/// Move a session that runs on `account` to a Labby that has `there`. Returns
/// the steps, what the other Labby was told to receive, and the outcome.
async fn between(
    account: &'static str,
    there: &'static [(&'static str, &'static str)],
    chats: &'static [(&'static str, &'static str)],
    wanted: Wanted,
    is_old: bool,
) -> (Vec<String>, Value, Result<Value, ToolError>) {
    let log = Log::default();
    let mut from = side("from", &log, move |step| match step {
        "subscribe" => Some(Ok(runs_on(account))),
        "resolveSessionConfig" => Some(Ok(offers(&[(account, "Mine")]))),
        "offer" => {
            let (agents, accounts): (Vec<_>, Vec<_>) = chats.iter().copied().unzip();
            let chat = |agent| json!({"provider": agent, "agentSession": agent});
            let mut offer = json!({"manifest": {
                "move": "m", "files": [], "chats": agents.into_iter().map(chat).collect::<Vec<_>>(),
            }});
            if !is_old {
                offer["accounts"] = json!(accounts);
            }
            Some(Ok(offer))
        }
        step => plain(step),
    })
    .await;
    let told = Arc::new(Mutex::new(Value::Null));
    let hears = Arc::clone(&told);
    let mut to = side_told("to", &log, move |step, params| match step {
        "resolveSessionConfig" if params["provider"] == "claude" => Some(Ok(offers(there))),
        "resolveSessionConfig" => Some(Ok(offers(&[("codex-here", "Codex here")]))),
        "receive" => {
            let accounts = &params["accounts"];
            *hears.lock().unwrap() = json!({"account": params["account"], "accounts": accounts});
            let echo = if is_old { &Value::Null } else { accounts };
            Some(Ok(json!({"workingDirectories": [], "accounts": echo})))
        }
        step => plain(step),
    })
    .await;
    let moved = carry("ahp-session:/s", wanted, &mut from, &mut to, &progress()).await;
    let (log, told) = (log.lock().unwrap().clone(), told.lock().unwrap().clone());
    (log, told, moved)
}

const CLAUDE_CHAT: &[(&str, &str)] = &[("claude", "work")];

#[tokio::test]
async fn a_session_keeps_its_account_where_the_other_labby_has_it() {
    let there = &[("home", "Home"), ("work", "Work there")];
    for is_old in [false, true] {
        let (_, told, moved) = between("work", there, CLAUDE_CHAT, Wanted::default(), is_old).await;
        // Not the default there. A Labby from before this reads `account`.
        assert_eq!(told, json!({"account": "work", "accounts": ["work"]}));
        assert_eq!(moved.unwrap()["account"], "work");
    }
}

#[tokio::test]
async fn a_session_whose_account_is_not_there_stays_until_its_owner_picks_one() {
    let there = &[("home", "Home"), ("spare", "Spare")];
    let (steps, _, moved) = between("work", there, CLAUDE_CHAT, Wanted::default(), false).await;
    // Its agent was not even stopped.
    assert_eq!(steps, [""; 0]);
    let error = moved.unwrap_err();
    assert_eq!(error.kind(), "agent_host_move_account");
    let said = error.user_message();
    assert!(
        said.contains("`Mine`") && said.contains("`Home`, `Spare`"),
        "{said}"
    );
    let more = error.extra_fields();
    assert_eq!(more["account"], json!({"id": "work", "label": "Mine"}));
    assert_eq!(more["provider"], "claude");
    assert_eq!(more["choices"][1], json!({"id": "spare", "label": "Spare"}));

    let picks = Wanted {
        account: Some("spare".into()),
        ..Wanted::default()
    };
    let (_, told, moved) = between("work", there, CLAUDE_CHAT, picks, false).await;
    assert_eq!(told, json!({"account": "spare", "accounts": ["spare"]}));
    assert_eq!(moved.unwrap()["account"], "spare");
}

/// Two machines can each have a `Mine`, and a list with that name alone would
/// read as if the session could keep its account.
#[tokio::test]
async fn an_account_of_the_same_name_is_not_said_to_be_the_same() {
    let there = &[("other", "Mine")];
    let (_, _, moved) = between("work", there, CLAUDE_CHAT, Wanted::default(), false).await;
    let error = moved.unwrap_err();
    let said = error.user_message();
    assert!(said.contains("`Mine`, which to does not have; the `Mine` there was added on its own and can be another login."), "{said}");
}

/// The id says which folder it is in, and that can be the same on two machines
/// that are signed in to different accounts.
#[tokio::test]
async fn a_machines_own_login_is_not_taken_for_that_of_another_machine() {
    let there = &[("home", "Home"), ("machine-x", "Its login")];
    let chats = &[("claude", "machine-x")];
    let (_, _, moved) = between("machine-x", there, chats, Wanted::default(), false).await;
    assert_eq!(moved.unwrap_err().kind(), "agent_host_move_account");
    // Picked by its name, it is that one.
    let picks = Wanted {
        account: Some("machine-x".into()),
        ..Wanted::default()
    };
    let (_, told, _) = between("machine-x", there, chats, picks, false).await;
    assert_eq!(told["accounts"], json!(["machine-x"]));
}

#[tokio::test]
async fn the_chat_of_another_agent_keeps_its_account_too() {
    let there = &[("work", "Work")];
    let chats = &[("claude", "work"), ("codex", "codex-there")];
    let (steps, _, moved) = between("work", there, chats, Wanted::default(), false).await;
    assert_eq!(steps, ["from offer", "to cancel", "from cancel"]);
    let error = moved.unwrap_err();
    assert_eq!(error.kind(), "agent_host_move_account");
    assert_eq!(error.extra_fields()["provider"], "codex");
    let picks = || Wanted {
        accounts: HashMap::from([("codex".into(), "codex-here".into())]),
        ..Wanted::default()
    };
    let (_, told, moved) = between("work", there, chats, picks(), false).await;
    assert_eq!(told["accounts"], json!(["work", "codex-here"]));
    moved.unwrap();
    // One from before this would put it on its default without a word.
    let (steps, _, moved) = between("work", there, chats, picks(), true).await;
    assert_eq!(steps.last().unwrap(), "from cancel");
    assert!(
        moved
            .unwrap_err()
            .user_message()
            .contains("update it first")
    );
}

#[tokio::test]
async fn a_session_whose_account_nobody_knows_stays() {
    let log = Log::default();
    let quiet = |step: &str| match step {
        "subscribe" => Some(Ok(json!({"snapshot": {"state": {"provider": "claude"}}}))),
        "offer" => {
            let mut offer = plain(step).unwrap().unwrap();
            offer["accounts"] = Value::Null;
            Some(Ok(offer))
        }
        step => plain(step),
    };
    let mut from = side("from", &log, quiet).await;
    let mut to = side("to", &log, plain).await;
    let progress = progress();
    let moved = carry(
        "ahp-session:/s",
        Wanted::default(),
        &mut from,
        &mut to,
        &progress,
    )
    .await;
    assert_eq!(moved.unwrap_err().kind(), "agent_host_move_account");
    assert_eq!(log.lock().unwrap()[1..], ["to cancel", "from cancel"]);
}

/// Two chats of one agent, of which only one has to change.
#[tokio::test]
async fn a_pick_is_only_for_the_chats_whose_account_is_not_there() {
    let there = &[("work", "Work"), ("spare", "Spare")];
    let chats = &[("claude", "work"), ("claude", "away"), ("claude", "work")];
    let picks = Wanted {
        accounts: HashMap::from([("claude".into(), "spare".into())]),
        ..Wanted::default()
    };
    let (_, told, moved) = between("work", there, chats, picks, false).await;
    assert_eq!(told["accounts"], json!(["work", "spare", "work"]));
    moved.unwrap();
}

/// The other Labby lists the account, and says only when the session comes that
/// it is signed out there.
#[tokio::test]
async fn a_pick_is_also_for_the_chat_whose_account_cannot_be_used() {
    let log = Log::default();
    for (picked, works) in [(None, false), (Some("work"), false), (Some("home"), true)] {
        let mut from = side("from", &log, plain).await;
        let mut to = side_told("to", &log, |step, params| match step {
            "receive" if params["accounts"][0] == "work" => {
                Some(Ok(json!({"refused": {"accountOfChat": 0}})))
            }
            "receive" => Some(Ok(json!({"accounts": params["accounts"]}))),
            step => plain(step),
        })
        .await;
        let pick = picked.map(|id| ("claude".to_owned(), id.to_owned()));
        let wanted = Wanted {
            accounts: pick.into_iter().collect(),
            ..Wanted::default()
        };
        let moved = carry("ahp-session:/s", wanted, &mut from, &mut to, &progress()).await;
        if works {
            assert_eq!(moved.unwrap()["account"], "home");
        } else {
            let error = moved.unwrap_err();
            assert_eq!(error.kind(), "agent_host_move_account", "{picked:?}");
            let choices = &error.extra_fields()["choices"];
            assert_eq!(*choices, json!([{"id": "home", "label": "Home"}]));
        }
    }
}

/// The account went between the two Labbys' part of the move.
#[tokio::test]
async fn a_move_that_waits_for_an_account_says_which_ones_there_are() {
    let log = Log::default();
    let told = Arc::new(Mutex::new(Vec::new()));
    let try_with = async |wanted: Wanted| {
        let mut from = side("from", &log, |step| match step {
            "offer" => Some(Ok(json!({"committed": "m", "agentSession": "a"}))),
            // It is listed nowhere.
            "subscribe" => Some(Err(CONFLICT)),
            step => plain(step),
        })
        .await;
        let hears = Arc::clone(&told);
        let mut to = side_told("to", &log, move |step, params| match step {
            "finish" => {
                hears.lock().unwrap().push(params.clone());
                Some(Ok(if params["accounts"]["claude"] == "home" {
                    Value::Null
                } else {
                    json!({"refused": {"provider": "claude", "account": "work"}})
                }))
            }
            step => plain(step),
        })
        .await;
        carry("ahp-session:/s", wanted, &mut from, &mut to, &progress()).await
    };
    let error = try_with(Wanted::default()).await.unwrap_err();
    assert_eq!(error.kind(), "agent_host_move_unfinished");
    let said = error.user_message();
    assert!(
        said.ends_with("Choose the account it goes on with there: `Home`"),
        "{said}"
    );
    let more = error.extra_fields();
    assert_eq!(more["provider"], "claude");
    assert_eq!(more["account"], json!({"id": "work", "label": "Work"}));
    assert_eq!(more["choices"], json!([{"id": "home", "label": "Home"}]));

    let picks = Wanted {
        accounts: HashMap::from([("claude".into(), "home".into())]),
        ..Wanted::default()
    };
    assert_eq!(try_with(picks).await.unwrap()["resumed_move"], true);
    // A Labby from before `accounts` reads this, as it did.
    let named = Wanted {
        account: Some("home".into()),
        ..Wanted::default()
    };
    try_with(named).await.unwrap_err();
    assert_eq!(told.lock().unwrap()[2]["account"], "home");
}

struct Plain;

impl labby_agent_host::accounts::SecretSealer for Plain {
    fn seal(&self, _: &[u8], secret: &[u8]) -> labby_agent_host::Result<Vec<u8>> {
        Ok(secret.to_vec())
    }

    fn open(
        &self,
        _: &[u8],
        sealed: &[u8],
    ) -> labby_agent_host::Result<labby_agent_host::SecretValue> {
        let secret = String::from_utf8_lossy(sealed);
        Ok(labby_agent_host::SecretValue::new(secret))
    }
}

/// What this reads of a host is what one really says of a session and of its
/// owner's accounts.
#[tokio::test]
async fn two_real_hosts_say_which_account_is_missing() {
    use labby_agent_host::accounts::Accounts;
    use labby_agent_host::host::{Host, default_agents};
    use labby_agent_host::map::AcpMapper;
    use labby_agent_host::provider::{AcpProviderRuntime, ProviderConfig};
    use labby_agent_host::store::SqliteSessionStore;
    use labby_agent_host::{
        ProviderKind, SecretValue, SessionId, SessionRecord, SessionStore as _,
    };

    let folder = tempfile::tempdir().unwrap();
    let alice = OwnerId::new("alice");
    let mut sides = Vec::new();
    for name in ["here", "there"] {
        let accounts = Accounts::memory(folder.path().join(name), Arc::new(Plain)).unwrap();
        let token = SecretValue::new("sk-ant-oat-made-up");
        let account = accounts.add_claude(&alice, name, token).await.unwrap();
        let store = SqliteSessionStore::memory().unwrap();
        if name == "here" {
            let now = jiff::Timestamp::now();
            let record = SessionRecord {
                id: SessionId::new("s"),
                owner: alice.clone(),
                provider: ProviderKind::Claude,
                account: Some(account.id.clone()),
                provider_session_id: Some("a".into()),
                working_directories: vec![folder.path().into()],
                title: Some("Mine".into()),
                created_at: now,
                updated_at: now,
                read_only: false,
            };
            store.put_session(&record).await.unwrap();
        }
        let (events, _) = mpsc::channel(1);
        let runtime = AcpProviderRuntime::new(ProviderConfig::default(), events.clone());
        let host = Host::with_agents(
            crate::config::AgentHostPreferences::default().limits(),
            default_agents(),
            store,
            Arc::new(runtime),
            Arc::new(accounts),
            AcpMapper::new(events),
        );
        let side = Side::open(name, host.connect(alice.clone()).into()).await;
        sides.push((side.unwrap(), account.id, host));
    }
    let [(mut here, own, _here), (mut there, other, _there)] = sides.try_into().ok().unwrap();
    let runs = here.runs("ahp-session:/s").await.unwrap();
    assert_eq!(runs.provider, "claude");
    assert_eq!(runs.account.as_deref(), Some(own.as_str()));
    let (wanted, progress) = (Wanted::default(), progress());
    let moved = carry("ahp-session:/s", wanted, &mut here, &mut there, &progress).await;
    let error = moved.unwrap_err();
    assert_eq!(error.kind(), "agent_host_move_account");
    let more = error.extra_fields();
    assert_eq!(more["account"], json!({"id": own, "label": "here"}));
    assert_eq!(more["choices"], json!([{"id": other, "label": "there"}]));
}
