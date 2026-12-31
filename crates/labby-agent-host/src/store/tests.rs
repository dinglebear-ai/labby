use super::*;

fn record(id: &str, owner: &str, updated_s: i64) -> SessionRecord {
    SessionRecord {
        id: SessionId::new(id),
        owner: OwnerId::new(owner),
        provider: ProviderKind::Codex,
        account: Some(AccountId::new("acct-test")),
        provider_session_id: Some("adapter-1".into()),
        working_directories: vec![PathBuf::from("/tmp/example"), PathBuf::from("/tmp/other")],
        title: Some("Example session".into()),
        created_at: jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        updated_at: jiff::Timestamp::from_second(1_700_000_000 + updated_s).unwrap(),
        read_only: false,
    }
}

#[tokio::test]
async fn put_get_round_trips_every_field() {
    let store = SqliteSessionStore::memory().unwrap();
    let mut session = record("s1", "owner-a", 0);
    session.updated_at = jiff::Timestamp::now();
    session.read_only = true;
    store.put_session(&session).await.unwrap();
    assert_eq!(store.get_session(&session.id).await.unwrap(), Some(session));
    assert_eq!(
        store.get_session(&SessionId::new("missing")).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn put_replaces_and_optional_fields_clear() {
    let store = SqliteSessionStore::memory().unwrap();
    let mut session = record("s1", "owner-a", 0);
    store.put_session(&session).await.unwrap();
    session.provider = ProviderKind::Claude;
    session.account = None;
    session.provider_session_id = None;
    session.title = None;
    session.working_directories.clear();
    store.put_session(&session).await.unwrap();
    assert_eq!(store.get_session(&session.id).await.unwrap(), Some(session));
}

#[tokio::test]
async fn list_is_per_owner_newest_first() {
    let store = SqliteSessionStore::memory().unwrap();
    for (id, owner, updated) in [
        ("old", "a", 1),
        ("new", "a", 9),
        ("tie-b", "a", 5),
        ("tie-a", "a", 5),
        ("other", "b", 20),
    ] {
        store
            .put_session(&record(id, owner, updated))
            .await
            .unwrap();
    }
    let ids: Vec<_> = store
        .list_sessions(&OwnerId::new("a"))
        .await
        .unwrap()
        .into_iter()
        .map(|record| record.id.to_string())
        .collect();
    assert_eq!(ids, ["new", "tie-a", "tie-b", "old"]);
    assert_eq!(
        store.list_sessions(&OwnerId::new("nobody")).await.unwrap(),
        Vec::new()
    );
}

#[tokio::test]
async fn delete_removes_and_is_idempotent() {
    let store = SqliteSessionStore::memory().unwrap();
    let session = record("s1", "a", 0);
    store.put_session(&session).await.unwrap();
    store.delete_session(&session.id).await.unwrap();
    store.delete_session(&session.id).await.unwrap();
    assert_eq!(store.get_session(&session.id).await.unwrap(), None);
}

#[tokio::test]
async fn file_survives_reopen_and_is_private() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite3");
    let session = record("s1", "a", 0);
    SqliteSessionStore::open_at(&path)
        .unwrap()
        .put_session(&session)
        .await
        .unwrap();
    let reopened = SqliteSessionStore::open_at(&path).unwrap();
    assert_eq!(
        reopened.get_session(&session.id).await.unwrap(),
        Some(session)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
}

#[test]
fn foreign_database_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("other.sqlite3");
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE unrelated (x INTEGER);")
        .unwrap();
    let error = SqliteSessionStore::open_at(&path).err().unwrap();
    assert_eq!(error.kind(), "conflict");
}

#[cfg(unix)]
#[test]
fn symlinked_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.sqlite3");
    SqliteSessionStore::open_at(&target).unwrap();
    let link = dir.path().join("link.sqlite3");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(SqliteSessionStore::open_at(&link).is_err());
}

#[test]
fn unreadable_rows_surface_as_errors() {
    let store = SqliteSessionStore::memory().unwrap();
    store
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO agent_sessions VALUES ('bad','a','codex',NULL,NULL,'not json',NULL,0,0,0)",
            [],
        )
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let error = runtime
        .block_on(store.get_session(&SessionId::new("bad")))
        .unwrap_err();
    assert_eq!(error.kind(), "invalid_param");
}

