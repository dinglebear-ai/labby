use std::path::Path;

use jiff::Timestamp;
use rusqlite::Connection;

use super::super::store::{open, open_to_read};
use super::super::{ActivityDimension, ActivityQuery, ActivityReport, Usage, lock};
use super::*;
use crate::SessionId;

const DAY: i64 = 24 * 60 * 60 * 1000;
const CHAT: &str = "ahp-chat:/c1";

struct Who {
    owner: OwnerId,
    account: AccountId,
}

impl Who {
    fn new(owner: &str) -> Self {
        Self {
            owner: OwnerId::new(owner),
            account: AccountId::new("work"),
        }
    }

    fn at<'a>(&'a self, session: &'a str) -> Spot<'a> {
        Spot {
            owner: &self.owner,
            provider: ProviderKind::Claude,
            account: Some(&self.account),
            session,
            agent_session: session,
        }
    }
}

fn start(turn: &str) -> Step<'_> {
    Step::Started {
        turn,
        subagent: false,
        model: Some("big"),
        again: false,
    }
}

fn end(turn: &str, how: TurnOutcome) -> Step<'_> {
    let why = (how == TurnOutcome::Failed).then_some(Reason::Limit);
    Step::Ended { turn, how, why }
}

fn tool(call: &str) -> Step<'_> {
    Step::ToolStarted {
        call,
        name: Some("Bash"),
    }
}

