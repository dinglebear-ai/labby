use serde_json::json;

use super::*;
use crate::ProviderKind;

const DAY: i64 = 24 * 60 * 60 * 1000;

fn folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// What `act` does in one turn's place.
struct Who {
    owner: OwnerId,
    provider: ProviderKind,
    account: Option<AccountId>,
    session: &'static str,
    chat: &'static str,
    subagent: bool,
}

impl Who {
    fn new(owner: &str, provider: ProviderKind) -> Self {
        Self {
            owner: OwnerId::new(owner),
            provider,
            account: Some(AccountId::new("work")),
            session: "s1",
            chat: "ahp-chat:/s1",
            subagent: false,
        }
    }

    fn at<'a>(&'a self, turn: Option<&'a str>) -> Place<'a> {
        Place {
            owner: &self.owner,
            provider: self.provider,
            account: self.account.as_ref(),
            session: self.session,
            chat: self.chat,
            subagent: self.subagent,
            turn,
            model: Some("set-model"),
        }
    }
}

fn call(input: u64, cached: u64, output: u64) -> Value {
    json!({"totalTokens": input + output, "inputTokens": input, "cachedReadTokens": cached,
        "outputTokens": output})
}

/// An answer as `claude-agent-acp` gives it.
fn claude(models: &[(&str, u64, u64, u64, u64)]) -> Value {
    let models: Vec<_> = models
        .iter()
        .map(|(model, input, read, write, output)| {
            json!({"model": model, "token_count": {
                "totalTokens": input + read + write + output, "inputTokens": input,
                "cachedInputTokens": read, "cachedWriteTokens": write, "outputTokens": output,
                "reasoningOutputTokens": 0}})
        })
        .collect();
    json!({"stopReason": "end_turn",
        "usage": {"totalTokens": 1, "inputTokens": 1, "outputTokens": 0},
        "_meta": {"quota": {"model_usage": models}}})
}

fn all(owner: Option<&str>, by: Dimension) -> Query {
    let now = Timestamp::now().as_millisecond();
    Query {
        owner: owner.map(OwnerId::new),
        since: Timestamp::from_millisecond(now - 6 * DAY).unwrap(),
        until: Timestamp::from_millisecond(now + DAY).unwrap(),
        by,
        only: Vec::new(),
        time_zone: jiff::tz::TimeZone::UTC,
        limit: 50,
    }
}

async fn started(folder: &Path) -> Usage {
    Usage::start(folder, "here", None).await
}

async fn totals(usage: &Usage) -> Use {
    let report = usage.report(all(None, Dimension::Person)).await.unwrap();
    report.totals
}

fn row(id: &str, owner: &str, started_ms: i64) -> UsageRow {
    UsageRow {
        machine: "there".into(),
        id: id.into(),
        rev: 1,
        owner: owner.into(),
        session: "s9".into(),
        chat: "ahp-chat:/s9".into(),
        turn: Some(id.into()),
        subagent: false,
        provider: "claude".into(),
        account: Some("work".into()),
        message: None,
        account_home: None,
        pool: None,
        started_ms,
        updated_ms: started_ms,
        state: TurnState::Ended,
        problem: None,
        cost_micros: Some(1_000_000),
        models: vec![ModelUse {
            model: Some("big".into()),
            counts: Counts {
                input: Some(10),
                output: Some(5),
                ..Counts::default()
            },
        }],
    }
}

// ── Reading what agents report ─────────────────────────────────────────

#[test]
fn cached_input_is_told_apart_whichever_way_an_agent_counts_it() {
    let read = |usage: Value| Counts::read(&usage).map(Counts::all);
    let wanted = Ok([Some(100), Some(900), None, Some(50)]);
    // In the input, as Codex counts, and beside it, as Claude does.
    assert_eq!(read(call(1000, 900, 50)), wanted);
    let beside = json!({"totalTokens": 1050, "inputTokens": 100, "cachedInputTokens": 900,
        "outputTokens": 50});
    assert_eq!(read(beside), wanted);
    let partial = json!({"totalTokens": 950, "cachedReadTokens": 900, "outputTokens": 50});
    assert_eq!(read(partial), Ok([None, Some(900), None, Some(50)]));
    // Reasoning is output, given in it or beside it.
    let inside =
        json!({"totalTokens": 30, "inputTokens": 10, "outputTokens": 20, "thoughtTokens": 5});
    assert_eq!(read(inside), Ok([Some(10), None, None, Some(20)]));
    let apart =
        json!({"totalTokens": 35, "inputTokens": 10, "outputTokens": 20, "thoughtTokens": 5});
    assert_eq!(read(apart), Ok([Some(10), None, None, Some(25)]));
}

#[test]
fn counts_that_make_no_sense_are_refused_and_not_guessed() {
    for usage in [
        json!({"totalTokens": 999, "inputTokens": 10, "outputTokens": 20}),
        json!({"totalTokens": 10, "inputTokens": -10, "outputTokens": 20}),
        json!({"inputTokens": 1.5}),
        json!({"inputTokens": "10"}),
        json!({"inputTokens": 1e30}),
        json!({"totalTokens": 30, "inputTokens": 10, "outputTokens": 20, "cachedReadTokens": 11}),
        json!({"totalTokens": 20, "outputTokens": 20, "cachedReadTokens": 10}),
        json!({"totalTokens": 5}),
        json!({}),
    ] {
        assert!(Counts::read(&usage).is_err(), "{usage}");
    }
    let absent = json!({"inputTokens": 3.0, "outputTokens": null});
    assert_eq!(
        Counts::read(&absent).unwrap().all(),
        [Some(3), None, None, None]
    );
}

#[test]
fn a_turn_keeps_a_bounded_number_of_models() {
    let mut models = Vec::new();
    for n in 0..100 {
        let counts = Counts {
            input: Some(1),
            ..Counts::default()
        };
        counts::add_model(&mut models, Some(&format!("m{n}")), counts);
    }
    assert_eq!(models.len(), counts::MAX_MODELS);
    let total: u64 = models.iter().filter_map(|model| model.counts.input).sum();
    assert_eq!(total, 100);
    assert_eq!(
        models.iter().filter(|model| model.model.is_none()).count(),
        1
    );
}

