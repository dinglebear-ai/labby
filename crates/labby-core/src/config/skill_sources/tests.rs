use super::*;

fn source(name: &str, url: &str) -> GitSkillSourceConfig {
    GitSkillSourceConfig {
        name: name.into(),
        url: url.into(),
        git_ref: None,
        root: None,
        path: None,
        interval_secs: None,
        expose_skills: None,
        expose_agents: None,
        disabled_skills: BTreeSet::new(),
        only_skills: None,
    }
}

fn check(sources: Vec<GitSkillSourceConfig>) -> Result<(), String> {
    SkillsPreferences { sources }.validate()
}

#[test]
fn parses_the_documented_table() {
    let parsed: SkillsPreferences = toml::from_str(
        r#"
            [[sources]]
            name = "team"
            url = "https://github.com/acme/agent-skills.git"
            ref = "main"
            path = "skills"
            interval_secs = 120
            "#,
    )
    .unwrap();
    assert_eq!(parsed.sources[0].git_ref.as_deref(), Some("main"));
    assert_eq!(parsed.sources[0].interval_secs(), 120);
    parsed.validate().unwrap();
}

#[test]
fn accepts_common_remote_forms() {
    for url in [
        "https://github.com/acme/skills.git",
        "ssh://git@github.com/acme/skills.git",
        "git@github.com:acme/skills.git",
        "/srv/git/skills",
    ] {
        check(vec![source("ok", url)]).unwrap_or_else(|e| panic!("{url}: {e}"));
    }
}

#[test]
fn rejects_option_injection_helpers_traversal_and_duplicates() {
    assert!(check(vec![source("a", "--upload-pack=touch /tmp/x")]).is_err());
    assert!(check(vec![source("a", "ext::sh -c touch% /tmp/x")]).is_err());
    assert!(check(vec![source("a", "fd::17")]).is_err());
    assert!(check(vec![source("A", "https://x/y")]).is_err());
    assert!(check(vec![source("../a", "https://x/y")]).is_err());
    assert!(check(vec![source("a", "https://x/y"), source("a", "https://x/z")]).is_err());
    let mut bad_ref = source("a", "https://x/y");
    bad_ref.git_ref = Some("--output=/tmp/x".into());
    assert!(check(vec![bad_ref]).is_err());
    let mut bad_path = source("a", "https://x/y");
    bad_path.path = Some("../../etc".into());
    assert!(check(vec![bad_path]).is_err());
    let mut drive = source("a", "https://x/y");
    drive.path = Some("C:private-skills".into());
    assert!(check(vec![drive]).is_err());
    let mut bad_root = source("a", "https://x/y");
    bad_root.root = Some("plugins/../..".into());
    assert!(check(vec![bad_root]).is_err());
    let mut fast = source("a", "https://x/y");
    fast.interval_secs = Some(1);
    assert!(check(vec![fast]).is_err());
    for (pattern, good) in [
        ("*", true),
        ("review-kit:*", true),
        ("", false),
        (":x", false),
        ("a:b:c", false),
        ("a\nb", false),
    ] {
        let mut exposed = source("a", "https://x/y");
        exposed.expose_agents = Some(vec![pattern.into()]);
        assert_eq!(check(vec![exposed.clone()]).is_ok(), good, "{pattern:?}");
        exposed.expose_skills = exposed.expose_agents.take();
        assert_eq!(check(vec![exposed]).is_ok(), good, "{pattern:?}");
    }
}