/// Take steps at the times given, and return the only turn they make.
fn one_turn(steps: &[(i64, Option<Step<'_>>, bool)]) -> TurnRow {
    let mut recorder = Recorder::default();
    let who = Who::new("ann");
    for (now, step, waits) in steps {
        recorder.step(&who.at("s1"), CHAT, *step, *waits, *now);
    }
    let mut turns = recorder.batch().turns;
    assert_eq!(turns.len(), 1);
    turns.remove(0)
}

fn query(owner: Option<&str>, by: ActivityDimension) -> ActivityQuery {
    let now = Timestamp::now().as_millisecond();
    ActivityQuery {
        owner: owner.map(OwnerId::new),
        since: Timestamp::from_millisecond(now - 6 * DAY).unwrap(),
        until: Timestamp::from_millisecond(now + DAY).unwrap(),
        by,
        only: Vec::new(),
        tool: None,
        time_zone: jiff::tz::TimeZone::UTC,
    }
}

async fn started(folder: &Path) -> Usage {
    Usage::start(folder, "here", None).await
}

// ── One turn ───────────────────────────────────────────────────────────

#[test]
fn waiting_for_a_person_is_told_apart_from_working_and_is_no_tools_time() {
    let row = one_turn(&[
        (0, Some(start("t1")), false),
        (10, Some(tool("a")), false),
        // It asks whether it may, for 100, and then runs for 7.
        (20, None, true),
        (120, Some(Step::ToolAllowed { call: "a" }), false),
        (
            127,
            Some(Step::ToolEnded {
                call: "a",
                ok: true,
            }),
            false,
        ),
        // Another one runs while the chat waits for something else.
        (130, Some(tool("b")), false),
        (135, None, true),
        (
            145,
            Some(Step::ToolEnded {
                call: "b",
                ok: false,
            }),
            true,
        ),
        (150, None, false),
        (200, Some(end("t1", TurnOutcome::Complete)), false),
    ]);
    assert_eq!((row.ran_ms, row.waited_ms, row.questions), (200, 115, 2));
    let bash = ToolUse {
        calls: 2,
        failed: 1,
        denied: 0,
        ms: 7 + 5,
    };
    assert_eq!(row.tools, BTreeMap::from([("Bash".to_owned(), bash)]));
    assert_eq!(
        (row.state, row.ended_ms),
        (TurnOutcome::Complete, Some(200))
    );
}

#[test]
fn a_tool_nobody_allowed_is_neither_a_failure_nor_time() {
    let row = one_turn(&[
        (0, Some(start("t1")), false),
        (1, Some(tool("a")), false),
        (2, None, true),
        (50, Some(Step::ToolDenied { call: "a" }), false),
        // Its agent then says that it failed.
        (
            51,
            Some(Step::ToolEnded {
                call: "a",
                ok: false,
            }),
            false,
        ),
    ]);
    let bash = ToolUse {
        calls: 1,
        denied: 1,
        ..ToolUse::default()
    };
    assert_eq!(row.tools["Bash"], bash);
}

#[test]
fn a_turn_that_goes_on_after_an_error_is_one_turn_and_leaves_out_the_pause() {
    let again = Step::Started {
        turn: "t1",
        subagent: false,
        model: None,
        again: true,
    };
    let row = one_turn(&[
        (0, Some(start("t1")), false),
        (10, Some(end("t1", TurnOutcome::Failed)), false),
        (5_000, Some(again), false),
        (5_020, Some(end("t1", TurnOutcome::Complete)), false),
    ]);
    assert_eq!((row.resumed, row.ran_ms), (1, 30));
    assert_eq!(row.state, TurnOutcome::Complete);
    // What went wrong stays on record.
    assert_eq!(row.reason, Some(Reason::Limit));
}

#[test]
fn a_cut_the_agent_refused_is_no_retry() {
    let row = one_turn(&[
        (0, Some(start("t1")), false),
        (10, Some(end("t1", TurnOutcome::Cancelled)), false),
        (11, Some(start("t1")), false),
    ]);
    assert_eq!((row.resumed, row.state), (0, TurnOutcome::Running));
}

#[test]
fn a_tool_is_named_only_when_that_says_nothing_private() {
    for (given, kept) in [
        (Some("Bash"), "Bash"),
        (Some("mcp__labby__codemode"), "mcp__labby__codemode"),
        (Some("rm -rf secret"), UNNAMED_TOOL),
        (Some("/home/ann/secret.sh"), UNNAMED_TOOL),
        (Some("C:\\secret"), UNNAMED_TOOL),
        (Some(""), UNNAMED_TOOL),
        (None, UNNAMED_TOOL),
    ] {
        assert_eq!(tool_name(given), kept);
    }
    assert_eq!(tool_name(Some(&"x".repeat(MAX_NAME + 1))), UNNAMED_TOOL);
}

#[test]
fn a_turn_keeps_a_bounded_number_of_tools() {
    let mut recorder = Recorder::default();
    let who = Who::new("ann");
    recorder.step(&who.at("s1"), CHAT, Some(start("t1")), false, 0);
    for at in 0..200 {
        let name = format!("tool-{at}");
        let step = Step::ToolStarted {
            call: &name,
            name: Some(&name),
        };
        recorder.step(&who.at("s1"), CHAT, Some(step), false, 1);
    }
    let tools = &recorder.batch().turns[0].tools;
    assert_eq!(tools.len(), MAX_TOOLS + 1);
    assert_eq!(
        tools[OTHER_TOOLS].calls,
        200 - i64::try_from(MAX_TOOLS).unwrap()
    );
}

#[test]
fn a_reason_comes_from_a_fixed_list() {
    for (kind, said, reason) in [
        ("error", "You've hit your limit · resets 3am", Reason::Limit),
        ("error", "API Error: 429 rate_limit_error", Reason::Limit),
        ("error", "Please run /login", Reason::SignIn),
        ("error", "401 Unauthorized", Reason::SignIn),
        ("error", "API Error: 529 Overloaded", Reason::ProviderDown),
        (
            "error",
            "stream disconnected before completion",
            Reason::Network,
        ),
        ("error", "Prompt is too long", Reason::ContextFull),
        ("error", "file 4290.txt is not there", Reason::Other),
        ("error", "request req-429-ab failed", Reason::Other),
        ("providerExited", "limit", Reason::AgentExited),
        ("hostStopped", "", Reason::LabbyStopped),
        ("heldElsewhere", "", Reason::InUseElsewhere),
        (
            "providerUnavailable",
            "no such file",
            Reason::AgentNotStarted,
        ),
        (
            "providerUnavailable",
            "12 agents are running, the limit; close",
            Reason::TooManyAgents,
        ),
    ] {
        assert_eq!(Reason::of(kind, said), reason, "{kind}: {said}");
    }
    for reason in Reason::ALL {
        assert_eq!(Reason::parse(reason.as_str()), Some(*reason));
        assert_eq!(serde_json::to_value(reason).unwrap(), reason.as_str());
    }
    for kind in EventKind::ALL {
        assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
    }
}

// ── Agents ─────────────────────────────────────────────────────────────

#[test]
fn an_agent_left_alone_counts_once_until_it_may_start_again() {
    let mut recorder = Recorder::default();
    let who = Who::new("ann");
    let alone = Event {
        amount: Some(1_000),
        reason: Some(Reason::AgentNotStarted),
        ..Event::new(EventKind::SetAside)
    };
    recorder.event(&who.at("s1"), alone, 0);
    recorder.event(&who.at("s2"), alone, 500);
    assert_eq!(recorder.batch().events.len(), 1);
    assert_eq!(recorder.left_alone(999).len(), 1);
    assert_eq!(recorder.left_alone(1_000).len(), 0);
    recorder.event(&who.at("s1"), alone, 1_500);
    assert_eq!(recorder.batch().events.len(), 2);
    recorder.event(&who.at("s1"), Event::new(EventKind::Started), 1_600);
    assert_eq!(recorder.left_alone(1_601).len(), 0);
}

#[test]
fn a_limit_that_is_said_again_and_again_counts_once() {
    let mut recorder = Recorder::default();
    let who = Who::new("ann");
    for now in [0, 10, 20, SAME_LIMIT_MS + 30] {
        recorder.event(&who.at("s1"), Event::new(EventKind::AtLimit), now);
    }
    assert_eq!(recorder.batch().events.len(), 2);
}

#[test]
fn records_are_dropped_only_past_the_bound_and_are_told_as_lost() {
    let mut recorder = Recorder::default();
    let who = Who::new("ann");
    for at in 0..MAX_ROWS + 3 {
        let turn = format!("t{at}");
        let now = i64::try_from(at).unwrap();
        recorder.step(&who.at("s1"), CHAT, Some(start(&turn)), false, now);
    }
    let batch = recorder.batch();
    assert_eq!(batch.turns.len(), MAX_ROWS);
    assert!(batch.turns.iter().all(|row| row.started_ms >= 3));
    assert_eq!(batch.events[0].kind, EventKind::Lost);
    assert_eq!(batch.events[0].amount, Some(3));
    recorder.saved(&batch);
    assert!(recorder.batch_is_empty());
    // Only the newest are kept, for one that goes on.
    assert!(recorder.rows.len() <= MAX_ENDED + 1);
}

// ── Kept ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_restart_marks_the_turn_it_cut_short_and_keeps_the_rest() {
    let folder = tempfile::tempdir().unwrap();
    let who = Who::new("ann");
    let usage = started(folder.path()).await;
    let at = who.at("s1");
    usage.step(&at, CHAT, Some(start("t1")), false);
    usage.step(&at, CHAT, Some(end("t1", TurnOutcome::Complete)), false);
    usage.step(&at, CHAT, Some(start("t2")), false);
    usage.flush().await;
    drop(usage);
    let usage = started(folder.path()).await;
    let report = usage.activity(query(None, ActivityDimension::Agent)).await;
    let report = report.unwrap();
    let totals = &report.totals;
    assert_eq!((totals.turns, totals.complete), (2, 1));
    assert_eq!((totals.interrupted, totals.running), (1, 0));
    // How long the cut one took is not known, so it has no length.
    let turns = usage.activity_of(None, &SessionId::new("s1")).await;
    let turns = turns.unwrap().turns;
    let cut = turns.iter().find(|turn| turn.outcome == "interrupted");
    assert_eq!(cut.unwrap().ran_ms, None);
}

#[tokio::test]
async fn what_cannot_be_saved_waits_and_is_saved_once() {
    let folder = tempfile::tempdir().unwrap();
    let database = folder.path().join("usage.sqlite3");
    std::fs::create_dir(&database).unwrap();
    let who = Who::new("ann");
    let usage = started(folder.path()).await;
    usage.step(&who.at("s1"), CHAT, Some(start("t1")), false);
    usage.event(&who.at("s1"), Event::new(EventKind::Started));
    usage.flush().await;
    assert_eq!(usage.recording().waiting, 2);
    let error = usage.activity(query(None, ActivityDimension::Agent)).await;
    assert_eq!(error.unwrap_err().kind(), "service_unavailable");
    drop(usage);
    std::fs::remove_dir(&database).unwrap();
    let usage = started(folder.path()).await;
    let report = usage.activity(query(None, ActivityDimension::Agent)).await;
    let report = report.unwrap();
    assert_eq!((report.totals.turns, report.agents.started), (1, 1));
}

/// The file of a Labby from before this has no such tables.
#[tokio::test]
async fn a_file_from_before_gets_the_tables_and_keeps_its_token_use() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("usage.sqlite3");
    let before = open(&path).unwrap();
    before
        .execute_batch(
            "DROP TABLE activity_turns; DROP TABLE activity_tools; DROP TABLE activity_events;
             INSERT INTO usage_lost VALUES ('x', 'ann', 1, 2);",
        )
        .unwrap();
    drop(before);
    let usage = started(folder.path()).await;
    let report = usage.activity(query(None, ActivityDimension::Agent)).await;
    assert_eq!(report.unwrap().totals.turns, 0);
    assert!(usage.recording().ok);
    let read = open_to_read(&path).unwrap();
    let lost = read.query_row("SELECT count(*) FROM usage_lost", [], |row| row.get(0));
    assert_eq!(lost, Ok(1));
}

