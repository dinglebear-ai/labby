use super::*;
use serde_json::json;

#[test]
fn agents_are_not_told_about_skills_that_are_off() {
    let mut result = json!({"sources": [
        {"name": "team", "skills": [
            {"name": "on", "agent_access": true},
            {"name": "off", "agent_access": false},
        ]},
        {"name": "empty", "skills": []},
    ]});
    hide_skills_that_are_off(&mut result);
    let left = result["sources"][0]["skills"].as_array().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["name"], "on");
}

#[tokio::test]
async fn a_switch_needs_every_parameter() {
    for params in [
        json!({"name": "team", "skill": "x"}),
        json!({"name": "team", "allowed": false}),
        json!({"name": "team", "skill": "x", "allowed": "no"}),
    ] {
        let refused = dispatch("skill_sources.set_agent_access", params).await;
        assert_eq!(refused.unwrap_err().kind(), "invalid_param");
    }
}
