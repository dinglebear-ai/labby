use super::PromptMenuItem;

#[test]
fn prompt_menu_entries_name_a_skill_or_a_snippet() {
    for (entry, item) in [
        ("skill:review-pr", PromptMenuItem::Skill("review-pr")),
        (" snippet: weekly ", PromptMenuItem::Snippet("weekly")),
        (
            "skill://team/review/SKILL.md",
            PromptMenuItem::SkillUri("skill://team/review/SKILL.md"),
        ),
    ] {
        assert_eq!(PromptMenuItem::parse(entry), Some(item), "{entry}");
    }
    for entry in [
        "",
        "review-pr",
        "skill:",
        "skill:two words",
        "snippet:a/b",
        "prompt:x",
        "skill://team/review/notes.md",
    ] {
        assert_eq!(PromptMenuItem::parse(entry), None, "{entry}");
    }
}