fn count(connection: &Connection, table: &str) -> i64 {
    let query = format!("SELECT count(*) FROM {table}");
    connection.query_row(&query, [], |row| row.get(0)).unwrap()
}

#[test]
fn old_records_go_in_small_parts_and_new_ones_stay() {
    let folder = tempfile::tempdir().unwrap();
    let mut connection = open(&folder.path().join("usage.sqlite3")).unwrap();
    let mut recorder = Recorder::default();
    let who = Who::new("ann");
    for at in 0..1_500 {
        let turn = format!("t{at}");
        let now = if at < 1_200 { at } else { 5_000 };
        recorder.step(&who.at("s1"), CHAT, Some(start(&turn)), false, now);
        recorder.step(&who.at("s1"), CHAT, Some(tool("a")), false, now);
        let done = Some(end(&turn, TurnOutcome::Complete));
        recorder.step(&who.at("s1"), CHAT, done, false, now);
    }
    recorder.event(&who.at("s1"), Event::new(EventKind::Started), 1);
    let tx = connection.transaction().unwrap();
    store::save_in(&tx, &recorder.batch()).unwrap();
    tx.commit().unwrap();
    assert!(store::prune(&mut connection, 5_000).unwrap());
    assert_eq!(count(&connection, "activity_turns"), 500);
    assert!(!store::prune(&mut connection, 5_000).unwrap());
    for (table, left) in [
        ("activity_turns", 300),
        ("activity_tools", 300),
        ("activity_events", 0),
    ] {
        assert_eq!(count(&connection, table), left, "{table}");
    }
}

