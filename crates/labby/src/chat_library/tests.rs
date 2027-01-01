use super::*;

#[test]
fn patterns_pick_by_name_and_by_plugin() {
    let picks = |pattern: &str| picks(&[pattern.to_owned()], "review-kit", "security-reviewer");
    for yes in [
        "*",
        "security-reviewer",
        "security-*",
        "*-reviewer",
        "*urity*view*",
        "review-kit:*",
        "review-*:security-reviewer",
        "**",
    ] {
        assert!(picks(yes), "{yes}");
    }
    for no in [
        "",
        "security",
        "other:*",
        "review-kit:tidy",
        "review-kit",
        "*r-reviewer*x",
        "security-reviewer*r",
    ] {
        assert!(!picks(no), "{no}");
    }
    assert!(!super::picks(&[], "review-kit", "security-reviewer"));
}
