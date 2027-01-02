use base64::{Engine as _, engine::general_purpose::STANDARD};
use labby_agent_host::AccountId;
use labby_agent_host::accounts::Accounts;
use labby_agent_host::usage::{Counts, ModelUse, TurnState, UsageRow};
use labby_auth::upstream::encryption::load_key;

use super::*;
use crate::dispatch::agent_host::devices::Devices;
use crate::dispatch::agent_host::{InstallationSealer, peers};

struct Fixture {
    context: AgentHostDispatchContext,
    usage: Usage,
    account: AccountId,
    _folder: tempfile::TempDir,
}

fn row(id: &str, owner: &str, account: &str) -> UsageRow {
    // A report ends right before the moment it is asked for.
    let now = Timestamp::now().as_millisecond() - 1000;
    UsageRow {
        machine: "there-0123456789".into(),
        id: id.into(),
        rev: 1,
        owner: owner.into(),
        session: format!("chat-of-{owner}"),
        chat: "ahp-chat:/1".into(),
        turn: Some(id.into()),
        subagent: false,
        provider: "codex".into(),
        account: Some(account.into()),
        message: None,
        account_home: None,
        pool: None,
        started_ms: now,
        updated_ms: now,
        state: TurnState::Ended,
        problem: None,
        cost_micros: None,
        models: vec![ModelUse {
            model: Some("gpt".into()),
            counts: Counts {
                input: Some(1200),
                output: Some(34),
                ..Counts::default()
            },
        }],
    }
}

/// Ann's use and Bob's, as a linked Labby sent it.
async fn fixture(is_admin: bool) -> Fixture {
    let folder = tempfile::tempdir().unwrap();
    let key = load_key(&STANDARD.encode([b'k'; 32])).unwrap();
    let codex = folder.path().join("codex");
    let accounts = Accounts::memory(codex, Arc::new(InstallationSealer(key))).unwrap();
    let ann = OwnerId::new("ann-subject");
    let (account, _) = accounts.add_codex(&ann, "work").await.unwrap();
    let usage = Usage::start(folder.path(), "here", None).await;
    for (owner, account) in [
        ("ann-subject", account.id.as_str()),
        ("bob-subject", "bobs-secret-account"),
    ] {
        usage
            .save_copies(
                "there-0123456789",
                &OwnerId::new(owner),
                &std::collections::HashSet::new(),
                vec![row(owner, owner, account)],
            )
            .await
            .unwrap();
    }
    let people = [("bob-subject".to_owned(), "bob@example.com".to_owned())];
    Fixture {
        context: AgentHostDispatchContext {
            actor: None,
            owner: ann,
            accounts: Arc::new(accounts),
            made_by: None,
            relay: None,
            links: peers::Links::new(None, "ann-subject", None),
            devices: Ok(Devices::open(folder.path(), "no-ssh-here".into()).unwrap()),
            approvals: Err(ToolError::internal_message("no approvals here")),
            host: None,
            caller: UsageCaller {
                is_admin,
                people: people.into(),
                agents: Arc::default(),
            },
        },
        usage,
        account: account.id,
        _folder: folder,
    }
}

impl Fixture {
    async fn report(&self, params: Value) -> Result<Value, ToolError> {
        report_from(&self.context, &self.usage, &params).await
    }
}

fn names(report: &Value) -> Vec<&str> {
    let mut names: Vec<_> = (report["groups"].as_array().unwrap().iter())
        .map(|group| group["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    names
}

#[tokio::test]
async fn a_person_sees_their_own_use_and_only_an_administrator_everyones() {
    let f = fixture(false).await;
    let own = f.report(json!({"by": "person"})).await.unwrap();
    assert_eq!(names(&own), ["You"]);
    assert_eq!(own["totals"]["total_tokens"], 1234);
    let error = f.report(json!({"everyone": true})).await.unwrap_err();
    assert_eq!(error.kind(), "forbidden");
    // Nor by asking for somebody else.
    let theirs = f
        .report(json!({"only": {"person": "bob-subject"}}))
        .await
        .unwrap();
    assert_eq!(theirs["totals"]["turns"], 0);

    let f = fixture(true).await;
    let own = f.report(json!({"by": "person"})).await.unwrap();
    assert_eq!(own["totals"]["turns"], 1);
    let all = f
        .report(json!({"by": "person", "everyone": true}))
        .await
        .unwrap();
    assert_eq!(names(&all), ["You", "bob@example.com"]);
    assert_eq!(all["totals"]["total_tokens"], 2468);
}

#[tokio::test]
async fn groups_have_names_a_person_knows() {
    let f = fixture(true).await;
    for (by, wanted) in [
        (
            "account",
            ["Codex account bobs-sec of bob@example.com", "work (Codex)"],
        ),
        (
            "chat",
            [
                "Chat chat-of- of bob@example.com",
                "Chat not on this Labby (chat-of-)",
            ],
        ),
    ] {
        let report = f.report(json!({"by": by, "everyone": true})).await;
        assert_eq!(names(&report.unwrap()), wanted);
    }
    for (by, wanted) in [
        ("agent", "Codex"),
        ("model", "gpt"),
        ("pool", "No pool"),
        ("machine", "Linked Labby there-01"),
    ] {
        assert_eq!(names(&f.report(json!({"by": by})).await.unwrap()), [wanted]);
    }
    let only = json!({"only": {"account": f.account.as_str(), "pool": null}});
    assert_eq!(f.report(only).await.unwrap()["totals"]["turns"], 1);
}

#[tokio::test]
async fn bad_parameters_say_what_to_give() {
    let f = fixture(false).await;
    for (params, says) in [
        (json!({"by": "colour"}), "person, machine"),
        (json!({"since": "yesterday"}), "2026-12-25"),
        (json!({"time_zone": "Mars/Base"}), "America/New_York"),
        (json!({"limit": 0}), "from 1 to"),
        (json!({"only": ["x"]}), "object"),
        (json!({"only": {"agent": 3}}), "null for turns without one"),
        (
            json!({"since": "2026-12-02", "until": "2026-12-01"}),
            "before",
        ),
        (json!({"since": "2020-01-01"}), "400 days"),
    ] {
        let error = f.report(params.clone()).await.unwrap_err();
        assert_eq!(error.kind(), "invalid_param", "{params}");
        let message = error.user_message().to_owned();
        assert!(message.contains(says), "{params}: {message}");
    }
}

#[test]
fn a_terminal_shows_unknown_and_what_is_left_out() {
    let report = json!({
        "since": "a", "until": "b", "recorded_from": null, "by": "agent",
        "groups": [{"name": "Codex", "total_tokens": 1_234_567, "input_tokens": 0, "turns": 3}],
        "totals": {"total_tokens": 1_234_567, "turns": 4, "turns_unknown": 1, "turns_without_cost": 4},
        "more_groups": 2,
        "turns_lost": 1000,
        "recording": {"ok": false, "message": "Token use could not be saved: the disk is full."},
    });
    let shown = for_people(&report);
    let line = &shown["by agent"][0];
    assert_eq!(line["total"], "1,234,567");
    assert_eq!(
        (&line["input"], &line["output"]),
        (&json!("0"), &json!("unknown"))
    );
    assert_eq!(line["cost"], "unknown");
    assert_eq!(shown["by agent"][1]["name"], "All");
    let notes = shown["notes"].to_string();
    for says in [
        "1 turn is not in",
        "1,000 turns are missing",
        "--limit",
        "the disk is full",
    ] {
        assert!(notes.contains(says), "{notes}");
    }
}