// ── Reports ────────────────────────────────────────────────────────────

/// Two people, one with a subagent, a failure and a stop.
async fn some(folder: &Path) -> Usage {
    let usage = started(folder).await;
    let (ann, bob) = (Who::new("ann"), Who::new("bob"));
    for (who, session, turn, how) in [
        (&ann, "s1", "t1", TurnOutcome::Complete),
        (&ann, "s1", "t2", TurnOutcome::Failed),
        (&ann, "s2", "t3", TurnOutcome::Cancelled),
        (&bob, "s3", "t4", TurnOutcome::Complete),
    ] {
        let at = who.at(session);
        usage.step(&at, session, Some(start(turn)), false);
        usage.step(&at, session, Some(tool("a")), false);
        let done = Step::ToolEnded {
            call: "a",
            ok: how != TurnOutcome::Failed,
        };
        usage.step(&at, session, Some(done), false);
        usage.step(&at, session, Some(end(turn, how)), false);
    }
    let sub = Step::Started {
        turn: "x1",
        subagent: true,
        model: None,
        again: false,
    };
    usage.step(&ann.at("s1"), "sub", Some(sub), false);
    let done = end("x1", TurnOutcome::Failed);
    usage.step(&ann.at("s1"), "sub", Some(done), false);
    usage.event(&ann.at("s1"), Event::new(EventKind::Exited));
    usage.event(&bob.at("s3"), Event::new(EventKind::Started));
    usage
}

