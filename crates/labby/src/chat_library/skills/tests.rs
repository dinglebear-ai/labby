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

#[test]
fn listing_a_skill_does_not_load_inline_claude_hooks() {
    let home = tempfile::tempdir().unwrap();
    let text = b"---\nname: brief\ndescription: Write a brief\nhooks: {Stop: []}\n---\nMake notes.";
    let uri = first_party_skill_uri("brief", "SKILL.md");
    let skill = SharedSkill {
        name: "brief".into(),
        description: "Write a brief".into(),
        uri: uri.clone(),
        files: std::sync::Arc::new(std::collections::BTreeMap::from([(uri, text.to_vec())])),
    };
    let folder = put_away(home.path(), &[skill]).unwrap();
    let claude = std::fs::read_to_string(folder.join("claude/skills/brief/SKILL.md")).unwrap();
    assert!(!claude.contains("hooks"));
    assert!(claude.ends_with("Make notes."));
    assert_eq!(
        std::fs::read(folder.join("codex/.agents/skills/brief/SKILL.md")).unwrap(),
        text
    );
}
