use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use labby_agent_host::accounts::Accounts;
use labby_agent_host::usage::Usage;
use labby_agent_host::{AccountId, OwnerId, ProviderKind};
use labby_auth::upstream::encryption::load_key;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::dispatch::agent_host::devices::Devices;
use crate::dispatch::agent_host::usage::UsageCaller;
use crate::dispatch::agent_host::{InstallationSealer, peers};

struct Fixture {
    context: AgentHostDispatchContext,
    sources: Sources,
    folder: tempfile::TempDir,
}

const TURN: &str = "INSERT INTO activity_turns VALUES (?1, 1, ?2, ?3, ?3, ?4, 0, 'claude', ?5,
    'big', ?6, ?6 + 1000, ?7, ?8, 0, 1000, 0, 0, 2, 1, 0, 30)";

impl Fixture {
    /// Ann has a chat with a finished and a failed turn, and an imported one.
    /// Bob has one chat.
    async fn new(is_admin: bool) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let key = load_key(&STANDARD.encode([b'k'; 32])).unwrap();
        let codex = folder.path().join("codex");
        let accounts = Accounts::memory(codex, Arc::new(InstallationSealer(key))).unwrap();
        let ann = OwnerId::new("ann-subject");
        let (account, _) = accounts.add_codex(&ann, "work").await.unwrap();
        let usage = Usage::start(folder.path(), "here", None).await;
        let now = Timestamp::now().as_millisecond() - 5_000;
        let db = rusqlite::Connection::open(folder.path().join("usage.sqlite3")).unwrap();
        let account = account.id.as_str();
        for (id, owner, session, turn, state, why) in [
            (1, "ann-subject", "s1", "t1", "complete", None),
            (2, "ann-subject", "s1", "t2", "failed", Some("limit")),
            (3, "bob-subject", "s3", "t3", "complete", None),
        ] {
            db.execute(
                TURN,
                (id, owner, session, turn, account, now + id, state, why),
            )
            .unwrap();
            db.execute(
                "INSERT INTO activity_tools VALUES (?1, 'Bash', 2, 1, 0, 30)",
                [id],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO activity_events VALUES
                 (1, ?1, 'bob-subject', 's3', 'claude', 'bobs', 'exited', NULL, NULL, NULL)",
            [now],
        )
        .unwrap();
        let index = SqliteSessionStore::open_at(&folder.path().join("sessions.sqlite3")).unwrap();
        for (id, owner, title, age) in [
            ("s1", "ann-subject", "Fix the door", 0),
            ("old", "ann-subject", "From long ago", 900),
            ("s3", "bob-subject", "bobs secret", 0),
        ] {
            let at = Timestamp::now() - (age * 24).hours();
            let record = SessionRecord {
                id: SessionId::new(id),
                owner: OwnerId::new(owner),
                provider: ProviderKind::Claude,
                account: Some(AccountId::new(account)),
                provider_session_id: Some(format!("acp-{id}")),
                working_directories: vec!["/private/path".into()],
                title: Some(title.into()),
                created_at: at,
                updated_at: at,
                read_only: false,
            };
            index.put_session(&record).await.unwrap();
        }
        let people = [("bob-subject".to_owned(), "bob@example.com".to_owned())];
        Self {
            context: AgentHostDispatchContext {
                actor: None,
                owner: ann,
                accounts: Arc::new(accounts),
                links: peers::Links::new(None, "ann-subject", None),
                devices: Ok(Devices::open(folder.path(), "no-ssh-here".into()).unwrap()),
                caller: UsageCaller {
                    is_admin,
                    people: people.into(),
                    agents: Arc::default(),
                },
                made_by: None,
                relay: None,
                host: None,
            },
            sources: Sources {
                usage,
                index: Ok(index),
                host: None,
            },
            folder,
        }
    }

    async fn ask(&self, action: &str, params: Value) -> Result<Value, ToolError> {
        here(&self.context, &self.sources, action, &params).await
    }
}