#[tokio::test]
async fn a_report_counts_each_turn_once_and_subagents_apart() {
    let folder = tempfile::tempdir().unwrap();
    let usage = some(folder.path()).await;
    let report = usage.activity(query(None, ActivityDimension::Person)).await;
    let report = report.unwrap();
    let totals = &report.totals;
    assert_eq!((totals.turns, totals.subagent_turns), (4, 1));
    assert_eq!((totals.complete, totals.failed), (2, 1));
    assert_eq!((totals.cancelled, totals.subagent_failed), (1, 1));
    assert_eq!((totals.tools, totals.tools_failed), (4, 1));
    assert_eq!(report.sessions, 3);
    assert_eq!(report.lengths.buckets.values().sum::<u64>(), 2);
    let keys: Vec<_> = report.groups.iter().map(|one| one.key.as_deref()).collect();
    assert_eq!(keys, [Some("ann"), Some("bob")]);
    assert_eq!(report.reasons.len(), 1);
    assert_eq!(report.reasons[0].reason, "limit");
    assert_eq!((report.tools[0].calls, report.tools[0].failed), (4, 1));
    assert_eq!((report.agents.exited, report.agents.started), (1, 1));
    // A start is no problem.
    assert_eq!(report.problems.len(), 1);
    let over_time: u64 = report.series.iter().map(|one| one.activity.turns).sum();
    assert_eq!(over_time, 4);
    assert_eq!(report.series.len(), 8);
}

#[tokio::test]
async fn a_person_sees_only_their_own() {
    let folder = tempfile::tempdir().unwrap();
    let usage = some(folder.path()).await;
    let bobs = query(Some("bob"), ActivityDimension::Person);
    let report = usage.activity(bobs.clone()).await.unwrap();
    assert_eq!((report.totals.turns, report.sessions), (1, 1));
    assert_eq!(report.tools[0].calls, 1);
    assert_eq!((report.agents.exited, report.agents.started), (0, 1));
    let text = serde_json::to_string(&report).unwrap();
    assert!(!text.contains("ann"), "{text}");
    let sessions = usage.session_activity(bobs).await.unwrap();
    assert_eq!(sessions.keys().collect::<Vec<_>>(), ["s3"]);
    // Not even by its id.
    let (bob, s1) = (OwnerId::new("bob"), SessionId::new("s1"));
    let anns = usage.activity_of(Some(bob), &s1).await.unwrap();
    assert!(anns.turns.is_empty() && anns.events.is_empty());
}

#[tokio::test]
async fn a_report_can_be_narrowed() {
    let folder = tempfile::tempdir().unwrap();
    let usage = some(folder.path()).await;
    for (by, value, turns) in [
        (ActivityDimension::Session, Some("s1"), 2),
        (ActivityDimension::Outcome, Some("failed"), 1),
        (ActivityDimension::Reason, Some("limit"), 1),
        (ActivityDimension::Reason, None, 3),
        (ActivityDimension::Account, Some("work"), 4),
        (ActivityDimension::Account, Some("x' OR 1=1 --"), 0),
        (ActivityDimension::Model, Some("big"), 4),
        (ActivityDimension::Agent, Some("codex"), 0),
    ] {
        let mut query = query(None, ActivityDimension::Agent);
        query.only.push((by, value.map(str::to_owned)));
        let report = usage.activity(query).await.unwrap();
        assert_eq!(report.totals.turns, turns, "{by:?} {value:?}");
    }
    let mut with_tool = query(None, ActivityDimension::Agent);
    with_tool.tool = Some("Bash".into());
    let report = usage.activity(with_tool.clone()).await.unwrap();
    assert_eq!((report.totals.turns, report.totals.subagent_turns), (4, 0));
    with_tool.tool = Some("Read".into());
    let report = usage.activity(with_tool).await.unwrap();
    assert_eq!(report.totals.turns, 0);
}