// ── Recording ──────────────────────────────────────────────────────────

#[tokio::test]
async fn calls_count_once_when_the_answer_adds_them_up_again() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Codex);
    let at = who.at(Some("t1"));
    usage.started(&at);
    usage.call(&at, None, &call(1000, 900, 50));
    usage.call(&at, None, &call(1100, 1000, 10));
    usage.answered(&at, &claude(&[("gpt", 200, 1900, 0, 60)]), false);
    usage.ended(&at, Ending::Complete);

    let report = usage.report(all(None, Dimension::Model)).await.unwrap();
    assert_eq!(report.totals.total_tokens, Some(2160));
    assert_eq!(report.totals.input_tokens, Some(200));
    assert_eq!(report.totals.cache_read_tokens, Some(1900));
    // The agent named no model, so it is the one the chat is set to.
    assert_eq!(report.groups[0].key.as_deref(), Some("set-model"));
    assert_eq!((report.totals.turns, report.totals.turns_unknown), (1, 0));
    // Codex says nothing of money.
    assert_eq!(report.totals.cost_usd, None);
    assert_eq!(report.totals.turns_without_cost, 1);
}

#[tokio::test]
async fn an_answer_is_split_by_model_and_counts_its_subagents() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Claude);
    let worker = Who {
        chat: "ahp-chat:/s1/worker",
        subagent: true,
        ..Who::new("ann", ProviderKind::Claude)
    };
    usage.started(&who.at(Some("t1")));
    usage.started(&worker.at(Some("w1")));
    usage.ended(&worker.at(Some("w1")), Ending::Complete);
    let answer = claude(&[("big", 5, 100, 20, 30), ("small", 1, 0, 0, 2)]);
    usage.answered(&who.at(Some("t1")), &answer, false);
    usage.ended(&who.at(Some("t1")), Ending::Complete);

    let report = usage.report(all(None, Dimension::Model)).await.unwrap();
    let models: Vec<_> = (report.groups.iter())
        .map(|group| (group.key.as_deref(), group.used.total_tokens))
        .collect();
    assert_eq!(models, [(Some("big"), Some(155)), (Some("small"), Some(3))]);
    // The subagent's turn is no gap: its use is in the turn that ran it.
    assert_eq!((report.totals.turns, report.totals.turns_unknown), (1, 0));
}

#[tokio::test]
async fn a_subagent_that_reports_for_itself_counts_for_its_chat() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Codex);
    let worker = Who {
        chat: "ahp-chat:/s1/worker",
        subagent: true,
        ..Who::new("ann", ProviderKind::Codex)
    };
    for (who, turn) in [(&who, "t1"), (&worker, "w1")] {
        usage.started(&who.at(Some(turn)));
        usage.call(&who.at(Some(turn)), None, &call(10, 0, 5));
        usage.ended(&who.at(Some(turn)), Ending::Complete);
    }
    let report = usage.report(all(None, Dimension::Chat)).await.unwrap();
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].key.as_deref(), Some("s1"));
    assert_eq!(report.groups[0].used.total_tokens, Some(30));
    assert_eq!(report.groups[0].used.turns, 2);
}

#[tokio::test]
async fn use_that_is_not_known_is_told_and_never_zero() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Claude);
    let nothing = json!({"stopReason": "cancelled", "usage": call(0, 0, 0)});
    // Stopped by a person: the agent answers after the turn is over.
    usage.started(&who.at(Some("stopped")));
    usage.ended(&who.at(Some("stopped")), Ending::Cancelled);
    usage.answered(&who.at(Some("stopped")), &nothing, true);
    // An answer with no counts, one with bad counts, and none at all.
    usage.started(&who.at(Some("silent")));
    usage.answered(
        &who.at(Some("silent")),
        &json!({"stopReason": "end_turn"}),
        false,
    );
    usage.ended(&who.at(Some("silent")), Ending::Complete);
    let bad = json!({"usage": {"totalTokens": 7, "inputTokens": 1, "outputTokens": 1}});
    usage.started(&who.at(Some("bad")));
    usage.answered(&who.at(Some("bad")), &bad, false);
    usage.ended(&who.at(Some("bad")), Ending::Complete);
    usage.started(&who.at(Some("crashed")));
    usage.ended(&who.at(Some("crashed")), Ending::Failed);
    // One that never ran, and one that runs.
    usage.started(&who.at(Some("refused")));
    usage.ended(&who.at(Some("refused")), Ending::NeverRan);
    usage.started(&who.at(Some("now")));

    let used = totals(&usage).await;
    assert_eq!(used.total_tokens, None);
    assert_eq!(
        (used.turns, used.turns_unknown, used.turns_running),
        (5, 4, 1)
    );

    // One that ran and called no model did use nothing.
    usage.answered(
        &who.at(Some("now")),
        &json!({"usage": call(0, 0, 0)}),
        false,
    );
    usage.ended(&who.at(Some("now")), Ending::Complete);
    let used = totals(&usage).await;
    assert_eq!((used.total_tokens, used.turns_unknown), (Some(0), 4));
}

#[tokio::test]
async fn a_late_report_still_counts_for_its_turn() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Codex);
    usage.started(&who.at(Some("t1")));
    usage.call(&who.at(Some("t1")), None, &call(10, 0, 5));
    usage.ended(&who.at(Some("t1")), Ending::Cancelled);
    usage.flush().await;
    // The stopped agent's last call, with no turn on screen.
    usage.call(&who.at(None), None, &call(20, 0, 5));
    let used = totals(&usage).await;
    assert_eq!((used.total_tokens, used.turns), (Some(40), 1));
}

#[tokio::test]
async fn use_with_no_turn_before_it_counts_but_is_no_turn() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Codex);
    usage.call(&who.at(None), None, &call(20, 0, 5));
    usage.call(&who.at(None), None, &call(20, 0, 5));
    let used = totals(&usage).await;
    assert_eq!((used.total_tokens, used.turns), (Some(50), 0));
}

