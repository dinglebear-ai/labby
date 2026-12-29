use super::*;

fn proof(db: &Connection) -> (bool, bool) {
    db.query_row(
        "SELECT legacy_unknown,escaped_unknown FROM agent_event_delivery_proof WHERE id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

#[test]
fn fresh_and_pre_webhook_baselines_are_clean_but_empty_v5_is_not() {
    for version in [0, 1, 5] {
        let mut db = Connection::open_in_memory().unwrap();
        if version > 0 {
            db.execute_batch(V1).unwrap();
            if version == 5 {
                db.execute_batch(ADD_EVENTS).unwrap();
                db.execute_batch(ADD_MESSAGES).unwrap();
                db.execute_batch(ADD_CONVERSATION_OWNER).unwrap();
                db.execute_batch(ADD_EVENT_LOG).unwrap();
            }
            db.pragma_update(None, "application_id", APPLICATION_ID)
                .unwrap();
            db.pragma_update(None, "user_version", version).unwrap();
        }
        migrate(&mut db).unwrap();
        assert_eq!(proof(&db), (version >= 2, false));
        migrate(&mut db).unwrap();
        assert_eq!(proof(&db), (version >= 2, false));
    }
}

#[test]
fn missing_proof_singleton_fails_schema_reopen() {
    let mut db = Connection::open_in_memory().unwrap();
    migrate(&mut db).unwrap();
    db.execute("DELETE FROM agent_event_delivery_proof WHERE id=1", [])
        .unwrap();
    assert!(migrate(&mut db).is_err());
}