#[tokio::test]
async fn a_sessions_turns_have_the_tokens_that_are_known_and_no_zero_for_others() {
    let folder = tempfile::tempdir().unwrap();
    let usage = some(folder.path()).await;
    let ann = Who::new("ann");
    let place = |turn| super::super::Place {
        owner: &ann.owner,
        provider: ProviderKind::Codex,
        account: Some(&ann.account),
        session: "s1",
        chat: "s1",
        subagent: false,
        turn: Some(turn),
        model: None,
    };
    let used = serde_json::json!({"totalTokens": 15, "inputTokens": 10, "outputTokens": 5});
    usage.started(&place("t1"));
    usage.call(&place("t1"), None, &used);
    // This one's agent never says what it used.
    usage.started(&place("t2"));
    let report = usage.activity_of(None, &SessionId::new("s1")).await;
    let report = report.unwrap();
    let mut tokens: Vec<_> = report.turns.iter().map(|one| one.tokens).collect();
    tokens.sort_unstable();
    assert_eq!(tokens, [None, None, Some(15)]);
    assert!(report.turns.iter().all(|one| one.cost_usd.is_none()));
    assert_eq!(report.events.len(), 1);
    assert_eq!((report.tokens, report.cost_usd), (Some(15), None));
    let none = usage.activity_of(None, &SessionId::new("s2")).await;
    assert_eq!(none.unwrap().tokens, None);
}

#[test]
fn a_length_is_right_to_about_a_twentieth() {
    let mut lengths = report::Lengths::default();
    assert_eq!(lengths_of(&mut lengths, &[]), (None, None));
    let (median, p95) = lengths_of(&mut lengths, &(1..=1_000).collect::<Vec<_>>());
    let near = |found: Option<u64>, right: u64| found.unwrap().abs_diff(right) * 20 <= right;
    assert!(near(median, 500), "{median:?}");
    assert!(near(p95, 950), "{p95:?}");
    let mut long = report::Lengths::default();
    let (median, _) = lengths_of(&mut long, &[u64::MAX, 0, 0]);
    assert_eq!(median, Some(0));
}

fn lengths_of(lengths: &mut report::Lengths, all: &[u64]) -> (Option<u64>, Option<u64>) {
    for ms in all {
        lengths.add(*ms);
    }
    lengths.finish();
    (lengths.median_ms, lengths.p95_ms)
}

#[tokio::test]
async fn reports_of_two_labbys_add_up() {
    let folder = tempfile::tempdir().unwrap();
    let usage = some(folder.path()).await;
    let query = query(None, ActivityDimension::Agent);
    let one = usage.activity(query).await.unwrap();
    // As it arrives from another Labby.
    let other = serde_json::to_string(&one).unwrap();
    let other: ActivityReport = serde_json::from_str(&other).unwrap();
    assert_eq!(one, other);
    let mut both = one.clone();
    both.merge(other);
    assert_eq!(both.totals.turns, 8);
    assert_eq!(both.sessions, 6);
    assert_eq!((both.groups.len(), both.groups[0].activity.turns), (1, 8));
    assert_eq!(both.lengths.median_ms, one.lengths.median_ms);
    assert_eq!(both.tools[0].calls, 8);
    assert_eq!(both.reasons[0].turns, 2);
    assert_eq!(both.agents.exited, 2);
    let over_time: u64 = both.series.iter().map(|one| one.activity.turns).sum();
    assert_eq!(over_time, 8);
}

#[tokio::test]
async fn a_bad_span_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let usage = started(folder.path()).await;
    let mut long = query(None, ActivityDimension::Agent);
    long.since = Timestamp::from_millisecond(0).unwrap();
    let error = usage.activity(long).await.unwrap_err();
    assert_eq!(error.kind(), "invalid_param");
}

#[tokio::test]
async fn nothing_private_is_stored() {
    let folder = tempfile::tempdir().unwrap();
    let usage = started(folder.path()).await;
    let who = Who::new("ann");
    usage.step(&who.at("s1"), CHAT, Some(start("t1")), false);
    let step = Step::ToolStarted {
        call: "private-call",
        name: Some("cat private.txt"),
    };
    usage.step(&who.at("s1"), CHAT, Some(step), false);
    let batch = lock(&usage.inner.recorder).activity.batch();
    let batch = serde_json::to_string(&batch).unwrap();
    assert!(!batch.contains("private"), "{batch}");
}

