use super::*;
use crate::sqlite::SqliteStore;

#[test]
fn a_store_that_does_not_exist_yet_holds_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("auth.db");
    assert_eq!(sign_in_overview(&path).unwrap(), SignInOverview::default());
    assert!(!path.exists(), "reading must not create the store");
}

#[tokio::test]
async fn names_owners_and_dates_are_told_without_a_token() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("auth.db");
    let store = SqliteStore::open(path.clone()).await.unwrap();
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "INSERT INTO upstream_oauth_credentials VALUES
               ('notes', 'gateway', 'client', '[\"read\"]', x'736563726574', x'00', 100, 200, 1),
               ('notes', 'person-1', 'client', 'not json', x'736563726574', x'00', 100, 200, 0);
             INSERT INTO google_provider_credentials
               (subject, email, refresh_token, generation, created_at, updated_at)
               VALUES ('g-1', 'Owner@Example.com', 'secret', 1, 5, 50);
             INSERT INTO allowed_users (email, added_by, created_at)
               VALUES ('owner@example.com', 'x', 1), ('new@example.com', 'x', 1);",
        )
        .unwrap();
    drop(store);

    let overview = sign_in_overview(&path).unwrap();
    assert_eq!(
        overview.upstream[0],
        StoredUpstreamSignIn {
            upstream: "notes".to_owned(),
            subject: "gateway".to_owned(),
            scopes: vec!["read".to_owned()],
            received_at: 100,
            expires_at: 200,
            renews: true,
        }
    );
    assert!(!overview.upstream[1].renews);
    assert!(overview.upstream[1].scopes.is_empty());
    assert_eq!(
        overview.google[0].email.as_deref(),
        Some("Owner@Example.com")
    );
    assert_eq!(
        overview.people,
        [
            StoredPerson {
                email: "owner@example.com".to_owned(),
                last_signed_in: Some(50),
            },
            StoredPerson {
                email: "new@example.com".to_owned(),
                last_signed_in: None,
            },
        ]
    );
    assert!(!format!("{overview:?}").contains("secret"));
}