#[tokio::test]
async fn finds_the_host_session_running_an_agent_session_of_any_owner() {
    let store = SqliteSessionStore::memory().unwrap();
    let session = record("s1", "owner-a", 0);
    store.put_session(&session).await.unwrap();
    assert_eq!(
        store
            .find_by_provider_session(ProviderKind::Codex, "adapter-1")
            .await
            .unwrap(),
        Some(session)
    );
    assert_eq!(
        store
            .find_by_provider_session(ProviderKind::Codex, "adapter-2")
            .await
            .unwrap(),
        None
    );
    // Another provider's session with the same id is another session.
    assert_eq!(
        store
            .find_by_provider_session(ProviderKind::Claude, "adapter-1")
            .await
            .unwrap(),
        None
    );
}

/// Removed from the index, or left behind for another one, an agent session is
/// still its owner's: only they can add it again.
#[tokio::test]
async fn an_agent_session_let_go_of_stays_its_owners() {
    let store = SqliteSessionStore::memory().unwrap();
    let former = async |id: &str| {
        let former = store.former_owner(ProviderKind::Codex, id).await;
        former.unwrap().map(|owner| owner.as_str().to_owned())
    };
    let mut session = record("s1", "owner-a", 0);
    store.put_session(&session).await.unwrap();
    store.put_session(&session).await.unwrap();
    assert_eq!(former("adapter-1").await, None);
    session.provider_session_id = Some("adapter-2".into());
    store.put_session(&session).await.unwrap();
    assert_eq!(former("adapter-1").await.as_deref(), Some("owner-a"));
    assert_eq!(former("adapter-2").await, None);
    store.delete_session(&session.id).await.unwrap();
    assert_eq!(former("adapter-2").await.as_deref(), Some("owner-a"));

    for (id, owner, added) in [("s2", "owner-b", 0), ("s3", "owner-a", 1)] {
        let mut again = record(id, owner, 0);
        again.provider_session_id = Some("adapter-2".into());
        let rows = vec![(again, SessionExtras::default())];
        assert_eq!(store.add_sessions(rows).await.unwrap().len(), added);
    }

    // A different provider can use the same agent session ID.
    let mut moved = record("s4", "owner-a", 0);
    moved.provider_session_id = Some("shared-id".into());
    store.put_session(&moved).await.unwrap();
    moved.provider = ProviderKind::Claude;
    store.put_session(&moved).await.unwrap();
    assert_eq!(former("shared-id").await.as_deref(), Some("owner-a"));
}

/// Seals by tagging the AAD, so a row opened under another session fails.
pub(crate) struct TagSealer;

impl SecretSealer for TagSealer {
    fn seal(&self, aad: &[u8], secret: &[u8]) -> Result<Vec<u8>> {
        let mut out = aad.to_vec();
        out.push(0);
        out.extend(secret.iter().map(|byte| byte ^ 0x5a));
        Ok(out)
    }

    fn open(&self, aad: &[u8], sealed: &[u8]) -> Result<crate::SecretValue> {
        let body = sealed
            .strip_prefix(aad)
            .and_then(|rest| rest.strip_prefix(&[0]))
            .ok_or(AgentHostError::Forbidden)?;
        let plain: Vec<u8> = body.iter().map(|byte| byte ^ 0x5a).collect();
        Ok(crate::SecretValue::new(String::from_utf8(plain).unwrap()))
    }
}

