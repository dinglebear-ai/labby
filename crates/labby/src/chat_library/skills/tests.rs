use crate::skills::providers::FirstPartySkillProviders;

use super::*;

#[test]
fn both_agents_get_every_file_once_per_version() {
    let home = tempfile::tempdir().unwrap();
    // The skills that Labby brings itself, as a chat gets them.
    let skills = FirstPartySkillProviders::from_local_skills([]).shared_skills();
    assert!(skills.iter().any(|skill| skill.files.len() > 1));
    let folder = put_away(home.path(), &skills).unwrap();
    for skill in &skills {
        for root in ["claude/skills", "codex/.agents/skills"] {
            for (uri, bytes) in skill.files.iter() {
                let path = uri.strip_prefix("skill://labby/").unwrap();
                let file = folder.join(root).join(path);
                assert_eq!(&std::fs::read(&file).unwrap(), bytes, "{path}");
            }
        }
    }
    assert!(folder.join("claude/.claude-plugin/plugin.json").exists());
    assert_eq!(put_away(home.path(), &skills).unwrap(), folder);
    assert_ne!(put_away(home.path(), &skills[1..]).unwrap(), folder);
}

#[test]
fn the_line_searches_the_way_code_mode_takes_it() {
    // `kind` or a bare string would be ignored without an error.
    assert!(SEARCH_FIRST.contains(r#"kinds: ["skill"]"#));
    assert!(SEARCH_FIRST.contains("codemode.readSkill(uri)"));
}