#[tokio::test]
async fn a_turn_that_moves_to_another_account_counts_for_both() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let work = Who::new("ann", ProviderKind::Codex);
    let home = Who {
        account: Some(AccountId::new("home")),
        ..Who::new("ann", ProviderKind::Codex)
    };
    usage.started(&work.at(Some("t1")));
    usage.call(&work.at(Some("t1")), None, &call(10, 0, 5));
    usage.call(&home.at(Some("t1")), None, &call(100, 0, 5));
    usage.ended(&home.at(Some("t1")), Ending::Complete);
    let report = usage.report(all(None, Dimension::Account)).await.unwrap();
    let accounts: Vec<_> = (report.groups.iter())
        .map(|group| (group.key.as_deref().unwrap(), group.used.total_tokens))
        .collect();
    assert_eq!(accounts, [("home", Some(105)), ("work", Some(15))]);
    assert_eq!(report.totals.turns, 1);
    assert_eq!(report.totals.turns_unknown, 0);
}

#[tokio::test]
async fn a_steered_prompt_counts_once_in_the_turn_it_ends_in() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Claude);
    usage.started(&who.at(Some("t1")));
    usage.ended(&who.at(Some("t1")), Ending::Steered);
    usage.started(&who.at(Some("t2")));
    usage.answered(&who.at(Some("t2")), &claude(&[("big", 1, 2, 3, 4)]), false);
    usage.ended(&who.at(Some("t2")), Ending::Complete);
    let used = totals(&usage).await;
    assert_eq!((used.total_tokens, used.turns), (Some(10), 1));
    assert_eq!(used.turns_unknown, 0);
}

#[tokio::test]
async fn cost_is_what_a_chat_added_to_its_total() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Claude);
    let cost = |amount: f64| json!({"amount": amount, "currency": "USD"});
    let turn = |id: &'static str, amount: f64| {
        usage.started(&who.at(Some(id)));
        usage.cost(&who.at(Some(id)), &cost(amount));
        usage.answered(&who.at(Some(id)), &claude(&[("big", 1, 0, 0, 1)]), false);
        usage.ended(&who.at(Some(id)), Ending::Complete);
    };
    usage.fresh("s1");
    turn("t1", 0.5);
    turn("t2", 0.75);
    // Said again, and the zero of an agent that crashed.
    usage.cost(&who.at(Some("t2")), &cost(0.75));
    usage.cost(&who.at(Some("t2")), &cost(0.0));
    assert_eq!(totals(&usage).await.cost_usd, Some(0.75));
    // It starts over, as after `/clear`.
    turn("t3", 0.25);
    assert_eq!(totals(&usage).await.cost_usd, Some(1.0));

    // After a restart the total goes on from where it was.
    usage.flush().await;
    drop(usage);
    let usage = started(folder.path()).await;
    usage.started(&who.at(Some("t4")));
    usage.cost(&who.at(Some("t4")), &cost(0.35));
    assert_eq!(totals(&usage).await.cost_usd, Some(1.1));

    // A chat with a history Labby did not see: only what follows is known.
    let old = Who {
        session: "s2",
        chat: "ahp-chat:/s2",
        ..Who::new("ann", ProviderKind::Claude)
    };
    usage.started(&old.at(Some("o1")));
    usage.cost(&old.at(Some("o1")), &cost(40.0));
    usage.answered(&old.at(Some("o1")), &claude(&[("big", 1, 0, 0, 1)]), false);
    usage.ended(&old.at(Some("o1")), Ending::Complete);
    let used = totals(&usage).await;
    assert_eq!((used.cost_usd, used.turns_without_cost), (Some(1.1), 1));
    usage.started(&old.at(Some("o2")));
    usage.cost(&old.at(Some("o2")), &cost(41.0));
    assert_eq!(totals(&usage).await.cost_usd, Some(2.1));
}

// ── Saving ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_restart_keeps_totals_and_marks_the_turn_it_cut_short() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Codex);
    usage.started(&who.at(Some("t1")));
    usage.call(&who.at(Some("t1")), None, &call(10, 0, 5));
    usage.flush().await;
    drop(usage);

    let usage = started(folder.path()).await;
    let used = totals(&usage).await;
    assert_eq!((used.total_tokens, used.turns_partial), (Some(15), 1));
    // The same turn goes on in the resumed chat.
    usage.started(&who.at(Some("t1")));
    usage.call(&who.at(Some("t1")), None, &call(20, 0, 5));
    usage.ended(&who.at(Some("t1")), Ending::Complete);
    let used = totals(&usage).await;
    assert_eq!((used.total_tokens, used.turns), (Some(40), 1));
}

#[tokio::test(start_paused = true)]
async fn what_cannot_be_saved_waits_and_is_saved_once() {
    let folder = folder();
    let database = folder.path().join("usage.sqlite3");
    // Something else is in the way of the file.
    std::fs::create_dir(&database).unwrap();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Codex);
    usage.started(&who.at(Some("t1")));
    usage.call(&who.at(Some("t1")), None, &call(10, 0, 5));
    usage.flush().await;
    let state = usage.recording();
    assert_eq!((state.ok, state.waiting), (false, 1));
    let message = state.message.unwrap();
    assert!(message.contains("could not be saved"), "{message}");
    // A report says that it cannot be made, and not that nothing was used.
    let error = usage
        .report(all(None, Dimension::Person))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "service_unavailable");
    assert!(folder.path().join("usage-waiting.json").exists());

    // Labby stops without having saved it, and the next one can.
    drop(usage);
    std::fs::remove_dir(&database).unwrap();
    let usage = started(folder.path()).await;
    let used = totals(&usage).await;
    assert_eq!((used.total_tokens, used.turns), (Some(15), 1));
    assert!(usage.recording().ok);
    assert!(!folder.path().join("usage-waiting.json").exists());
}