fn extras() -> SessionExtras {
    SessionExtras {
        read_only: false,
        config: serde_json::from_value(serde_json::json!({
            "schema": {"type": "object", "properties": {"mode": {"type": "string", "title": "Mode", "enum": ["plan"], "sessionMutable": true}}},
            "values": {"mode": "plan"},
        }))
        .unwrap(),
        mcp_servers: vec![
            serde_json::json!({"name": "browser", "command": "agent-browser", "args": [], "env": [{"name": "TOKEN", "value": "made-up-secret"}]}),
        ],
        stopped_mcp_servers: vec!["browser".to_owned()],
        system_prompt: Some(
            serde_json::json!({"mode": "append", "content": [{"type": "text", "text": "Keep evidence."}]}),
        ),
        agent_options: serde_json::Map::from_iter([(
            "env".to_owned(),
            serde_json::json!({"KEY": "made-up-secret"}),
        )]),
        approve_mcp_servers: Some(vec!["browser".into()]),
        instructions_delivered: true,
        settings: serde_json::Map::from_iter([("mode".to_owned(), serde_json::json!("plan"))]),
        archived: true,
        own_names: serde_json::from_value(serde_json::json!({"model": {"choices": ["large"],
            "names": {"large": {"value": "large-2026", "stale": false}}}}))
        .unwrap(),
        agent_archived: true,
        replaced_title: Some("Its own".into()),
        conversation: Some("c".into()),
        automation: Some(ahp_types::state::AutomationSessionOrigin {
            automation: "ahp-automation:/a".into(),
            run: "ahp-automation-run:/r".into(),
        }),
        unprompted: true,
        unopened: true,
        annotations: vec![
            serde_json::from_value(serde_json::json!({
                "id": "n1",
                "origin": {"session": "ahp-session:/s1"},
                "resource": "file:///a.rs",
                "resolved": false,
                "entries": [{"id": "e1", "text": "why?"}],
            }))
            .unwrap(),
        ],
        parent: Some("ahp-session:/s0".into()),
        chat: Some("ahp-chat:/side".into()),
        chats: vec!["ahp-chat:/side".into()],
        origin: Some(serde_json::json!({"kind": "user"})),
        own_directories: true,
        chat_directories: vec!["file:///one".into()],
        first_closed: true,
        context: Some("What was said.".into()),
        replies: vec![crate::KeptReply {
            turn_id: "t1".into(),
            asked: "made-up-secret".into(),
            attached: true,
            nth: 1,
            later: 1,
            above: vec!["above".into()],
            goes_on: true,
            started_at: "2026-12-25T00:00:00Z".into(),
            duration: Some(5),
            stopped: true,
            words: vec!["made-up-secret".into()],
        }],
        waiting: serde_json::from_value(serde_json::json!({
            "started": {"id": "t2", "message": message("do it"), "responseParts": [], "state": "error"},
            "steering": {"id": "p1", "message": message("made-up-secret")},
            "pending": [{"id": "q1", "message": message("made-up-secret")}],
            "draft": message("made-up-secret"),
        }))
        .unwrap(),
    }
}

fn message(text: &str) -> serde_json::Value {
    serde_json::json!({"text": text, "origin": {"kind": "user"}})
}

/// What an earlier Labby wrote has no messages that wait.
#[tokio::test]
async fn extras_without_waiting_messages_can_be_read() {
    let store = SqliteSessionStore::memory()
        .unwrap()
        .with_sealer(Arc::new(TagSealer));
    let id = SessionId::new("s1");
    let sealed = TagSealer
        .seal(
            format!("{EXTRAS_AAD}s1").as_bytes(),
            br#"{"archived":true}"#,
        )
        .unwrap();
    store
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO agent_session_extras (id, sealed) VALUES ('s1', ?1)",
            [sealed],
        )
        .unwrap();
    let kept = store.get_extras(&id).await.unwrap();
    assert!(kept.archived && kept.waiting.is_empty());
}

#[tokio::test]
async fn extras_are_kept_sealed_and_removed_with_their_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite3");
    let store = SqliteSessionStore::open_at(&path)
        .unwrap()
        .with_sealer(Arc::new(TagSealer));
    let session = record("s1", "a", 0);
    store.put_session(&session).await.unwrap();
    store.put_extras(&session.id, &extras()).await.unwrap();

    // Never in the logs, or in the clear on disk.
    assert!(!format!("{:?}", extras()).contains("made-up-secret"));
    let raw: Vec<u8> = Connection::open(&path)
        .unwrap()
        .query_row("SELECT sealed FROM agent_session_extras", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("made-up-secret"));

    let reopened = SqliteSessionStore::open_at(&path)
        .unwrap()
        .with_sealer(Arc::new(TagSealer));
    assert_eq!(reopened.get_extras(&session.id).await.unwrap(), extras());

    // A row moved onto another session does not open.
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE agent_session_extras SET id = 's2'", [])
        .unwrap();
    assert!(reopened.get_extras(&SessionId::new("s2")).await.is_err());
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE agent_session_extras SET id = 's1'", [])
        .unwrap();

    // Empty extras clear the row; deleting the session clears it too.
    reopened
        .put_extras(&session.id, &SessionExtras::default())
        .await
        .unwrap();
    assert_eq!(
        reopened.get_extras(&session.id).await.unwrap(),
        SessionExtras::default()
    );
    reopened.put_extras(&session.id, &extras()).await.unwrap();
    reopened.delete_session(&session.id).await.unwrap();
    assert_eq!(
        reopened.get_extras(&session.id).await.unwrap(),
        SessionExtras::default()
    );
}

