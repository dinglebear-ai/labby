use serde_json::{Value, json};

use crate::StashChoice;

#[test]
fn the_stash_option_is_a_boolean_or_a_place() {
    let parse = |raw: Value| StashChoice::parse(Some(&raw));
    assert_eq!(StashChoice::parse(None).unwrap(), StashChoice::Unsaid);
    assert_eq!(parse(json!(false)).unwrap(), StashChoice::No);
    let yes = |folder: Option<&str>, expires_in_seconds| StashChoice::Yes {
        folder: folder.map(str::to_owned),
        expires_in_seconds,
    };
    assert_eq!(parse(json!(true)).unwrap(), yes(None, None));
    assert_eq!(parse(json!({})).unwrap(), yes(None, None));
    assert_eq!(
        parse(json!({"folder": "reports", "expires_in_seconds": 3600})).unwrap(),
        yes(Some("reports"), Some(3600))
    );
    for wrong in [
        json!("reports"),
        json!({"folder": 1}),
        json!({"expires_in_seconds": -1}),
        json!({"expires_in_seconds": "1h"}),
        json!({"Folder": "reports"}),
    ] {
        assert_eq!(
            parse(wrong.clone()).unwrap_err().kind(),
            "invalid_param",
            "{wrong}"
        );
    }
}