#[tokio::test]
async fn it_goes_on_by_itself_once_saving_works_again() {
    let folder = folder();
    let database = folder.path().join("usage.sqlite3");
    std::fs::create_dir(&database).unwrap();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Codex);
    usage.started(&who.at(Some("t1")));
    usage.call(&who.at(Some("t1")), None, &call(10, 0, 5));
    std::fs::remove_dir(&database).unwrap();
    for _ in 0..100 {
        if usage.recording().ok {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(usage.recording().ok);
    // The turn runs in this Labby, so it was not cut short.
    let used = totals(&usage).await;
    assert_eq!((used.total_tokens, used.turns_partial), (Some(15), 0));
}

#[tokio::test]
async fn a_file_set_aside_that_was_already_saved_changes_nothing() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Codex);
    usage.started(&who.at(Some("t1")));
    usage.call(&who.at(Some("t1")), None, &call(10, 0, 5));
    let batch = lock(&usage.inner.recorder).batch();
    usage.call(&who.at(Some("t1")), None, &call(10, 0, 5));
    usage.ended(&who.at(Some("t1")), Ending::Complete);
    usage.flush().await;
    drop(usage);
    write_aside(&folder.path().join("usage-waiting.json"), &batch).unwrap();
    let usage = started(folder.path()).await;
    let used = totals(&usage).await;
    assert_eq!((used.total_tokens, used.turns_partial), (Some(30), 0));
}

#[tokio::test]
async fn a_damaged_file_says_what_to_do() {
    let folder = folder();
    std::fs::write(folder.path().join("usage.sqlite3"), vec![b'x'; 4096]).unwrap();
    std::fs::write(folder.path().join("usage-waiting.json"), b"{").unwrap();
    let usage = started(folder.path()).await;
    let message = usage.recording().message.unwrap();
    assert!(message.contains("damaged"), "{message}");
    assert!(message.contains("start Labby again"), "{message}");
    assert!(folder.path().join("usage-waiting.json.unreadable").exists());
}

#[test]
fn turns_are_dropped_only_past_the_bound_and_are_told_as_lost() {
    let mut recorder = Recorder::new("here".into());
    let who = Who::new("ann", ProviderKind::Codex);
    let turns = MAX_ROWS + 3;
    for n in 0..turns {
        let turn = format!("t{n}");
        let now = i64::try_from(n).unwrap() + 1;
        recorder.started(&who.at(Some(&turn)), now);
        recorder.call(&who.at(Some(&turn)), None, &call(1, 0, 1), now);
    }
    let batch = recorder.batch();
    assert_eq!(batch.rows.len(), MAX_ROWS);
    assert_eq!(batch.lost.iter().map(|lost| lost.turns).sum::<i64>(), 3);
    recorder.saved(&batch);
    assert!(recorder.batch_is_empty());
    assert!(recorder.live().len() < 1_100, "{}", recorder.live().len());
}

#[test]
fn the_pause_doubles_up_to_a_minute() {
    let pause = |failures| pause_after(failures, uuid::Uuid::from_u128(0)).as_millis();
    assert_eq!(
        [1, 2, 3, 7, 8, 4_000].map(pause),
        [800, 1_600, 3_200, 48_000, 48_000, 48_000]
    );
    let longest = pause_after(u32::MAX, uuid::Uuid::from_u128(u128::MAX));
    assert_eq!(longest, Duration::from_secs(72));
}

#[tokio::test]
async fn a_change_while_a_save_runs_still_waits() {
    let mut recorder = Recorder::new("here".into());
    let who = Who::new("ann", ProviderKind::Codex);
    recorder.started(&who.at(Some("t1")), 1);
    let batch = recorder.batch();
    recorder.call(&who.at(Some("t1")), None, &call(1, 0, 1), 2);
    recorder.saved(&batch);
    assert_eq!(recorder.batch().rows.len(), 1);
}

#[tokio::test]
async fn nothing_private_is_stored_or_set_aside() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let who = Who::new("ann", ProviderKind::Claude);
    let mut answer = claude(&[("big", 1, 2, 3, 4)]);
    answer["text"] = json!("a private reply");
    usage.started(&who.at(Some("t1")));
    usage.answered(&who.at(Some("t1")), &answer, false);
    let batch = serde_json::to_string(&lock(&usage.inner.recorder).batch()).unwrap();
    assert!(!batch.contains("private"), "{batch}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        usage.flush().await;
        usage.call(&who.at(Some("t1")), None, &call(1, 0, 1));
        usage.set_aside(&Batch::default()).await;
        for file in ["usage.sqlite3", "usage-waiting.json"] {
            let mode = std::fs::metadata(folder.path().join(file))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{file}");
        }
    }
}

// ── Reports ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_person_sees_only_their_own_use() {
    let folder = folder();
    let usage = started(folder.path()).await;
    for (owner, session, chat, input) in [
        ("ann", "s1", "ahp-chat:/s1", 10),
        ("bob", "s2", "ahp-chat:/s2", 1000),
    ] {
        let who = Who {
            session,
            chat,
            ..Who::new(owner, ProviderKind::Codex)
        };
        usage.started(&who.at(Some("t1")));
        usage.call(&who.at(Some("t1")), None, &call(input, 0, 0));
        usage.ended(&who.at(Some("t1")), Ending::Complete);
        if owner == "ann" {
            // One is saved, and the other still waits.
            usage.flush().await;
        }
    }
    let own = usage
        .report(all(Some("ann"), Dimension::Person))
        .await
        .unwrap();
    assert_eq!(own.totals.total_tokens, Some(10));
    assert_eq!(own.groups.len(), 1);
    let everyone = usage.report(all(None, Dimension::Person)).await.unwrap();
    assert_eq!(everyone.totals.total_tokens, Some(1010));
    assert_eq!(everyone.groups[0].key.as_deref(), Some("bob"));
    assert_eq!(everyone.groups[0].owner.as_deref(), Some("bob"));
    let mut narrowed = all(Some("ann"), Dimension::Chat);
    narrowed.only = vec![(Dimension::Person, Some("bob".into()))];
    assert_eq!(usage.report(narrowed).await.unwrap().totals.turns, 0);
}

