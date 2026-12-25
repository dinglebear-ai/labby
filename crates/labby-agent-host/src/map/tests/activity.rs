//! What the record of activity hears of a chat's turns, and what the host says
//! its sessions do now.

use super::*;
use crate::host::SessionPhase;
use crate::usage::{ActivityDimension, ActivityQuery, ActivityReport, SessionReport, Usage};

struct Recorded {
    f: Fixture,
    usage: Usage,
    _folder: tempfile::TempDir,
}

impl Recorded {
    async fn new() -> Self {
        let f = Fixture::new().await;
        let folder = tempfile::tempdir().unwrap();
        let usage = Usage::start(folder.path(), "here", None).await;
        f.host.set_usage(usage.clone());
        Self {
            f,
            usage,
            _folder: folder,
        }
    }

    async fn report(&self) -> ActivityReport {
        let now = jiff::Timestamp::now().as_second();
        let query = ActivityQuery {
            owner: None,
            since: jiff::Timestamp::from_second(now - 3_600).unwrap(),
            until: jiff::Timestamp::from_second(now + 3_600).unwrap(),
            by: ActivityDimension::Account,
            only: Vec::new(),
            tool: None,
            time_zone: jiff::tz::TimeZone::UTC,
        };
        self.usage.activity(query).await.unwrap()
    }

    async fn session(&self) -> SessionReport {
        let id = SessionId::new("s1");
        self.usage.activity_of(None, &id).await.unwrap()
    }
}

fn ask() -> Value {
    json!({
        "sessionId": "acp-s1",
        "toolCall": {"toolCallId": "call-1", "title": "rm private.txt", "kind": "execute",
            "rawInput": {"command": "rm private.txt"},
            "_meta": {"claudeCode": {"toolName": "Bash"}}},
        "options": [
            {"optionId": "yes", "name": "Yes", "kind": "allow_once"},
            {"optionId": "no", "name": "No", "kind": "reject_once"},
        ],
    })
}

#[tokio::test]
async fn a_turn_that_asks_and_runs_a_tool_is_recorded_and_shown() {
    let mut r = Recorded::new().await;
    r.f.adapter.hold_prompts();
    r.f.start_turn("t1").await;
    let owner = OwnerId::new("alice");
    let live = r.f.host.dispatcher().live(Some(&owner));
    assert_eq!(live.sessions.len(), 1);
    assert_eq!(live.sessions[0].phase, SessionPhase::Working);
    assert_eq!((live.agents_running, live.sessions[0].subagents), (1, 0));

    r.f.ask(7, "session/request_permission", ask()).await;
    let live = r.f.host.dispatcher().live(Some(&owner)).sessions.remove(0);
    assert_eq!(live.phase, SessionPhase::Waiting);
    assert!(live.waiting_since.is_some());
    assert_eq!(live.tool.as_deref(), Some("Bash"));
    // Nobody else sees it, but for one who may see everyone's.
    let bob = OwnerId::new("bob");
    assert_eq!(r.f.host.dispatcher().live(Some(&bob)).sessions, []);
    assert_eq!(r.f.host.dispatcher().live(None).sessions.len(), 1);

    r.f.dispatch(json!({"type": "chat/toolCallConfirmed", "turnId": "t1",
        "toolCallId": "call-1", "approved": true, "selectedOptionId": "yes"}))
        .await;
    r.f.eventually(|f| !f.adapter.calls("respond").is_empty())
        .await;
    r.f.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1",
        "status": "failed"}),
    )
    .await;
    r.f.adapter.release_prompt();
    r.f.feed_answer(PROMPT_RESULT_METHOD).await;

    let report = r.report().await;
    let totals = &report.totals;
    assert_eq!((totals.turns, totals.complete), (1, 1));
    assert_eq!((totals.tools, totals.tools_failed), (1, 1));
    assert_eq!(totals.questions, 1);
    assert_eq!(report.tools[0].tool, "Bash");
    assert_eq!(report.groups[0].key.as_deref(), Some("default"));
    let text = serde_json::to_string(&report).unwrap();
    assert!(!text.contains("private"), "{text}");
    let live = r.f.host.dispatcher().live(None).sessions.remove(0);
    assert_eq!((live.phase, live.tool), (SessionPhase::Idle, None));
}

