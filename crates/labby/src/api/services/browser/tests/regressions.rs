use super::*;

#[test]
fn only_an_envelope_of_the_negotiated_version_is_answered_when_undecodable() {
    let reply = refuse_undecodable(
        r#"{"version":1,"request_id":"cut","type":"observe","page_title":"\ud83d"}"#,
        1,
    )
    .unwrap();
    assert_eq!(reply.version, 1);
    assert_eq!(reply.request_id.as_deref(), Some("cut"));
    for text in [
        "not json",
        "[]",
        r#"{"type":"observe"}"#,
        r#"{"version":2,"request_id":"other","type":"observe"}"#,
    ] {
        assert!(refuse_undecodable(text, 1).is_none(), "{text}");
    }
}