#[tokio::test]
async fn a_report_can_be_narrowed_and_says_what_a_part_does_not_know() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let now = now_ms();
    let mut two = row("a", "ann", now);
    two.models.push(ModelUse {
        model: Some("small".into()),
        counts: Counts {
            input: Some(1),
            ..Counts::default()
        },
    });
    let mut pooled = row("b", "ann", now);
    pooled.pool = Some("p1".into());
    let owner = OwnerId::new("ann");
    let rows = vec![two, pooled];
    assert_eq!(
        usage
            .save_copies("there", &owner, &HashSet::new(), rows)
            .await
            .unwrap(),
        2
    );

    let report = usage.report(all(None, Dimension::Model)).await.unwrap();
    assert_eq!(report.totals.cost_usd, Some(2.0));
    // One turn's cost cannot be split between its two models.
    let big = &report.groups[0];
    assert_eq!((big.key.as_deref(), big.used.turns), (Some("big"), 2));
    assert_eq!(
        (big.used.cost_usd, big.used.turns_without_cost),
        (Some(1.0), 1)
    );

    let mut query = all(None, Dimension::Machine);
    query.only = vec![
        (Dimension::Pool, None),
        (Dimension::Model, Some("small".into())),
    ];
    let report = usage.report(query).await.unwrap();
    assert_eq!(report.totals.total_tokens, Some(1));
    assert_eq!(report.totals.cost_usd, None);
    assert_eq!(report.groups[0].key.as_deref(), Some("there"));
}

#[tokio::test]
async fn days_begin_at_midnight_where_the_person_is() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let time = |text: &str| text.parse::<Timestamp>().unwrap();
    // 11 PM and 1 AM in New York, on the days around the clock change.
    let rows = [
        "2026-11-01T03:00:00Z",
        "2026-11-01T05:00:00Z",
        "2026-11-02T04:59:00Z",
    ]
    .map(|at| row(at, "ann", time(at).as_millisecond()));
    let owner = OwnerId::new("ann");
    usage
        .save_copies("there", &owner, &HashSet::new(), rows.to_vec())
        .await
        .unwrap();
    let report = usage
        .report(Query {
            since: time("2026-10-31T04:00:00Z"),
            until: time("2026-11-03T05:00:00Z"),
            time_zone: jiff::tz::TimeZone::get("America/New_York").unwrap(),
            ..all(None, Dimension::Person)
        })
        .await
        .unwrap();
    let days: Vec<_> = (report.series.iter())
        .map(|day| (day.start.to_string(), day.used.turns))
        .collect();
    let wanted = [
        ("2026-10-31T04:00:00Z", 1),
        ("2026-11-01T04:00:00Z", 2),
        ("2026-11-02T05:00:00Z", 0),
    ];
    assert_eq!(days, wanted.map(|(start, turns)| (start.to_owned(), turns)));
    assert_eq!(report.recorded_from, Some(time("2026-11-01T03:00:00Z")));
}

#[tokio::test]
async fn a_report_lists_a_bounded_number_of_groups_and_refuses_a_bad_span() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let rows: Vec<_> = (0..5)
        .map(|n| UsageRow {
            session: format!("s{n}"),
            ..row(&format!("r{n}"), "ann", now_ms())
        })
        .collect();
    let owner = OwnerId::new("ann");
    usage
        .save_copies("there", &owner, &HashSet::new(), rows)
        .await
        .unwrap();
    let mut query = all(None, Dimension::Chat);
    query.limit = 2;
    let report = usage.report(query.clone()).await.unwrap();
    assert_eq!((report.groups.len(), report.more_groups), (2, 3));
    assert_eq!(report.totals.turns, 5);
    for until in [query.since, Timestamp::MAX] {
        let error = usage
            .report(Query {
                until,
                ..query.clone()
            })
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_param", "{error}");
    }
}

// ── Copies between linked Labbys ───────────────────────────────────────

#[tokio::test]
async fn a_machine_hands_over_its_own_rows_and_they_count_once() {
    let (here, lender) = (folder(), folder());
    let here = started(here.path()).await;
    let lender = Usage::start(lender.path(), "lender", None).await;
    let who = Who::new("ann", ProviderKind::Codex);
    let owner = OwnerId::new("ann");
    let nobody = HashSet::new();
    for turn in ["t1", "t2", "t3"] {
        here.started(&who.at(Some(turn)));
        here.call(&who.at(Some(turn)), None, &call(10, 0, 5));
        here.ended(&who.at(Some(turn)), Ending::Complete);
    }
    here.flush().await;
    here.save_copies("there", &owner, &nobody, vec![row("x", "ann", now_ms())])
        .await
        .unwrap();

    let first = here.rows_since(&owner, 0, 2).await.unwrap();
    assert_eq!(first.rows.len(), 2);
    let rest = here.rows_since(&owner, first.cursor, 500).await.unwrap();
    assert_eq!(rest.rows.len(), 1, "no row of another machine");
    for rows in [&first.rows, &first.rows, &rest.rows] {
        lender
            .save_copies("here", &owner, &nobody, rows.clone())
            .await
            .unwrap();
    }
    let used = totals(&lender).await;
    assert_eq!((used.total_tokens, used.turns), (Some(45), 3));
    // A row that changes goes over again, and an older one changes nothing.
    here.call(&who.at(Some("t3")), None, &call(10, 0, 5));
    here.flush().await;
    let more = here.rows_since(&owner, rest.cursor, 500).await.unwrap();
    assert_eq!(more.rows.len(), 1);
    assert_eq!(
        lender
            .save_copies("here", &owner, &nobody, more.rows)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        lender
            .save_copies("here", &owner, &nobody, rest.rows)
            .await
            .unwrap(),
        0
    );
    assert_eq!(totals(&lender).await.total_tokens, Some(60));
    let bobs = here.rows_since(&OwnerId::new("bob"), 0, 500).await;
    assert_eq!(bobs.unwrap().rows, []);
}

