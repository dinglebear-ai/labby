use super::*;

#[test]
fn native_conversion_keeps_metadata_and_uses_a_private_scope_for_future_hints() {
    for scope in [None, Some("public"), Some("private"), Some("future-scope")] {
        let mut value = serde_json::json!({"resultType":"complete","skills":[],"nextCursor":"page-2","ttlMs":42,"_meta":{"preserved":true}});
        if let Some(scope) = scope {
            value["cacheScope"] = serde_json::json!(scope);
        }
        let converted: rmcp::model::ListSkillsResult =
            native_skills_result(CustomResult::new(value)).unwrap();
        let converted = serde_json::to_value(converted).unwrap();
        assert_eq!(converted["_meta"]["preserved"], true);
        assert_eq!(converted["nextCursor"], "page-2");
        assert_eq!(converted["ttlMs"], 42);
        match scope {
            None => assert!(converted.get("cacheScope").is_none()),
            Some("public") => assert_eq!(converted["cacheScope"], "public"),
            _ => assert_eq!(converted["cacheScope"], "private"),
        }
    }
}

#[test]
fn hiding_bundled_skills_keeps_operator_and_upstream_skills() {
    let mut page = serde_json::json!({"skills":[
        {"uri":"skill://labby/using-labby/SKILL.md"},
        {"uri":"skill://labby/using-snippets/SKILL.md"},
        {"uri":"skill://labby/using-codemode/SKILL.md"},
        {"uri":"skill://labby/operator-notes/SKILL.md"},
        {"uri":"skill://depot/skill/acme/using-labby/SKILL.md"}
    ]});
    hide_bundled_skills(&mut page);
    let uris: Vec<&str> = page["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|skill| skill["uri"].as_str().unwrap())
        .collect();
    assert_eq!(
        uris,
        [
            "skill://labby/operator-notes/SKILL.md",
            "skill://depot/skill/acme/using-labby/SKILL.md"
        ]
    );
    assert!(!crate::skills::is_bundled_skill_uri(
        "skill://labby/using-labby/references/operator-cli.md"
    ));
}