#[tokio::test]
async fn an_agent_that_exits_fails_its_turn_and_starts_again_for_the_next() {
    let mut r = Recorded::new().await;
    r.f.pump();
    r.f.adapter.hold_prompts();
    r.f.start_turn("t1").await;
    let exited = ProviderEvent::Exited {
        session_id: r.f.session.clone(),
        reason: "crashed with private words".into(),
    };
    r.f.mapper.events.send(exited).await.unwrap();
    r.f.eventually(|f| f.chat_state().active_turn.is_none())
        .await;
    let report = r.report().await;
    assert_eq!(report.totals.failed, 1);
    assert_eq!(report.reasons[0].reason, "agent_exited");
    assert_eq!(report.agents.exited, 1);

    r.f.send_turn("t2").await;
    r.f.eventually(|f| f.adapter.calls("start").len() == 2)
        .await;
    r.f.eventually(|f| f.chat_state().active_turn.is_some())
        .await;
    let report = r.session().await;
    let kinds: Vec<_> = report.events.iter().map(|one| one.kind.as_str()).collect();
    assert_eq!(kinds, ["started_again", "exited"]);
    let text = serde_json::to_string(&report).unwrap();
    assert!(!text.contains("private"), "{text}");
}

#[tokio::test]
async fn an_agent_that_does_not_start_says_why_in_one_word() {
    let mut r = Recorded::new().await;
    r.f.pump();
    let exited = ProviderEvent::Exited {
        session_id: r.f.session.clone(),
        reason: "crashed".into(),
    };
    r.f.mapper.events.send(exited).await.unwrap();
    r.f.eventually(|f| f.acp_meta()["exited"] == "crashed")
        .await;
    r.f.adapter
        .answer("start", json!({"refuse": "cannot read /private/path"}));
    r.f.send_turn("t1").await;
    r.f.eventually(|f| !f.chat_state().turns.is_empty()).await;
    let report = r.report().await;
    assert_eq!((report.agents.start_failed, report.totals.failed), (1, 1));
    assert_eq!(report.reasons[0].reason, "agent_not_started");
    assert_eq!(
        report.problems[0].reason.as_deref(),
        Some("agent_not_started")
    );
    assert_eq!(report.problems[0].account.as_deref(), Some("default"));
    let text = serde_json::to_string(&report).unwrap();
    assert!(!text.contains("private"), "{text}");
}

/// A restart reads the chat out again, which is no new work.
#[tokio::test]
async fn history_that_is_read_out_again_is_not_counted() {
    let mut r = Recorded::new().await;
    r.f.start_turn("t1").await;
    r.f.feed_answer(PROMPT_RESULT_METHOD).await;
    r.usage.flush().await;
    let mut after = Fixture::build(r.f.store.clone()).await;
    after.host.set_usage(r.usage.clone());
    after.watch().await;
    after
        .eventually(|f| !f.adapter.calls("start").is_empty())
        .await;
    after.notify(HISTORY_STARTED_METHOD, json!({})).await;
    for kind in ["user_message_chunk", "agent_message_chunk"] {
        after.update(text_chunk(kind, "earlier")).await;
    }
    let old = json!({"sessionUpdate": "tool_call", "toolCallId": "old", "title": "x",
        "status": "completed", "_meta": {"claudeCode": {"toolName": "Read"}}});
    after.update(old).await;
    after.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let report = r.report().await;
    assert_eq!((report.totals.turns, report.totals.tools), (1, 0));
    // Nor is the start that only read it.
    assert_eq!(report.agents.started_again, 0);
}
