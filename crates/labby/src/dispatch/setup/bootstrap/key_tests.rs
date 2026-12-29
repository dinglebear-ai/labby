use super::*;

#[test]
fn never_replace_keys_for_unreadable_or_locked_stores() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    let db = dir.path().join("auth.db");
    assert!(locked_rows(Path::new(""), true).is_err());
    let original = "LABBY_AUTH_MODE=oauth\n";
    std::fs::write(&env, original).unwrap();
    std::fs::write(&db, "unreadable").unwrap();
    assert!(ensure_oauth_encryption_key_at(&env).is_err());
    assert!(locked_rows(&db, true).is_err());
    std::fs::write(&db, "").unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE upstream_oauth_credentials(id INTEGER);
        INSERT INTO upstream_oauth_credentials VALUES(1);
        CREATE TABLE refresh_token_replays(response TEXT, expires_at INTEGER);
        INSERT INTO refresh_token_replays VALUES('enc:old',0);",
    )
    .unwrap();
    assert!(locked_rows(&db, true).unwrap());
    assert!(!locked_rows(&db, false).unwrap());
    conn.execute_batch("UPDATE refresh_token_replays SET expires_at = unixepoch()+60")
        .unwrap();
    assert!(ensure_oauth_encryption_key_at(&env).is_err());
    assert_eq!(std::fs::read_to_string(&env).unwrap(), original);
}

#[test]
fn token_columns_block_creation_in_older_stores() {
    for (table, columns, values) in [
        (
            "google_provider_credentials",
            "access_token, refresh_token",
            "'enc:old', NULL",
        ),
        (
            "google_provider_credentials",
            "access_token, refresh_token",
            "NULL, 'enc2:old'",
        ),
        ("authorization_codes", "provider_refresh_token", "'enc:old'"),
        ("refresh_tokens", "provider_refresh_token", "'enc2:old'"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("auth.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE {table}({columns}); INSERT INTO {table} VALUES({values});"
        ))
        .unwrap();
        assert!(locked_rows(&db, false).unwrap());
        assert!(!locked_rows(&db, true).unwrap());
    }
}
