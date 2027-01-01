use super::*;

fn skill(checkout: &Path, path: &str) {
    let dir = checkout.join(path);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), "x").unwrap();
}

fn file(checkout: &Path, path: &str, body: &str) {
    let path = checkout.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// Every folder found, `+` marking an extra one.
fn found(checkout: &Path, path: Option<&str>) -> Vec<String> {
    skill_folders(checkout, "team", path)
        .expect("folders")
        .into_iter()
        .map(|root| {
            let mark = if root.extra { "+" } else { "" };
            format!("{mark}{}", root.folder)
        })
        .collect()
}

fn checkout(skills: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for path in skills {
        skill(dir.path(), path);
    }
    dir
}

#[test]
fn checks_every_known_place_in_the_documented_order() {
    let dir = checkout(&[
        "tool-plugin/skills/a",
        "plugins/two/.apm/skills/a",
        "plugins/two/skills/a",
        "plugins/one/skills/a",
        "dist/plugins/one/skills/a",
        "plugin/skills/a",
        "listed/place/skills/a",
        ".zed/skills/a",
        ".agent/skills/a",
        ".claude/skills/a",
        ".agents/skills/a",
        "skills/writing/a",
        "skills/.curated/a",
        "skills/a",
        // Not skill folders: a skill's own subfolder, fixtures, and docs.
        "skills/a/nested/b",
        "tests/fixtures/.claude/skills/b",
        "docs/skills/b",
        "top-level",
    ]);
    file(
        dir.path(),
        ".claude-plugin/marketplace.json",
        r#"{"plugins":[{"source":"./listed/place"}]}"#,
    );
    let expected = [
        "skills",
        "+skills/.curated",
        "+skills/writing",
        "+listed/place/skills",
        "+plugin/skills",
        "+dist/plugins/one/skills",
        "+plugins/one/skills",
        "+plugins/two/skills",
        "+plugins/two/.apm/skills",
        "+.agents/skills",
        "+.claude/skills",
        "+.agent/skills",
        "+.zed/skills",
        "+tool-plugin/skills",
    ];
    assert_eq!(found(dir.path(), None), expected);
    assert_eq!(found(dir.path(), None), expected, "stable between scans");
}

#[test]
fn a_configured_path_is_the_only_folder() {
    let dir = checkout(&["skills/a", ".claude/skills/a", "top-level"]);
    assert_eq!(found(dir.path(), Some("skills")), ["skills"]);
    assert_eq!(
        found(dir.path(), Some(".claude/skills/")),
        [".claude/skills"]
    );
    assert_eq!(found(dir.path(), Some("")), ["."]);
    assert_eq!(skill_folders(dir.path(), "team", Some("absent")), None);
}

#[test]
fn top_level_skills_are_used_only_without_a_skills_folder() {
    let dir = checkout(&["one", "two", ".claude/skills/three"]);
    assert_eq!(found(dir.path(), None), [".", "+.claude/skills"]);
    std::fs::create_dir(dir.path().join("skills")).unwrap();
    // An empty `skills/` still means the top level is not one, as before.
    assert_eq!(found(dir.path(), None), [".claude/skills"]);
    let empty = checkout(&[]);
    assert_eq!(found(empty.path(), None), ["."]);
}

/// A marketplace that keeps each plugin twice, as source and built, lists some
/// plugins of other repositories, and links two skills into the tool folders.
#[test]
fn a_marketplace_comes_in_whole_with_the_built_plugins_first() {
    let dir = checkout(&[
        "dist/plugins/alpha/skills/a-one",
        "dist/plugins/beta/skills/b-one",
        "dist/plugins/beta/skills/b-two",
        "plugins/alpha/.apm/skills/a-one",
        "plugins/beta/.apm/skills/b-one",
        "plugins/beta/.apm/skills/b-two",
        "plugins/unlisted/.apm/skills/new",
    ]);
    for tool in [".agents", ".claude"] {
        std::fs::create_dir_all(dir.path().join(tool).join("skills")).unwrap();
        std::os::unix::fs::symlink(
            "../../plugins/beta/.apm/skills/b-one",
            dir.path().join(tool).join("skills/b-one"),
        )
        .unwrap();
    }
    file(
        dir.path(),
        ".claude-plugin/marketplace.json",
        r#"{"plugins":[
            {"name":"beta","source":"./dist/plugins/beta"},
            {"name":"far","source":{"source":"url","url":"https://example.invalid/far.git"}},
            {"name":"alpha","source":"./dist/plugins/alpha"}
        ]}"#,
    );
    // With no `skills/` of its own, every plugin is a main folder.
    assert_eq!(
        found(dir.path(), None),
        [
            "dist/plugins/beta/skills",
            "dist/plugins/alpha/skills",
            "plugins/alpha/.apm/skills",
            "plugins/beta/.apm/skills",
            "plugins/unlisted/.apm/skills",
        ]
    );
}

#[test]
fn a_manifest_can_name_single_skills() {
    let dir = checkout(&["extras/wanted", "extras/unlisted", "kit/both", "kit/more"]);
    file(
        dir.path(),
        ".claude-plugin/marketplace.json",
        r#"{"plugins":[{"source":"./","skills":[
            "./extras/wanted", "./kit/both", "./kit", "./absent", "../outside"
        ]}]}"#,
    );
    let folders = skill_folders(dir.path(), "team", None).unwrap();
    assert_eq!(found(dir.path(), None), ["extras", "kit"]);
    assert!(folders[0].offers("wanted") && !folders[0].offers("unlisted"));
    assert!(folders[1].offers("both") && folders[1].offers("more"));
}

#[test]
fn links_never_lead_out_of_the_checkout() {
    let outside = checkout(&["skills/secret", "plugin/skills/secret"]);
    let dir = checkout(&[".claude/skills/real"]);
    for (target, link) in [
        ("skills", "skills"),
        ("plugin", "plugin"),
        ("skills", ".claude/skills/linked"),
        ("skills", "listed"),
    ] {
        std::os::unix::fs::symlink(outside.path().join(target), dir.path().join(link)).unwrap();
    }
    file(
        dir.path(),
        ".claude-plugin/plugin.json",
        r#"{"skills":["./listed","./listed/secret","./.claude/skills/linked/secret"]}"#,
    );
    let folders = skill_folders(dir.path(), "team", None).unwrap();
    assert_eq!(found(dir.path(), None), [".claude/skills"]);
    assert_eq!(skill_dirs(&folders[0].path), ["real"]);
}

#[test]
fn a_repository_cannot_make_the_scan_unbounded() {
    let dir = checkout(&[]);
    for plugin in 0..MAX_FOLDERS + 5 {
        skill(dir.path(), &format!("plugins/p{plugin}/skills/s{plugin}"));
    }
    assert_eq!(found(dir.path(), None).len(), MAX_FOLDERS);
}
