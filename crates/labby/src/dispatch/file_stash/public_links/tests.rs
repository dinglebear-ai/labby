use super::*;

#[test]
fn a_slug_is_plain_and_lowercase() {
    assert_eq!(normalize_slug(" Q4-Plan ").unwrap(), "q4-plan");
    for refused in [
        "ab",
        "-ab",
        "ab-",
        "a b",
        "a/b",
        "a..b",
        "ä-b",
        "a%2fb",
        &"a".repeat(65),
    ] {
        assert!(normalize_slug(refused).is_err(), "{refused}");
    }
    let random = random_slug().unwrap();
    assert_eq!(normalize_slug(&random).unwrap(), random);
}

#[test]
fn domains_are_exact_and_never_an_empty_limit() {
    let read = |value: Value| domains(&serde_json::json!({ "email_domains": value }));
    assert_eq!(
        read(serde_json::json!([
            "Corp.example",
            "@corp.example",
            "b.example"
        ]))
        .unwrap(),
        ["corp.example", "b.example"]
    );
    for refused in [
        serde_json::json!([]),
        serde_json::json!("corp.example"),
        serde_json::json!(["*.corp.example"]),
        serde_json::json!(["corp"]),
        serde_json::json!([1]),
    ] {
        assert!(read(refused.clone()).is_err(), "{refused}");
    }
    assert_eq!(read(Value::Null).unwrap(), Vec::<String>::new());
}

#[tokio::test]
async fn a_password_is_kept_only_as_a_salted_hash() {
    let hash = passwords::hash("open sesame".into()).await.unwrap();
    assert!(!hash.contains("sesame"));
    assert_ne!(hash, passwords::hash("open sesame".into()).await.unwrap());
    let matches = |given: &str| passwords::matches(given.into(), hash.clone());
    assert!(matches("open sesame").await.unwrap());
    assert!(!matches("open sesame ").await.unwrap());
    assert!(!matches("").await.unwrap());
    assert!(
        passwords::matches("x".into(), "plain".into())
            .await
            .is_err()
    );
}
