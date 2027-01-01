use serde_json::json;

use super::*;

#[test]
fn agents_are_not_shown_skills_that_are_off() {
    let skill = |on: Option<bool>| match on {
        Some(on) => json!({"kind": "skill", "added": {"on": on, "name": "team"}}),
        None => json!({"kind": "skill"}),
    };
    let server = json!({"kind": "server", "added": {"on": false, "name": "x"}});
    let mut result = json!({"items": [skill(Some(true)), skill(Some(false)), skill(None), server]});
    hide_what_is_off(&mut result);
    assert_eq!(result["items"].as_array().unwrap().len(), 3);
}

#[test]
fn a_repository_can_be_named_the_way_people_do() {
    let full = "https://github.com/acme/kit.git";
    for typed in [
        "acme/kit",
        " https://github.com/acme/kit/ ",
        "https://github.com/acme/kit/tree/main/x",
        full,
    ] {
        assert_eq!(address(typed), full, "{typed}");
    }
    assert_eq!(
        address("https://git.example.com/a/b.git"),
        "https://git.example.com/a/b.git"
    );
    assert!(check(full, None).is_ok());
    for wrong in [
        "",
        "acme",
        "--upload-pack=x",
        "ext::sh -c id",
        "file:///etc",
    ] {
        assert!(check(&address(wrong), None).is_err(), "{wrong}");
    }
}

#[tokio::test]
async fn what_is_asked_wrongly_is_refused_without_quoting_it() {
    for (action, params, kind) in [
        (
            "discover.search",
            json!({"query": "x", "source": "moon"}),
            "invalid_param",
        ),
        (
            "discover.search",
            json!({"query": "x".repeat(201)}),
            "invalid_param",
        ),
        ("discover.read", json!({}), "missing_param"),
        ("discover.read", json!({"id": "nonsense"}), "not_found"),
        (
            "discover.read",
            json!({"id": "skill:a/b/../c"}),
            "not_found",
        ),
        ("discover.read", json!({"id": "plugin:moon/x"}), "not_found"),
        (
            "discover.add",
            json!({"id": "server:a/b", "parts": ["x"]}),
            "invalid_param",
        ),
        ("discover.nope", json!({}), "unknown_action"),
    ] {
        let refused = dispatch(action, params.clone()).await.unwrap_err();
        assert_eq!(refused.kind(), kind, "{action} {params}");
    }
    let params = json!({"id": "server:a/b", "secret_values": {"KEY": ["s3cret"]}});
    let refused = dispatch("discover.add", params).await.unwrap_err();
    assert!(!refused.to_string().contains("s3cret"));
}