#[tokio::test]
async fn copies_that_claim_too_much_are_refused_as_a_whole() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let owner = OwnerId::new("ann");
    let lent = HashSet::from([AccountId::new("lent")]);
    let good = row("good", "ann", now_ms());
    let with = |change: fn(&mut UsageRow)| {
        let mut bad = row("bad", "ann", now_ms());
        change(&mut bad);
        bad
    };
    let bad = [
        with(|row| row.machine = "here".into()),
        with(|row| row.owner = "bob".into()),
        with(|row| row.account_home = Some("here".into())),
        with(|row| row.updated_ms = row.started_ms - 1),
        with(|row| row.rev = i64::MAX),
        with(|row| row.cost_micros = Some(-1)),
        with(|row| row.models[0].counts.input = Some(u64::MAX)),
        with(|row| row.models.push(row.models[0].clone())),
        with(|row| row.session = "x".repeat(10_000)),
    ];
    for bad in bad {
        let rows = vec![good.clone(), bad];
        let error = usage
            .save_copies("there", &owner, &lent, rows)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_param", "{error}");
    }
    assert_eq!(totals(&usage).await.turns, 0);
    let mut borrowed = good.clone();
    borrowed.account = Some("lent".into());
    borrowed.account_home = Some("here".into());
    assert_eq!(
        usage
            .save_copies("there", &owner, &lent, vec![borrowed])
            .await
            .unwrap(),
        1
    );
    // Another person cannot take a row over by its id.
    let theirs = UsageRow {
        owner: "bob".into(),
        rev: 9,
        ..good
    };
    let bob = OwnerId::new("bob");
    assert_eq!(
        usage
            .save_copies("there", &bob, &lent, vec![theirs])
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn what_was_copied_is_known_after_a_restart_for_each_labby_and_person() {
    let folder = folder();
    let owner = OwnerId::new("ann");
    let nobody = HashSet::new();
    let writer = Usage::start(folder.path(), "writer", None).await;
    let rows = ["a", "b", "c"].map(|id| UsageRow {
        machine: "here".into(),
        ..row(id, "ann", now_ms())
    });
    let saved = writer.save_copies("here", &owner, &nobody, rows.to_vec());
    assert_eq!(saved.await.unwrap(), 3);
    drop(writer);
    let usage = started(folder.path()).await;
    let first = usage.not_copied("home", &owner, 2).await.unwrap();
    assert_eq!(first.rows.len(), 2);
    // It did not arrive, so it is still to be sent.
    let again = usage.not_copied("home", &owner, 2).await.unwrap();
    assert_eq!(again, first);
    usage.copied("home", &owner, first.cursor).await.unwrap();
    drop(usage);
    let usage = started(folder.path()).await;
    let rest = usage.not_copied("home", &owner, 2).await.unwrap();
    assert_eq!(rest.rows.len(), 1);
    usage.copied("home", &owner, rest.cursor).await.unwrap();
    let none = usage.not_copied("home", &owner, 2).await.unwrap();
    assert_eq!(none.rows, []);
    let other = usage.not_copied("other", &owner, 9).await.unwrap();
    assert_eq!(other.rows.len(), 3);
}

/// A caller that gives up, as a chat that opens does after half a second, must
/// not take the open store with it.
#[tokio::test]
async fn a_read_that_is_given_up_leaves_the_store_open() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let owner = OwnerId::new("alice");
    // A read that is not done before it is let go.
    let (let_go, held) = std::sync::mpsc::channel::<()>();
    {
        let read = usage.with_store(move |_| {
            held.recv().ok();
            Ok(())
        });
        // As a time limit does: started, and dropped before it is done.
        tokio::select! {
            biased;
            _ = read => panic!("it was done at once"),
            () = std::future::ready(()) => {}
        }
    }
    drop(let_go);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let now = Timestamp::now().as_millisecond();
    let saved = usage
        .save_copies(
            "there",
            &owner,
            &HashSet::new(),
            vec![row("t", "alice", now)],
        )
        .await;
    assert_eq!(saved.map_err(|error| error.to_string()), Ok(1));
}

/// The clock ran ahead, was put right, and Labby started again.
#[test]
fn a_clock_set_back_counts_no_cost_twice() {
    let folder = folder();
    let mut store = store::open(&folder.path().join("usage.sqlite3")).unwrap();
    let who = Who::new("alice", ProviderKind::Claude);
    let usd = |amount: f64| json!({"amount": amount, "currency": "USD"});
    let now = Timestamp::now().as_millisecond();
    let mut before = Recorder::new("here".into());
    let mut spent = 0;
    before.fresh("s1", now + DAY);
    before.started(&who.at(Some("t1")), now + DAY);
    before.cost(&who.at(Some("t1")), &usd(1.0), now + DAY);
    let batch = before.batch();
    store::save(&mut store, &batch).unwrap();
    before.saved(&batch);
    // Put right.
    before.started(&who.at(Some("t2")), now);
    before.cost(&who.at(Some("t2")), &usd(3.0), now);
    let batch = before.batch();
    store::save(&mut store, &batch).unwrap();
    before.saved(&batch);
    let costs = store::begin(&mut store, "here", &Batch::default(), &HashSet::new()).unwrap();
    let mut after = Recorder::new("here".into());
    after.load_costs(costs);
    after.started(&who.at(Some("t3")), now + 1);
    after.cost(&who.at(Some("t3")), &usd(4.0), now + 1);
    store::save(&mut store, &after.batch()).unwrap();
    store::read(&store, None, 0, i64::MAX, |row| {
        spent += row.cost_micros.unwrap_or(0)
    })
    .unwrap();
    assert_eq!(spent, 4_000_000, "the chat cost $4 in all");
}