#[tokio::test]
async fn a_store_without_a_sealer_keeps_no_extras() {
    let store = SqliteSessionStore::memory().unwrap();
    let id = SessionId::new("s1");
    store.put_extras(&id, &extras()).await.unwrap();
    assert_eq!(
        store.get_extras(&id).await.unwrap(),
        SessionExtras::default()
    );
}

#[test]
fn a_version_1_index_is_brought_forward() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite3");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE agent_sessions (id TEXT PRIMARY KEY NOT NULL, owner TEXT NOT NULL, \
             provider TEXT NOT NULL, account TEXT, provider_session_id TEXT, \
             working_directories TEXT NOT NULL, title TEXT, created_at INTEGER NOT NULL, \
             updated_at INTEGER NOT NULL);
             PRAGMA application_id = 1279346771; PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    SqliteSessionStore::open_at(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 5);
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'agent_session_extras'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 1);
}

#[tokio::test]
async fn sessions_of_a_configured_agent_round_trip() {
    let store = SqliteSessionStore::memory().unwrap();
    let mut session = record("s1", "owner-a", 0);
    session.provider = ProviderKind::from_name("happier").unwrap();
    session.account = None;
    store.put_session(&session).await.unwrap();
    assert_eq!(store.get_session(&session.id).await.unwrap(), Some(session));
}

/// An index from before custom agents, with one Codex session in it.
fn old_index(path: &Path, version: i64) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(&format!(
        "CREATE TABLE agent_sessions (
            id TEXT PRIMARY KEY NOT NULL,
            owner TEXT NOT NULL,
            provider TEXT NOT NULL {check},
            account TEXT,
            provider_session_id TEXT,
            working_directories TEXT NOT NULL,
            title TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL);
         CREATE INDEX agent_sessions_owner ON agent_sessions(owner, updated_at DESC, id);
         INSERT INTO agent_sessions VALUES
            ('old', 'owner-a', 'codex', 'acct-test', 'adapter-1', '[\"/tmp/example\"]', 'Old', 1700000000000000000, 1700000000000000000);
         {extras}
         PRAGMA application_id = 1279346771;
         PRAGMA user_version = {version};",
        check = if version < 3 {
            "CHECK(provider IN ('claude','codex'))"
        } else {
            ""
        },
        extras = [
            "CREATE TABLE agent_session_extras (id TEXT PRIMARY KEY NOT NULL, sealed BLOB NOT NULL);",
            schema::V4,
            "INSERT INTO agent_automation_runs (resource, owner, automation, over, state)
                VALUES ('x', 'o', 'r', 1, NULL);",
            schema::V5,
            "INSERT INTO agent_webhooks (address, owner, automation, trigger_id, sealed)
                VALUES ('w', 'o', 'r', 't', x'01');",
        ][..match version {
            1 => 0,
            2 => 1,
            4 => 3,
            _ => 5,
        }]
            .concat(),
    ))
    .unwrap();
}