#[tokio::test]
async fn a_session_whose_only_turn_was_cut_short_has_no_known_length() {
    let folder = tempfile::tempdir().unwrap();
    let who = Who::new("ann");
    let usage = started(folder.path()).await;
    usage.step(&who.at("s1"), CHAT, Some(start("t1")), false);
    usage.flush().await;
    drop(usage);
    let usage = started(folder.path()).await;
    let sessions = usage
        .session_activity(query(None, ActivityDimension::Agent))
        .await
        .unwrap();
    let line = serde_json::to_value(&sessions["s1"].activity).unwrap();
    assert_eq!(line["interrupted"], 1);
    assert_eq!(
        (&line["ran_ms"], &line["ran_unknown"]),
        (&serde_json::Value::Null, &1.into())
    );
    // With one that ended, the sum is at least that one's.
    usage.step(&who.at("s1"), CHAT, Some(start("t2")), false);
    usage.step(
        &who.at("s1"),
        CHAT,
        Some(end("t2", TurnOutcome::Complete)),
        false,
    );
    let report = usage
        .activity(query(None, ActivityDimension::Agent))
        .await
        .unwrap();
    assert!(report.totals.ran_ms.is_some());
    assert_eq!(report.totals.ran_unknown, 1);
}

#[tokio::test]
async fn a_turn_that_goes_on_after_a_restart_counts_its_tokens_once() {
    let folder = tempfile::tempdir().unwrap();
    let ann = Who::new("ann");
    let place = super::super::Place {
        owner: &ann.owner,
        provider: ProviderKind::Codex,
        account: Some(&ann.account),
        session: "s1",
        chat: "s1",
        subagent: false,
        turn: Some("t1"),
        model: None,
    };
    let used = serde_json::json!({"totalTokens": 15, "inputTokens": 10, "outputTokens": 5});
    let usage = started(folder.path()).await;
    usage.step(&ann.at("s1"), CHAT, Some(start("t1")), false);
    usage.started(&place);
    usage.call(&place, None, &used);
    usage.step(
        &ann.at("s1"),
        CHAT,
        Some(end("t1", TurnOutcome::Failed)),
        false,
    );
    usage.flush().await;
    drop(usage);
    let usage = started(folder.path()).await;
    let again = Step::Started {
        turn: "t1",
        subagent: false,
        model: None,
        again: true,
    };
    usage.step(&ann.at("s1"), CHAT, Some(again), false);
    usage.step(
        &ann.at("s1"),
        CHAT,
        Some(end("t1", TurnOutcome::Complete)),
        false,
    );
    let report = usage
        .activity_of(None, &SessionId::new("s1"))
        .await
        .unwrap();
    let each: Vec<_> = report.turns.iter().map(|one| one.tokens).collect();
    assert_eq!(
        each.iter().flatten().sum::<u64>(),
        report.tokens.unwrap(),
        "{each:?}"
    );
}

#[tokio::test]
async fn the_tools_and_events_are_of_the_turns_that_are_counted() {
    let folder = tempfile::tempdir().unwrap();
    let usage = some(folder.path()).await;
    let mut only = query(None, ActivityDimension::Agent);
    only.tool = Some("Read".into());
    let report = usage.activity(only).await.unwrap();
    assert_eq!(report.totals.tools, 0);
    let calls: u64 = report.tools.iter().map(|one| one.calls).sum();
    assert_eq!((calls, report.agents.exited), (0, 0), "{:?}", report.tools);
    let mut only = query(None, ActivityDimension::Agent);
    only.only = vec![(ActivityDimension::Outcome, Some("cancelled".into()))];
    let report = usage.activity(only).await.unwrap();
    assert_eq!(report.tools.iter().map(|one| one.calls).sum::<u64>(), 1);
    assert_eq!(report.agents.exited, 0, "that was in another session");
    let mut only = query(None, ActivityDimension::Agent);
    only.only = vec![(ActivityDimension::Outcome, Some("failed".into()))];
    assert_eq!(usage.activity(only).await.unwrap().agents.exited, 1);
}