/// Real turns, one of them written while its machine's clock was years ahead.
#[tokio::test]
async fn a_copy_from_the_future_counts_as_used_now() {
    let folder = folder();
    let usage = started(folder.path()).await;
    let owner = OwnerId::new("ann");
    let now = now_ms();
    let rows = vec![row("a", "ann", now), row("b", "ann", now + 400 * DAY)];
    let nobody = HashSet::new();
    let saved = usage.save_copies("there", &owner, &nobody, rows).await;
    assert_eq!(saved.unwrap(), 2);
    assert_eq!(totals(&usage).await.turns, 2);
}

/// Claude's total goes on from what it saved when it stopped, or from zero.
#[test]
fn a_new_claude_counts_a_turn_in_full_whatever_it_counts_from() {
    let who = Who::new("alice", ProviderKind::Claude);
    let usd = |amount: f64| json!({"amount": amount, "currency": "USD"});
    // $3 a million tokens. `new` is true when Claude started before it.
    let run = |turns: &[(bool, u64, f64)]| {
        let mut recorder = Recorder::new("here".into());
        recorder.fresh("s1", 1);
        for (n, (new, thousands, total)) in turns.iter().enumerate() {
            let turn = n.to_string();
            let at = who.at(Some(&turn));
            if *new {
                recorder.restarted("s1");
            }
            recorder.started(&at, 1);
            recorder.cost(&at, &usd(*total), 1);
            let used = claude(&[("big", thousands * 1000, 0, 0, 0)]);
            recorder.answered(&at, &used, false, 1);
            recorder.ended(&at, Ending::Complete, 1);
        }
        let mut rows = recorder.batch().rows;
        rows.sort_by_key(|row| row.turn.clone());
        let costs = rows.iter().map(|row| row.cost_micros);
        costs.collect::<Vec<_>>()
    };
    let cents = |cents: i64| Some(cents * 10_000);
    let first = (true, 100, 0.3);
    // It stopped by itself, and goes on.
    let costs = run(&[first, (true, 50, 0.45), (false, 100, 0.75)]);
    assert_eq!(costs, [cents(30), cents(15), cents(30)]);
    // It was killed: from zero, below the last total, the same, and above it.
    for (thousands, total) in [(50, 0.15), (100, 0.3), (120, 0.36)] {
        let costs = run(&[first, (true, thousands, total), (false, 100, total + 0.3)]);
        assert_eq!(costs[1], cents(i64::try_from(thousands).unwrap() * 3 / 10));
        assert_eq!(costs[2], cents(30));
    }
    // Killed after it went on from 3.00, so it goes on from there again.
    let costs = run(&[(true, 1000, 3.0), (true, 100, 3.3), (true, 110, 3.33)]);
    assert_eq!(costs, [cents(300), cents(30), cents(33)]);
    // It fits nothing: not known, and the next turn is.
    let costs = run(&[first, (true, 1, 9.0), (false, 100, 9.3)]);
    assert_eq!(costs, [cents(30), None, cents(30)]);
}