#[tokio::test]
async fn an_older_index_keeps_its_sessions_and_takes_any_configured_agent() {
    for version in [1, 2, 4, 5] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.sqlite3");
        old_index(&path, version);
        let store = SqliteSessionStore::open_at(&path).unwrap();
        let old = store
            .get_session(&SessionId::new("old"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(old.provider, ProviderKind::Codex, "version {version}");
        assert_eq!(old.title.as_deref(), Some("Old"));
        assert!(!old.read_only);
        let mut session = record("new", "owner-a", 0);
        session.provider = ProviderKind::from_name("happier").unwrap();
        store.put_session(&session).await.unwrap();
        assert_eq!(store.get_session(&session.id).await.unwrap(), Some(session));

        // What agents offer has its table, and webhooks keep theirs.
        let store = store.with_sealer(Arc::new(TagSealer));
        let look = look("alice", "a", "opus");
        store.put_look(&look).await.unwrap();
        assert_eq!(store.looks().await.unwrap(), [look], "version {version}");
        let webhooks = store.run(|db| {
            let count = "SELECT count(*) FROM agent_webhooks";
            Ok(db.query_row(count, [], |row| row.get::<_, i64>(0))?)
        });
        assert_eq!(webhooks.await.unwrap(), i64::from(version == 5));
    }
}

/// The chat stays with its agent, so what is known of it stays too, and an index
/// of an earlier build is no exception.
#[tokio::test]
async fn an_agent_session_that_only_read_is_known_after_its_row_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite3");
    let store = SqliteSessionStore::open_at(&path).unwrap();
    for (id, agent, read_only) in [
        ("a", Some("reads"), true),
        ("b", Some("writes"), false),
        ("c", None, true),
        ("d", Some("earlier"), true),
    ] {
        let mut session = record(id, "jake", 0);
        session.provider_session_id = agent.map(str::to_owned);
        session.read_only = read_only;
        store.put_session(&session).await.unwrap();
    }
    store.delete_session(&SessionId::new("a")).await.unwrap();
    store.delete_session(&SessionId::new("b")).await.unwrap();
    assert!(store.only_reads("reads").await.unwrap());
    assert!(store.only_reads("READS").await.unwrap());
    assert!(!store.only_reads("writes").await.unwrap());

    // As a build before this table left it.
    let old = Connection::open(&path).unwrap();
    old.execute_batch("DROP TABLE agent_read_only_sessions;")
        .unwrap();
    assert!(store.only_reads("earlier").await.is_err());
    let store = SqliteSessionStore::open_at(&path).unwrap();
    store.delete_session(&SessionId::new("d")).await.unwrap();
    assert!(store.only_reads("earlier").await.unwrap());
    assert!(!store.only_reads("writes").await.unwrap());

    // Such a build went on with one of them as if it could write.
    for (id, agent) in [("e", "earlier"), ("f", "writes")] {
        let mut session = record(id, "jake", 0);
        session.provider_session_id = Some(agent.to_owned());
        store.put_session(&session).await.unwrap();
    }
    let store = SqliteSessionStore::open_at(&path).unwrap();
    for (id, read_only) in [("e", true), ("f", false)] {
        let found = store.get_session(&SessionId::new(id)).await.unwrap();
        assert_eq!(found.unwrap().read_only, read_only, "{id}");
    }
}

/// The others are there, and an operator can find out which one is not.
#[tokio::test]
async fn one_damaged_row_does_not_hide_the_other_sessions() {
    let log = crate::test_log::TestLog::start();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite3");
    let store = SqliteSessionStore::open_at(&path).unwrap();
    for id in ["good", "bad", "invalid-time"] {
        store.put_session(&record(id, "jake", 0)).await.unwrap();
    }
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "UPDATE agent_sessions SET working_directories = '[' WHERE id = 'bad';
         UPDATE agent_sessions SET updated_at = 'unknown' WHERE id = 'invalid-time';",
    )
    .unwrap();
    let owner = OwnerId::new("jake");
    let listed = store.list_sessions(&owner).await.unwrap();
    let ids: Vec<&str> = listed.iter().map(|record| record.id.as_str()).collect();
    assert_eq!(ids, ["good"]);
    log.line(&["WARN", "session=bad", "damaged"]);
    log.line(&["WARN", "session=invalid-time", "damaged"]);
    assert_eq!(store.list_everyones().await.unwrap(), listed);
    db.execute("DROP TABLE agent_sessions", []).unwrap();
    assert!(store.list_sessions(&owner).await.is_err());
}

/// serde_json's own text quotes the value, and these are secrets.
#[tokio::test]
async fn extras_of_another_shape_are_not_quoted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite3");
    let store = SqliteSessionStore::open_at(&path)
        .unwrap()
        .with_sealer(Arc::new(TagSealer));
    let id = SessionId::new("s1");
    store.put_extras(&id, &extras()).await.unwrap();
    let odd = br#"{"archived":"made-up-secret"}"#;
    let aad = format!("{EXTRAS_AAD}s1");
    let sealed = TagSealer.seal(aad.as_bytes(), odd).unwrap();
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE agent_session_extras SET sealed = ?1", [sealed])
        .unwrap();
    let error = store.get_extras(&id).await.unwrap_err().to_string();
    assert!(error.contains("cannot be read"), "{error}");
    assert!(!error.contains("made-up-secret"), "{error}");
}