#[tokio::test]
async fn lost_records_are_told_whatever_is_chosen() {
    let folder = tempfile::tempdir().unwrap();
    let usage = some(folder.path()).await;
    usage.flush().await;
    let db = Connection::open(folder.path().join("usage.sqlite3")).unwrap();
    let now = Timestamp::now().as_millisecond();
    db.execute(
        "INSERT INTO activity_events VALUES (77, ?1, 'ann', NULL, NULL, NULL, 'lost', NULL, NULL, 5)",
        [now],
    )
    .unwrap();
    let mut said = Vec::new();
    for by in [
        ActivityDimension::Outcome,
        ActivityDimension::Agent,
        ActivityDimension::Account,
        ActivityDimension::Session,
    ] {
        let value = match by {
            ActivityDimension::Outcome => "complete",
            ActivityDimension::Agent => "claude",
            ActivityDimension::Account => "work",
            _ => "s1",
        };
        let mut only = query(Some("ann"), ActivityDimension::Agent);
        only.only = vec![(by, Some(value.into()))];
        let report = usage.activity(only).await.unwrap();
        assert!(report.totals.turns > 0, "{by:?}");
        said.push((by, report.lost));
    }
    let bobs = usage
        .activity(query(Some("bob"), ActivityDimension::Agent))
        .await
        .unwrap();
    assert_eq!(bobs.lost, 0);
    assert!(said.iter().all(|(_, lost)| *lost == 5), "{said:?}");
}

/// Whatever is chosen, Ann's answers are the same with Bob's records there as
/// without them.
#[tokio::test]
async fn nothing_of_another_person_changes_an_answer() {
    use ActivityDimension as By;
    let (both, alone) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let with = some(both.path()).await;
    let without = some(alone.path()).await;
    with.flush().await;
    without.flush().await;
    let now = Timestamp::now().as_millisecond() - 10_000;
    for (folder, others) in [(&both, true), (&alone, false)] {
        let db = Connection::open(folder.path().join("usage.sqlite3")).unwrap();
        // The same times in both.
        db.execute_batch(&format!(
            "UPDATE activity_turns SET started_ms = {now} + 10 * unicode(turn) + unicode(substr(turn, 2)), ran_ms = 5, tool_ms = 1;
             UPDATE activity_turns SET ended_ms = started_ms + 5;
             UPDATE activity_tools SET ms = 1; UPDATE activity_events SET at_ms = {now};",
        ))
        .unwrap();
        if others {
            // Bob's records name Ann's session, turn and account.
            db.execute_batch(
                "UPDATE activity_turns SET session = 's1', agent_session = 's1', turn = 't2' WHERE owner = 'bob';
                 UPDATE activity_events SET session = 's1' WHERE owner = 'bob';",
            )
            .unwrap();
        } else {
            db.execute_batch(
                "DELETE FROM activity_tools WHERE turn IN (SELECT id FROM activity_turns WHERE owner = 'bob');
                 DELETE FROM activity_turns WHERE owner = 'bob';
                 DELETE FROM activity_events WHERE owner = 'bob';",
            )
            .unwrap();
        }
    }
    let mut choices: Vec<(Option<(By, Option<String>)>, Option<String>)> = vec![(None, None)];
    for value in [
        "claude", "work", "big", "s1", "s2", "bob", "ann", "failed", "complete", "limit",
    ] {
        for by in By::ALL {
            choices.push((Some((by, Some(value.into()))), None));
            choices.push((Some((by, Some(value.into()))), Some("Bash".into())));
            choices.push((Some((by, None)), None));
        }
    }
    choices.push((None, Some("Bash".into())));
    let span = query(None, By::Agent);
    for (only, tool) in choices {
        for by in By::SPLITS {
            let mut asked = query(Some("ann"), by);
            asked.only = only.clone().into_iter().collect();
            asked.tool = tool.clone();
            (asked.since, asked.until) = (span.since, span.until);
            let ask = async |usage: &Usage| {
                let report = usage.activity(asked.clone()).await.unwrap();
                let sessions = usage.session_activity(asked.clone()).await.unwrap();
                let mut names: Vec<_> = sessions
                    .iter()
                    .map(|(id, one)| format!("{id} {one:?}"))
                    .collect();
                names.sort();
                let report = serde_json::to_value(report).unwrap();
                (report, names)
            };
            assert_eq!(ask(&with).await, ask(&without).await, "{only:?} {tool:?}");
        }
    }
    let ann = OwnerId::new("ann");
    for id in ["s1", "s2", "s3"] {
        let id = SessionId::new(id);
        let mine = with.activity_of(Some(ann.clone()), &id).await.unwrap();
        let alone = without.activity_of(Some(ann.clone()), &id).await.unwrap();
        assert_eq!(format!("{mine:?}"), format!("{alone:?}"));
    }
}