/// A turn: whether Claude started before it, its tokens by model, and the
/// chat's totals it reports.
type Turn<'a> = (bool, &'a [(&'a str, u64, u64, u64, u64)], &'a [f64]);

/// What each turn is said to cost, in cents.
fn cents(recorder: &mut Recorder, turns: &[Turn<'_>]) -> Vec<Option<i64>> {
    let who = Who::new("alice", ProviderKind::Claude);
    let first = recorder.live().len();
    for (n, (new, models, totals)) in turns.iter().enumerate() {
        let turn = (first + n).to_string();
        let at = who.at(Some(&turn));
        if *new {
            recorder.restarted("s1");
        }
        recorder.started(&at, 1);
        for total in *totals {
            let total = json!({"amount": total, "currency": "USD"});
            recorder.cost(&at, &total, 1);
        }
        recorder.answered(&at, &claude(models), false, 1);
        recorder.ended(&at, Ending::Complete, 1);
    }
    let mut rows = recorder.batch().rows;
    rows.sort_by_key(|row| row.turn.clone());
    let costs = rows.iter().map(|row| row.cost_micros);
    costs.map(|cost| cost.map(|cost| cost / 10_000)).collect()
}

fn fresh() -> Recorder {
    let mut recorder = Recorder::new("here".into());
    recorder.fresh("s1", 1);
    recorder
}

#[test]
fn a_new_claude_is_priced_by_each_model_it_used() {
    let big = ("big", 100_000, 0, 0, 0);
    let small = ("small", 1_000_000, 0, 0, 0);
    let more = ("small", 4_000_000, 0, 0, 0);
    let turns: [Turn<'_>; 3] = [
        (true, &[big], &[0.5]),
        (false, &[more], &[4.5]),
        (true, &[big, small], &[6.0]),
    ];
    assert_eq!(
        cents(&mut fresh(), &turns),
        [Some(50), Some(400), Some(150)]
    );
}

/// Claude was killed and starts from zero, or goes on: both could be.
#[test]
fn the_cost_of_a_model_with_no_known_price_is_unknown_after_a_restart() {
    let one = [("big", 100_000, 0, 0, 0)];
    let other = [("other", 200_000, 0, 0, 0)];
    let turns: [Turn<'_>; 3] = [
        (true, &one, &[0.3]),
        (true, &other, &[0.6]),
        (false, &other, &[1.2]),
    ];
    assert_eq!(cents(&mut fresh(), &turns), [Some(30), None, Some(60)]);
}

/// $4 a million input, twice that to write the cache for an hour, a twentieth
/// to read it, and $20 a million output.
#[test]
fn a_cost_that_two_totals_fit_is_unknown() {
    let first = [("big", 0, 0, 30_000, 0)]; // $0.24
    let second = [("big", 0, 1_000_000, 0, 2_000)]; // $0.20 + $0.04
    let turns: [Turn<'_>; 2] = [(true, &first, &[0.24]), (true, &second, &[0.48])];
    assert_eq!(cents(&mut fresh(), &turns), [Some(24), None]);
    // In a longer chat only one fits.
    let turns: [Turn<'_>; 3] = [
        (true, &first, &[0.24]),
        (false, &[("big", 0, 0, 1_250_000, 0)], &[10.24]),
        (true, &second, &[10.48]),
    ];
    let costs = cents(&mut fresh(), &turns);
    assert_eq!(costs, [Some(24), Some(1000), Some(24)]);
}

/// Nothing says which turns ran in fast mode, at twice the price.
#[test]
fn a_cost_that_fast_mode_could_explain_is_unknown() {
    // $0.40 in fast mode. Then Claude goes on, and $0.40 at standard speed.
    let first = [("big", 0, 0, 0, 10_000)];
    let second = [("big", 0, 0, 0, 20_000)];
    let turns: [Turn<'_>; 2] = [(true, &first, &[0.4]), (true, &second, &[0.8])];
    assert_eq!(cents(&mut fresh(), &turns), [Some(40), None]);
    // $0.40 at standard speed. Then Claude is killed, and $0.80 in fast mode.
    let turns: [Turn<'_>; 2] = [(true, &second, &[0.4]), (true, &second, &[0.8])];
    assert_eq!(cents(&mut fresh(), &turns), [Some(40), None]);
}

/// Claude goes on, and says its old total once before the turn cost anything.
#[test]
fn an_old_total_said_again_first_stays_a_start() {
    let one = [("big", 100_000, 0, 0, 0)];
    let turns: [Turn<'_>; 3] = [
        (true, &one, &[0.3]),
        (false, &[("big", 1_000_000, 0, 0, 0)], &[3.3]),
        (true, &one, &[3.3, 3.6]),
    ];
    let costs = cents(&mut fresh(), &turns);
    assert_eq!(costs, [Some(30), Some(300), Some(30)]);
    let new = [("other", 100_000, 0, 0, 0)];
    let turns: [Turn<'_>; 2] = [(true, &one, &[0.3]), (true, &new, &[0.3, 0.6])];
    assert_eq!(cents(&mut fresh(), &turns), [Some(30), None]);
}

/// The first turn after a start leaves out what its subagents used.
#[test]
fn a_new_claude_with_a_subagent_can_have_cost_more_than_its_tokens() {
    let one = [("big", 100_000, 0, 0, 0)];
    let mut recorder = fresh();
    cents(
        &mut recorder,
        &[(true, &one, &[0.3]), (false, &one, &[0.6])],
    );
    recorder.restarted("s1");
    let worker = Who {
        chat: "ahp-chat:/worker",
        subagent: true,
        ..Who::new("alice", ProviderKind::Claude)
    };
    recorder.started(&worker.at(Some("w")), 1);
    // $0.30 of its own and $0.80 of the subagent, from $0.60 or from zero.
    let costs = cents(&mut recorder, &[(false, &one, &[1.7])]);
    assert_eq!(costs, [Some(30), Some(30), None]);
}

/// What Claude can have started from outlasts Labby.
#[test]
fn a_restart_of_labby_does_not_forget_where_a_killed_claude_started() {
    let folder = folder();
    let mut store = store::open(&folder.path().join("usage.sqlite3")).unwrap();
    let one = [("big", 100_000, 0, 0, 0)];
    let mut before = fresh();
    // The second goes on from $3.60 and is killed later.
    let turns: [Turn<'_>; 3] = [
        (true, &[("big", 1_000_000, 0, 0, 0)], &[3.0]),
        (false, &[("big", 200_000, 0, 0, 0)], &[3.6]),
        (true, &one, &[3.9]),
    ];
    assert_eq!(cents(&mut before, &turns), [Some(300), Some(60), Some(30)]);
    store::save(&mut store, &before.batch()).unwrap();
    let costs = store::begin(&mut store, "here", &Batch::default(), &HashSet::new()).unwrap();
    let mut after = Recorder::new("here".into());
    after.load_costs(costs);
    after.load_prices(&store::priced(&store).unwrap());
    // From $3.60 again, not from $3.90.
    let turns: [Turn<'_>; 1] = [(true, &[("big", 110_000, 0, 0, 0)], &[3.93])];
    assert_eq!(cents(&mut after, &turns), [Some(33)]);
}

/// Keeps a login as it is.
struct Open;

impl crate::accounts::SecretSealer for Open {
    fn seal(&self, _: &[u8], secret: &[u8]) -> Result<Vec<u8>> {
        Ok(secret.to_vec())
    }

    fn open(&self, _: &[u8], sealed: &[u8]) -> Result<crate::SecretValue> {
        let secret = String::from_utf8_lossy(sealed).into_owned();
        Ok(crate::SecretValue::new(secret))
    }
}

/// The turn does not change again, and it is saved already.
#[tokio::test]
async fn a_pool_that_could_not_be_looked_up_is_looked_up_again() {
    let folder = folder();
    let file = folder.path().join("accounts.sqlite3");
    let accounts = Accounts::open(&file, folder.path().join("codex"), Arc::new(Open)).unwrap();
    let mut who = Who::new("alice", ProviderKind::Claude);
    let token = crate::SecretValue::new("made-up-login".to_owned());
    let account = accounts.add_claude(&who.owner, "work", token).await;
    let account = account.unwrap().id;
    let pool = accounts.create_pool(&who.owner, "all", vec![account.clone()]);
    let pool = pool.await.unwrap().id;
    who.account = Some(account);
    let break_it = |sql: &str| {
        let other = Connection::open(&file).unwrap();
        other.execute_batch(sql).unwrap();
    };
    break_it("ALTER TABLE pools RENAME TO away");
    let usage = Usage::start(folder.path(), "here", Some(Arc::new(accounts))).await;
    usage.started(&who.at(Some("t1")));
    usage.answered(&who.at(Some("t1")), &claude(&[("big", 1, 0, 0, 1)]), false);
    usage.ended(&who.at(Some("t1")), Ending::Complete);
    usage.flush().await;
    assert!(lock(&usage.inner.recorder).batch_is_empty(), "it is saved");
    break_it("ALTER TABLE away RENAME TO pools");
    for _ in 0..400 {
        let saved = usage.rows_since(&who.owner, 0, 9).await.unwrap().rows;
        if saved[0].pool.as_deref() == Some(pool.as_str()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    unreachable!("it was not looked up again");
}