#[tokio::test]
async fn a_damaged_automation_does_not_take_the_others_with_it() {
    let log = crate::test_log::TestLog::start();
    let store = SqliteSessionStore::memory().unwrap();
    let definition = serde_json::from_value(serde_json::json!({
        "title": "T", "message": {"text": "go", "origin": {"kind": "automation"}},
        "session": {}, "enabled": true, "triggers": [],
    }))
    .unwrap();
    let record = crate::host::automations::AutomationRecord::create(
        OwnerId::new("owner-a"),
        "ahp-automation:/a".into(),
        definition,
        jiff::Timestamp::now(),
    )
    .unwrap();
    store.put_automation(&record).await.unwrap();
    let damage =
        "INSERT INTO agent_automations (owner, resource, record) VALUES ('o', 'r', '{\"secret');
        INSERT INTO agent_automation_runs (resource, owner, automation, over, state)
        VALUES ('x', 'o', 'r', 0, '{\"secret')";
    store
        .run(move |db| Ok(db.execute_batch(damage)?))
        .await
        .unwrap();
    // Here and not on the store's thread, whose lines the test cannot read.
    let (records, runs) = automations::load(&store.db.lock().unwrap()).unwrap();
    assert_eq!(records, [record]);
    assert_eq!(runs, []);
    log.line(&["ERROR", "resource=r", "create it again"]);
    log.line(&["ERROR", "resource=x", "run its automation again"]);
    assert!(!log.text().contains("secret"), "{}", log.text());
}

/// Chats added in one go: those the index has already are left out, whoever has
/// them, and what a session keeps comes with it.
#[tokio::test]
async fn adds_many_sessions_once() {
    let store = SqliteSessionStore::memory()
        .unwrap()
        .with_sealer(Arc::new(TagSealer));
    store.put_session(&record("s1", "bob", 0)).await.unwrap();
    let of = |id: &str, agent: &str| SessionRecord {
        provider_session_id: Some(agent.into()),
        ..record(id, "alice", 0)
    };
    let archived = SessionExtras {
        archived: true,
        ..SessionExtras::default()
    };
    let added = store
        .add_sessions(vec![
            (of("s2", "adapter-1"), SessionExtras::default()),
            (of("s3", "adapter-3"), archived.clone()),
            (of("s4", "adapter-3"), SessionExtras::default()),
            (
                SessionRecord {
                    read_only: true,
                    ..of("s5", "adapter-5")
                },
                SessionExtras::default(),
            ),
        ])
        .await
        .unwrap();
    let wanted = ["s3", "s5"].map(SessionId::new);
    assert_eq!(added, wanted.iter().cloned().collect());
    let mut all = store.get_all_extras(wanted.to_vec()).await.into_iter();
    assert_eq!(all.next().unwrap().unwrap(), archived);
    assert_eq!(all.next().unwrap().unwrap(), SessionExtras::default());
    store.delete_session(&SessionId::new("s5")).await.unwrap();
    assert!(store.only_reads("adapter-5").await.unwrap());
}

/// Looking an agent's session up does not read the whole index, also in a file
/// that an older Labby made.
#[test]
fn an_agent_session_is_found_through_an_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite3");
    drop(SqliteSessionStore::open_at(&path).unwrap());
    let db = Connection::open(&path).unwrap();
    db.execute_batch("DROP INDEX agent_sessions_agent").unwrap();
    drop(SqliteSessionStore::open_at(&path).unwrap());
    // A plan is made from the schema that the connection read last.
    let db = Connection::open(&path).unwrap();
    let plan: String = db
        .query_row(
            "EXPLAIN QUERY PLAN SELECT id FROM agent_sessions \
             WHERE provider = ?1 AND provider_session_id = ?2",
            ["claude", "a"],
            |row| row.get(3),
        )
        .unwrap();
    assert!(plan.contains("agent_sessions_agent"), "{plan}");
}

#[tokio::test]
async fn failed_session_deletion_preserves_extras_and_owner_history() {
    let store = SqliteSessionStore::memory()
        .unwrap()
        .with_sealer(Arc::new(TagSealer));
    let session = record("s1", "a", 0);
    store.put_session(&session).await.unwrap();
    store.put_extras(&session.id, &extras()).await.unwrap();
    store
        .db
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_delete BEFORE DELETE ON agent_sessions
         BEGIN SELECT RAISE(ABORT, 'cannot delete'); END;",
        )
        .unwrap();

    assert!(store.delete_session(&session.id).await.is_err());
    assert_eq!(store.get_extras(&session.id).await.unwrap(), extras());
    assert_eq!(
        store
            .former_owner(ProviderKind::Codex, "adapter-1")
            .await
            .unwrap(),
        None
    );
    assert_eq!(store.get_session(&session.id).await.unwrap(), Some(session));
}