fn ids(list: &Value) -> Vec<&str> {
    let items = list["items"].as_array().unwrap().iter();
    items.map(|one| one["session"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_person_sees_their_own_sessions_and_only_an_administrator_everyones() {
    let f = Fixture::new(false).await;
    for (action, params) in [
        (REPORT, json!({})),
        (SESSIONS, json!({})),
        (NOW, json!({})),
        (SESSION, json!({"session": "s1"})),
        // Nor by asking for somebody else.
        (REPORT, json!({"only": {"person": "bob-subject"}})),
        (SESSIONS, json!({"only": {"person": "bob-subject"}})),
        (SESSIONS, json!({"search": "bobs"})),
        (SESSIONS, json!({"search": "s3"})),
    ] {
        let answer = f.ask(action, params.clone()).await.unwrap().to_string();
        assert!(!answer.contains("bob"), "{action} {params}: {answer}");
        assert!(!answer.contains("s3"), "{action} {params}: {answer}");
        let mut all = params;
        all["everyone"] = true.into();
        assert_eq!(f.ask(action, all).await.unwrap_err().kind(), "forbidden");
    }
    let theirs = f.ask(SESSION, json!({"session": "s3"})).await;
    assert_eq!(theirs.unwrap_err().kind(), "not_found");
    for params in [json!({"linked": true}), json!({"labby": "den"})] {
        let refused = dispatch(&f.context, NOW, &params).await;
        assert_eq!(refused.unwrap_err().kind(), "forbidden");
    }
}

#[tokio::test]
async fn an_administrator_learns_how_it_went_but_not_another_persons_titles() {
    let f = Fixture::new(true).await;
    let own = f.ask(REPORT, json!({})).await.unwrap();
    assert_eq!(own["totals"]["turns"], 2);
    let all = json!({"everyone": true, "by": "person"});
    let report = f.ask(REPORT, all).await.unwrap();
    assert_eq!(report["totals"]["turns"], 3);
    assert_eq!(report["groups"][0]["label"], "You");
    assert_eq!(report["groups"][1]["label"], "bob@example.com");
    assert_eq!(report["problems"][0]["title"], Value::Null);
    let all = f.ask(SESSIONS, json!({"everyone": true})).await.unwrap();
    assert_eq!(all["total"], 3);
    let bobs = (all["items"].as_array().unwrap().iter()).find(|one| one["session"] == "s3");
    let bobs = bobs.unwrap();
    assert_eq!(
        (&bobs["title"], &bobs["yours"]),
        (&Value::Null, &json!(false))
    );
    assert_eq!(bobs["person"], "bob@example.com");
    let one = json!({"session": "s3", "everyone": true});
    let one = f.ask(SESSION, one).await.unwrap();
    assert_eq!(one["person"], "bob@example.com");
    for answer in [report, all, one] {
        let text = answer.to_string();
        assert!(
            !text.contains("secret") && !text.contains("private"),
            "{text}"
        );
    }
    // Nor can they be found by one.
    let found = json!({"everyone": true, "search": "secret"});
    assert_eq!(f.ask(SESSIONS, found).await.unwrap()["total"], 0);
}

#[tokio::test]
async fn an_imported_session_is_listed_and_its_numbers_are_not_known() {
    let f = Fixture::new(false).await;
    let all = f.ask(SESSIONS, json!({})).await.unwrap();
    assert_eq!(ids(&all), ["s1", "old"]);
    assert_eq!((&all["total"], &all["recorded"]), (&json!(2), &json!(1)));
    let items = &all["items"];
    assert_eq!(
        (&items[0]["turns"], &items[0]["failed"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(items[0]["outcome"], "failed");
    assert_eq!(items[0]["reason"], "limit");
    assert_eq!(items[0]["account_label"], "work (Claude)");
    assert_eq!(items[1]["recorded"], false);
    for (params, wanted) in [
        (
            json!({"since": "2026-12-01", "until": "2100-01-01"}),
            vec!["s1"],
        ),
        (json!({"search": "LONG"}), vec!["old"]),
        (json!({"only": {"outcome": "failed"}}), vec!["s1"]),
        (json!({"only": {"agent": "claude"}}), vec!["s1", "old"]),
        (json!({"only": {"agent": "codex"}}), vec![]),
        (json!({"tool": "Bash"}), vec!["s1"]),
        (json!({"sort": "failures"}), vec!["s1", "old"]),
        (json!({"recorded": true}), vec!["s1"]),
        (json!({"search": "S1"}), vec!["s1"]),
        (json!({"limit": 1, "offset": 1}), vec!["old"]),
        (json!({"offset": 99}), vec![]),
    ] {
        let mut params = params;
        if params["until"] == "2100-01-01" {
            // The clock of the machine that runs this decides what is new.
            let day = Timestamp::now() - 24.hours();
            params = json!({"since": day.to_string()});
        }
        let list = f.ask(SESSIONS, params.clone()).await.unwrap();
        assert_eq!(ids(&list), wanted, "{params}");
    }
}

#[tokio::test]
async fn a_further_chat_is_no_session_of_its_own() {
    let f = Fixture::new(false).await;
    let db = rusqlite::Connection::open(f.folder.path().join("usage.sqlite3")).unwrap();
    db.execute(
        "UPDATE activity_turns SET agent_session = 'old' WHERE id = 2",
        [],
    )
    .unwrap();
    let list = f.ask(SESSIONS, json!({})).await.unwrap();
    assert_eq!(ids(&list), ["s1"]);
}

#[tokio::test]
async fn a_deleted_session_is_still_its_owners() {
    let f = Fixture::new(false).await;
    let index = f.sources.index.as_ref().unwrap();
    index.delete_session(&SessionId::new("s1")).await.unwrap();
    let one = f.ask(SESSION, json!({"session": "s1"})).await.unwrap();
    assert_eq!((&one["yours"], &one["kept"]), (&json!(true), &json!(false)));
    let list = f.ask(SESSIONS, json!({})).await.unwrap();
    assert_eq!(ids(&list), ["s1", "old"]);
}

#[tokio::test]
async fn one_session_shows_its_turns_and_tools() {
    let f = Fixture::new(false).await;
    let one = f.ask(SESSION, json!({"session": "s1"})).await.unwrap();
    assert_eq!(one["title"], "Fix the door");
    assert_eq!(one["turns"][0]["reason"], "limit");
    assert_eq!(one["turns"][0]["tools"][0]["tool"], "Bash");
    assert_eq!(one["turns"][0]["tokens"], Value::Null);
    let old = f.ask(SESSION, json!({"session": "old"})).await.unwrap();
    assert_eq!(old["turns"], json!([]));
    assert_eq!(old["title"], "From long ago");
}

#[tokio::test]
async fn an_index_that_cannot_be_read_leaves_what_is_on_record_and_says_so() {
    let mut f = Fixture::new(false).await;
    f.sources.index = Err(ToolError::internal_message("the disk is gone"));
    let list = f.ask(SESSIONS, json!({})).await.unwrap();
    assert_eq!(ids(&list), ["s1"]);
    assert!(
        list["index_problem"]
            .as_str()
            .unwrap()
            .contains("the disk is gone")
    );
    assert_eq!(
        f.ask(REPORT, json!({})).await.unwrap()["totals"]["turns"],
        2
    );
    drop(f.folder);
}

#[tokio::test]
async fn bad_parameters_say_what_to_give() {
    let f = Fixture::new(false).await;
    for (action, params, says) in [
        (REPORT, json!({"by": "session"}), "agent, account"),
        (REPORT, json!({"since": "yesterday"}), "2026-12-25"),
        (REPORT, json!({"only": ["x"]}), "object"),
        (REPORT, json!({"only": {"colour": "x"}}), "outcome"),
        (REPORT, json!({"since": "2020-01-01"}), "400 days"),
        (SESSIONS, json!({"sort": "colour"}), "failures"),
        (SESSIONS, json!({"limit": 0}), "at least 1"),
        (SESSIONS, json!({"limit": 5000}), "2000"),
        (SESSIONS, json!({"offset": -1}), "whole number"),
    ] {
        let error = f.ask(action, params.clone()).await.unwrap_err();
        assert_eq!(error.kind(), "invalid_param", "{params}");
        let message = error.user_message().to_owned();
        assert!(message.contains(says), "{params}: {message}");
    }
    let error = f.ask(SESSION, json!({})).await.unwrap_err();
    assert_eq!(error.kind(), "missing_param");
}

#[tokio::test]
async fn nothing_runs_until_somebody_used_the_host() {
    let f = Fixture::new(true).await;
    let now = f.ask(NOW, json!({"everyone": true})).await.unwrap();
    assert_eq!(now["sessions"], json!([]));
    assert_eq!(now["agents_running"], 0);
    assert!(now["agents_limit"].as_u64().unwrap() > 0);
}

/// Without any link the total is this Labby's own.
#[tokio::test]
async fn adding_up_without_links_is_this_labby() {
    let f = Fixture::new(true).await;
    for action in [REPORT, SESSIONS, NOW] {
        let alone = f.ask(action, json!({})).await.unwrap();
        let params = json!({"linked": true});
        let all = linked::add_up(&f.context, &f.sources, action, &params).await;
        let all = all.unwrap();
        assert_eq!(all["labbys"], json!([{"name": null, "ok": true}]));
        for key in ["totals", "sessions", "total", "items"] {
            assert_eq!(all[key], alone[key], "{action} {key}");
        }
    }
    let far = json!({"limit": 100, "offset": 1_950});
    let error = linked::add_up(&f.context, &f.sources, SESSIONS, &far).await;
    assert_eq!(error.unwrap_err().kind(), "invalid_param");
}

/// Ann here, signed in to `den`, which answers ACTION with ANSWER.
async fn with_den(status: u16, answer: &Value) -> (Fixture, peers::tests::Fixture) {
    let den = peers::tests::Fixture::new().await;
    den.signed_in("ann-subject", "ann-token").await;
    Mock::given(method("POST"))
        .and(path("/v1/agent-host"))
        .and(header("authorization", "Bearer ann-token"))
        .respond_with(ResponseTemplate::new(status).set_body_json(answer))
        .mount(&den.peer)
        .await;
    let mut f = Fixture::new(true).await;
    f.context.links = Ok(den.person("ann-subject"));
    (f, den)
}

#[tokio::test]
async fn a_linked_labby_adds_its_sessions() {
    let whose = json!({"since": "2026-12-01", "until": "2026-12-10"});
    for (action, params) in [(REPORT, whose), (SESSIONS, json!({})), (NOW, json!({}))] {
        let twin = Fixture::new(true).await;
        let far = twin.ask(action, params.clone()).await.unwrap();
        let (f, den) = with_den(200, &far).await;
        let own = f.ask(action, params.clone()).await.unwrap();
        let mut linked = params;
        linked["linked"] = true.into();
        let all = linked::add_up(&f.context, &f.sources, action, &linked)
            .await
            .unwrap();
        let labbys = json!([{"name": null, "ok": true}, {"name": "den", "ok": true}]);
        assert_eq!(all["labbys"], labbys, "{action}");
        match action {
            REPORT => {
                let turns = own["totals"]["turns"].as_u64().unwrap();
                assert_eq!(all["totals"]["turns"], turns * 2);
            }
            SESSIONS => {
                assert_eq!(all["total"], 4);
                assert_eq!(ids(&all), ["s1", "s1", "old", "old"]);
                let there = all["items"].as_array().unwrap().iter();
                assert_eq!(there.filter(|one| one["labby"] == "den").count(), 2);
            }
            _ => assert_eq!(
                all["agents_limit"],
                own["agents_limit"].as_u64().unwrap() * 2
            ),
        }
        // It is asked about its own sessions, and not for those of its links.
        let asked = den.peer.received_requests().await.unwrap();
        let asked = asked
            .iter()
            .find(|one| one.method.as_str() == "POST")
            .unwrap();
        let body: Value = asked.body_json().unwrap();
        assert_eq!(body["action"], action);
        assert!(body["params"].get("linked").is_none());
    }
}

#[tokio::test]
async fn a_linked_labby_that_fails_is_named_and_the_rest_stands() {
    let old = json!({"kind": "unknown_action", "message": "no such action"});
    for (status, answer, says) in [
        (400, old, "too old"),
        (401, json!({}), "sign in to it again"),
        (403, json!({"kind": "forbidden"}), "no administrator there"),
        (502, json!("a proxy's page"), "HTTP 502"),
        (200, json!({"totals": "odd"}), "another version"),
        (200, json!([]), "HTTP 200"),
        (302, json!({}), "HTTP 302"),
    ] {
        let (f, _den) = with_den(status, &answer).await;
        let own = f.ask(REPORT, json!({})).await.unwrap();
        let params = json!({"linked": true});
        let all = linked::add_up(&f.context, &f.sources, REPORT, &params).await;
        let all = all.unwrap();
        assert_eq!(all["totals"], own["totals"]);
        assert_eq!(all["labbys"][1]["ok"], false);
        let message = all["labbys"][1]["message"].as_str().unwrap();
        assert!(message.contains(says), "{message}");
        assert!(!message.contains("ann-token"));
    }
}

#[tokio::test]
async fn one_session_of_a_linked_labby_is_read_there() {
    let event = json!({"at": "2026-12-25T09:00:00Z", "kind": "exited"});
    let there =
        json!({"session": "x", "events": [event], "turns": [], "more_turns": false, "yours": true});
    let (f, _den) = with_den(200, &there).await;
    let params = json!({"labby": "den", "session": "x", "everyone": false});
    let one = linked::ask(&f.context, "den", SESSION, &params)
        .await
        .unwrap();
    assert_eq!(
        (&one["labby"], &one["events"][0]["labby"]),
        (&json!("den"), &json!("den"))
    );
    let nowhere = linked::ask(&f.context, "nowhere", SESSION, &params).await;
    assert!(nowhere.is_err());
}

/// A person with very many sessions, and turns for a year.
/// Run it with `--ignored --nocapture` to read the times.
#[tokio::test]
#[ignore = "takes a while; it measures"]
async fn thirty_four_thousand_sessions_answer_at_once() {
    const MANY: i64 = 34_000;
    const TURNS: i64 = 200_000;
    let f = Fixture::new(true).await;
    let now = Timestamp::now().as_millisecond();
    let year = 360 * 86_400_000_i64;
    let mut db = rusqlite::Connection::open(f.folder.path().join("usage.sqlite3")).unwrap();
    let tx = db.transaction().unwrap();
    for id in 10..TURNS {
        let started = now - year + id * (year / TURNS);
        let (state, why) = match id % 40 {
            0 => ("failed", Some("limit")),
            1 => ("cancelled", None),
            _ => ("complete", None),
        };
        let session = format!("many-{}", id * 7 % MANY);
        let row = (
            id,
            "ann-subject",
            session,
            format!("t{id}"),
            "a",
            started,
            state,
            why,
        );
        tx.prepare_cached(TURN).unwrap().execute(row).unwrap();
        for tool in ["Bash", "Read", "Edit"] {
            tx.prepare_cached("INSERT INTO activity_tools VALUES (?1, ?2, 3, 0, 0, 90)")
                .unwrap()
                .execute((id, tool))
                .unwrap();
        }
    }
    tx.commit().unwrap();
    let index = f.sources.index.as_ref().unwrap();
    for id in 0..MANY {
        let at = Timestamp::from_millisecond(now - year * 2 + id * 1_000_000).unwrap();
        let record = SessionRecord {
            id: SessionId::new(format!("many-{id}")),
            owner: OwnerId::new("ann-subject"),
            provider: ProviderKind::Claude,
            account: None,
            provider_session_id: Some(format!("acp-{id}")),
            working_directories: vec!["/a/project/somewhere".into()],
            title: Some(format!("Imported chat number {id}")),
            created_at: at,
            updated_at: at,
            read_only: false,
        };
        index.put_session(&record).await.unwrap();
    }
    let year_ago = (Timestamp::now() - (360 * 24).hours()).to_string();
    for (name, action, params) in [
        ("a week", REPORT, json!({})),
        ("a year", REPORT, json!({"since": year_ago})),
        (
            "a year of one tool",
            REPORT,
            json!({"since": year_ago, "tool": "Bash"}),
        ),
        ("all sessions", SESSIONS, json!({})),
        (
            "all by failures, searched",
            SESSIONS,
            json!({"sort": "failures", "search": "number 3"}),
        ),
        ("the last page", SESSIONS, json!({"offset": 33_950})),
        ("everyone's", SESSIONS, json!({"everyone": true})),
        ("one session", SESSION, json!({"session": "many-7"})),
        ("now", NOW, json!({})),
    ] {
        let began = std::time::Instant::now();
        let answer = f.ask(action, params).await.unwrap();
        println!(
            "{name}: {:?}, {} bytes",
            began.elapsed(),
            answer.to_string().len()
        );
    }
}

#[tokio::test]
async fn a_linked_labby_that_answers_oddly_is_left_out_alone() {
    // A list with something else in it, in an answer that is right otherwise.
    for (action, list) in [
        (SESSIONS, "items"),
        (NOW, "sessions"),
        (NOW, "left_alone"),
        (REPORT, "problems"),
        (SESSION, "events"),
    ] {
        let params = if action == SESSION {
            json!({"session": "s1"})
        } else {
            json!({})
        };
        let twin = Fixture::new(true).await;
        let right = twin.ask(action, params.clone()).await.unwrap();
        for odd in [
            json!([1]),
            json!([null]),
            json!([[]]),
            json!(["x"]),
            json!({"a": 1}),
        ] {
            let mut answer = right.clone();
            answer[list] = odd;
            for answer in [answer.clone(), json!({list: answer[list]})] {
                let (f, _den) = with_den(200, &answer).await;
                let alone = linked::ask(&f.context, "den", action, &params).await;
                let error = alone.unwrap_err();
                assert_eq!(error.kind(), "agent_host_peer_refused", "{action} {answer}");
                if action == SESSION {
                    continue;
                }
                let all = json!({"linked": true});
                let all = linked::add_up(&f.context, &f.sources, action, &all).await;
                let all = all.unwrap();
                assert_eq!(all["labbys"][0]["ok"], true);
                assert_eq!(all["labbys"][1]["ok"], false, "{action} {answer}");
            }
        }
    }
}

#[tokio::test]
async fn huge_counts_of_a_linked_labby_do_not_overflow() {
    for (action, count) in [
        (SESSIONS, "total"),
        (NOW, "agents_limit"),
        (REPORT, "more_tools"),
    ] {
        let twin = Fixture::new(true).await;
        let mut answer = twin.ask(action, json!({})).await.unwrap();
        answer[count] = u64::MAX.into();
        if action == REPORT {
            answer["totals"]["ran_ms"] = u64::MAX.into();
            answer["lengths"]["buckets"] = json!({"1": u64::MAX, "4000000000": u64::MAX});
        }
        let (f, _den) = with_den(200, &answer).await;
        let all = linked::add_up(&f.context, &f.sources, action, &json!({"linked": true})).await;
        let all = all.unwrap();
        assert_eq!(all["labbys"][1]["ok"], true, "{action}");
        assert_eq!(all[count], u64::MAX, "{action}");
    }
}

#[tokio::test]
async fn a_deleted_session_of_another_person_says_whose_it_was() {
    let f = Fixture::new(true).await;
    let index = f.sources.index.as_ref().unwrap();
    for id in ["s3", "s1"] {
        index.delete_session(&SessionId::new(id)).await.unwrap();
    }
    let list = f.ask(SESSIONS, json!({"everyone": true})).await.unwrap();
    for id in ["s3", "s1"] {
        let listed = list["items"].as_array().unwrap().iter();
        let listed = listed.clone().find(|one| one["session"] == id).unwrap();
        let one = f
            .ask(SESSION, json!({"everyone": true, "session": id}))
            .await
            .unwrap();
        assert_eq!(
            (&one["yours"], &one["person"]),
            (&listed["yours"], &listed["person"]),
            "{id}"
        );
    }
}

#[tokio::test]
async fn a_session_is_not_called_deleted_when_the_index_cannot_be_read() {
    let mut f = Fixture::new(false).await;
    f.sources.index = Err(ToolError::internal_message("broken"));
    let one = f.ask(SESSION, json!({"session": "s1"})).await.unwrap();
    assert_eq!(one["kept"], Value::Null, "{one}");
    assert_eq!(one["yours"], true);
    // Nor is one without records called missing.
    let error = f.ask(SESSION, json!({"session": "old"})).await.unwrap_err();
    assert_ne!(error.kind(), "not_found");
}

#[tokio::test]
async fn every_field_of_one_linked_session_is_checked() {
    let twin = Fixture::new(true).await;
    let right = twin.ask(SESSION, json!({"session": "s1"})).await.unwrap();
    let mut passed = Vec::new();
    for field in [
        "title",
        "person",
        "agent",
        "account_label",
        "created",
        "changed",
        "phase",
        "session",
    ] {
        let mut answer = right.clone();
        answer[field] = json!({"a": 1});
        let (f, _den) = with_den(200, &answer).await;
        if linked::ask(&f.context, "den", SESSION, &json!({"session": "s1"}))
            .await
            .is_ok()
        {
            passed.push(field);
        }
    }
    assert!(passed.is_empty(), "{passed:?}");
}

#[tokio::test]
async fn extreme_times_of_a_linked_labby_are_shown() {
    for time in ["9999-12-30T22:00:00Z", "-009999-01-02T02:00:00Z"] {
        for (action, list, field) in [
            (SESSIONS, "items", "last_active"),
            (REPORT, "problems", "at"),
        ] {
            let twin = Fixture::new(true).await;
            let mut answer = twin.ask(action, json!({"everyone": true})).await.unwrap();
            answer[list][0][field] = time.into();
            if action == REPORT {
                answer["recorded_from"] = time.into();
                answer["series"][0]["start"] = time.into();
            }
            let (f, _den) = with_den(200, &answer).await;
            let params = json!({"linked": true, "everyone": true});
            let all = linked::add_up(&f.context, &f.sources, action, &params)
                .await
                .unwrap();
            assert_eq!(all["labbys"][1]["ok"], true, "{action}");
            assert!(for_people(action, &all).is_object());
        }
    }
}

#[tokio::test]
async fn machine_chats_use_the_callers_link_and_only_one_hop() {
    let (mut f, den) = with_den(200, &json!({"chats":[{"id":"a","labby":"wrong"}]})).await;
    let params = json!({"labby":"den","account_id":"machine-1"});
    let action = "agent_host.chats.list";
    let page = super::super::dispatch(&f.context, action, params.clone())
        .await
        .unwrap();
    assert_eq!(page["chats"][0]["labby"], "den");
    f.context.caller.is_admin = false;
    assert!(
        super::super::dispatch(&f.context, action, params)
            .await
            .is_err()
    );
    let requests = den.peer.received_requests().await.unwrap();
    let mut posts = requests.iter().filter(|r| r.method.as_str() == "POST");
    let body: Value = posts.next().unwrap().body_json().unwrap();
    assert_eq!(body["params"], json!({"account_id":"machine-1"}));
    assert!(posts.next().is_none());
}

#[tokio::test]
async fn outside_sessions_share_sort_and_paging_across_machines() {
    let twin = Fixture::new(true).await;
    let mut far = twin.ask(SESSIONS, json!({})).await.unwrap();
    far["items"][0]["outside"] = true.into();
    far["items"][0]["folder"] = "/work".into();
    far["items"][0]["last_active"] = "2099-01-01T00:00:00Z".into();
    let (f, _den) = with_den(200, &far).await;
    let all = linked::add_up(
        &f.context,
        &f.sources,
        SESSIONS,
        &json!({"linked":true,"limit":1}),
    )
    .await
    .unwrap();
    let first = &all["items"][0];
    assert_eq!(first["labby"], "den");
    assert_eq!(first["folder"], "/work");
    assert_eq!(first["outside"], true);
    assert_eq!(all["items"].as_array().unwrap().len(), 1);
    let f = Fixture::new(false).await;
    assert_eq!(
        f.ask(SESSIONS, json!({"outside":true}))
            .await
            .unwrap_err()
            .kind(),
        "forbidden"
    );
}