#[tokio::test]
async fn observed_automation_load_does_not_claim_complete_history_from_omitted_rows() {
    let store = SqliteSessionStore::memory().unwrap();
    let (_, _, incomplete) = store.load_automations_observed().await.unwrap();
    assert!(!incomplete);
    store
        .run(|db| {
            Ok(db.execute_batch(
                "INSERT INTO agent_automation_runs (resource, owner, automation, over, state)
         VALUES ('dedup-tombstone', 'fixture', 'a', 1, NULL)",
            )?)
        })
        .await
        .unwrap();
    let (_, runs, incomplete) = store.load_automations_observed().await.unwrap();
    assert!(runs.is_empty() && incomplete);

    let store = SqliteSessionStore::memory().unwrap();
    store
        .run(|db| {
            Ok(db.execute_batch(
                "INSERT INTO agent_automation_runs (resource, owner, automation, over, state)
         VALUES ('unreadable', 'fixture', 'a', 0, 'not-json')",
            )?)
        })
        .await
        .unwrap();
    let (_, runs, incomplete) = store.load_automations_observed().await.unwrap();
    assert!(runs.is_empty() && incomplete);
}

fn look(owner: &str, account: &str, model: &str) -> KeptLook {
    KeptLook {
        owner: OwnerId::new(owner),
        provider: ProviderKind::Claude,
        account: AccountId::new(account),
        looked: crate::Looked {
            offers: Some(serde_json::json!({"configOptions": [{"id": model}]})),
            agent: serde_json::json!({"version": "1"}),
        },
        at: "2026-12-25T12:00:00Z".parse().unwrap(),
    }
}

#[tokio::test]
async fn looks_are_kept_sealed_for_their_owner_and_account() {
    let store = SqliteSessionStore::memory()
        .unwrap()
        .with_sealer(Arc::new(TagSealer));
    let (alice, bob) = (look("alice", "a", "opus"), look("bob", "a", "haiku"));
    for one in [&look("alice", "a", "older"), &alice, &bob] {
        store.put_look(one).await.unwrap();
    }
    let mut kept = store.looks().await.unwrap();
    kept.sort_by_key(|one| one.owner.to_string());
    assert_eq!(kept, [alice, bob.clone()]);

    // A row that was given to someone else does not open.
    let moved = "UPDATE agent_looks SET owner = 'eve' WHERE owner = 'alice'";
    let done = store.run(move |db| Ok(db.execute(moved, [])?)).await;
    assert_eq!(done.unwrap(), 1);
    assert_eq!(store.looks().await.unwrap(), [bob.clone()]);
    // Nor does it stay, so that it is told of once.
    let rows = store.run(|db| {
        Ok(db.query_row("SELECT count(*) FROM agent_looks", [], |row| {
            row.get::<_, i64>(0)
        })?)
    });
    assert_eq!(rows.await.unwrap(), 1);
    store
        .delete_look(&bob.owner, bob.provider, &bob.account)
        .await
        .unwrap();
    assert_eq!(store.looks().await.unwrap(), []);
}

#[tokio::test]
async fn a_store_without_a_sealer_keeps_no_looks() {
    let store = SqliteSessionStore::memory().unwrap();
    store.put_look(&look("alice", "a", "opus")).await.unwrap();
    let rows = store.run(|db| {
        Ok(db.query_row("SELECT count(*) FROM agent_looks", [], |row| {
            row.get::<_, i64>(0)
        })?)
    });
    assert_eq!(rows.await.unwrap(), 0);
}

#[test]
fn an_index_of_a_newer_labby_says_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite3");
    drop(SqliteSessionStore::open_at(&path).unwrap());
    let db = Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", 99).unwrap();
    drop(db);
    let error = SqliteSessionStore::open_at(&path).err().unwrap();
    let error = error.to_string();
    for part in [
        "agent-host/sessions.sqlite3",
        "version 99",
        "install the newer Labby",
        "move the file aside",
    ] {
        assert!(error.contains(part), "{part}: {error}");
    }
}
