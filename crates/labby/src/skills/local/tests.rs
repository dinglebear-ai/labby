use super::*;
use std::fs;

fn write(root: &Path, relative: &str, body: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, body).expect("write");
}

fn valid_skill_md(name: &str) -> String {
    format!("---\nname: {name}\ndescription: an operator skill\n---\n\n# Body\n")
}

fn load_test_skill(name: &str, dir: &Path) -> Result<LocalSkill, SkillLoadError> {
    load_skill(name, dir, &mut LocalLoadCounters::default(), None, &|_| {})
}

#[test]
fn loads_a_well_formed_skill_and_digests_what_it_serves() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("my-skill");
    write(&dir, "SKILL.md", &valid_skill_md("my-skill"));
    write(&dir, "references/notes.md", "notes body");

    let skill = load_test_skill("my-skill", &dir).expect("loads");
    let resources = skill.entry.resources.as_ref().expect("manifest");
    assert_eq!(resources.len(), 2);
    // Every published digest matches the bytes that will be served — the
    // property a conforming client checks on every read.
    for resource in resources {
        let body = skill.files.get(&resource.uri).expect("served bytes");
        let digest = labby_runtime::skills::parse_digest(&resource.digest).expect("valid digest");
        assert!(digest.matches(body));
    }
    assert!(resources.iter().any(|r| r.uri == skill.entry.uri));
}

#[test]
fn a_binary_file_is_served_as_it_is_and_only_skill_md_has_to_be_text() {
    let font = [0x77, 0x4f, 0x46, 0x32, 0x00, 0xff, 0xfe];
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("fonts");
    write(&dir, "SKILL.md", &valid_skill_md("fonts"));
    fs::create_dir_all(dir.join("assets")).expect("assets");
    fs::write(dir.join("assets/inter.woff2"), font).expect("font");

    let skill = load_test_skill("fonts", &dir).expect("loads");
    let (uri, bytes) = skill
        .files
        .iter()
        .find(|(uri, _)| uri.ends_with("/assets/inter.woff2"))
        .expect("the font is served");
    assert_eq!(bytes, &font);
    let resources = skill.entry.resources.as_ref().expect("manifest");
    let listed = resources.iter().find(|r| &r.uri == uri).expect("listed");
    assert_eq!(listed.size, font.len() as u64);

    fs::write(dir.join("SKILL.md"), font).expect("broken SKILL.md");
    let error = load_test_skill("fonts", &dir).expect_err("SKILL.md must be text");
    assert!(
        matches!(&error, SkillLoadError::Invalid(reason) if reason.ends_with("SKILL.md is not valid UTF-8")),
        "{error:?}"
    );
}

#[test]
fn a_symlink_anywhere_in_the_skill_refuses_the_whole_skill() {
    // A link could point outside the root and its target would then be
    // served as Labby's own first-party content.
    #[cfg(unix)]
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("linky");
        write(&dir, "SKILL.md", &valid_skill_md("linky"));
        let outside = temp.path().join("secret.txt");
        fs::write(&outside, "secret").expect("write");
        std::os::unix::fs::symlink(&outside, dir.join("leak.md")).expect("symlink");

        let error = load_test_skill("linky", &dir).expect_err("refused");
        assert!(matches!(error, SkillLoadError::Invalid(reason) if reason.contains("symlink")));
    }
}

#[test]
fn a_directory_name_that_disagrees_with_frontmatter_is_refused() {
    // The SEP makes the name recoverable from the URI; a mismatch would
    // make that recovery a lie.
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("stated-name");
    write(&dir, "SKILL.md", &valid_skill_md("different-name"));
    assert!(load_test_skill("stated-name", &dir).is_err());
}

#[test]
fn a_skill_without_skill_md_is_refused() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("empty");
    write(&dir, "README.md", "not a skill");
    let error = load_test_skill("empty", &dir).expect_err("refused");
    assert!(matches!(error, SkillLoadError::Invalid(reason) if reason.contains("SKILL.md")));
}

#[test]
fn an_oversized_file_refuses_the_skill() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("big");
    write(&dir, "SKILL.md", &valid_skill_md("big"));
    write(
        &dir,
        "huge.md",
        &"x".repeat((MAX_LOCAL_SKILL_FILE_BYTES + 1) as usize),
    );
    let error = load_test_skill("big", &dir).expect_err("refused");
    assert!(matches!(error, SkillLoadError::Invalid(reason) if reason.contains("exceeds")));
}

#[test]
fn too_many_files_refuses_the_skill() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("many");
    write(&dir, "SKILL.md", &valid_skill_md("many"));
    for index in 0..=limits::MAX_RESOURCES_PER_SKILL {
        write(&dir, &format!("f{index}.md"), "x");
    }
    let error = load_test_skill("many", &dir).expect_err("refused");
    assert!(matches!(error, SkillLoadError::Invalid(reason) if reason.contains("cap")));
}

#[test]
fn an_absent_root_is_the_normal_case_and_yields_nothing() {
    // Most deployments have no operator skills; that must not warn or fail.
    let missing = Path::new("/nonexistent-labby-skills-root");
    let mut out = Vec::new();
    assert!(
        collect_files(
            missing,
            missing,
            &mut out,
            &mut LocalLoadCounters::default()
        )
        .is_err()
    );
    assert!(out.is_empty());
    let loaded = load_local_skills_bounded(missing, None).expect("missing root is normal");
    assert!(loaded.skills.is_empty());
    assert_eq!(loaded.rejections, Vec::<LocalSkillRejection>::new());
}

#[test]
fn an_unscannable_root_is_reported_instead_of_looking_empty() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("not-a-directory");
    fs::write(&root, "not a directory").expect("write root file");
    let loaded = load_local_skills_bounded(&root, None).expect("load result");

    assert!(loaded.skills.is_empty());
    assert_eq!(loaded.rejections.len(), 1);
    assert_eq!(loaded.rejections[0].skill, "<root>");
    assert!(loaded.rejections[0].reason.contains("cannot scan"));
}

#[test]
fn aggregate_cap_plus_one_is_rejected_before_any_file_is_read() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("bounded");
    let manifest = valid_skill_md("bounded");
    write(&dir, "SKILL.md", &manifest);
    let limits = LocalLoadLimits {
        active_skills: 1,
        aggregate_bytes: manifest.len() - 1,
        per_skill_bytes: usize::MAX,
        total_resources: 1,
        live_candidate_bytes: usize::MAX,
        bundled_skills: 0,
        bundled_bytes: 0,
        bundled_resources: 0,
    };
    let rejection = load_local_skills_bounded(temp.path(), Some(limits)).unwrap_err();
    assert_eq!(rejection.kind, "aggregate_bytes");
    assert_eq!(rejection.actual, rejection.limit + 1);
    assert_eq!(rejection.counters.files_scanned, 1);
    assert_eq!(rejection.counters.files_read, 0);
    assert_eq!(rejection.counters.bytes_read, 0);
}

#[cfg(unix)]
#[test]
fn changed_directory_after_scan_is_rejected_before_read() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("skills");
    let dir = root.join("racy");
    write(&dir, "SKILL.md", &valid_skill_md("racy"));
    let loaded = load_local_skills_bounded_with_hook(&root, None, &|path| {
        fs::rename(path, temp.path().join("old")).unwrap();
        write(path, "SKILL.md", &valid_skill_md("racy"));
    })
    .unwrap();
    assert!(loaded.skills.is_empty());
    assert_eq!(loaded.rejections.len(), 1);
    assert_eq!(loaded.counters.bytes_read, 0);
}

#[test]
fn file_growth_after_stat_is_bounded_and_rejected() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("racy");
    let manifest = valid_skill_md("racy");
    write(&dir, "SKILL.md", &manifest);
    let limits = LocalLoadLimits {
        active_skills: 1,
        aggregate_bytes: manifest.len(),
        per_skill_bytes: usize::MAX,
        total_resources: 1,
        live_candidate_bytes: usize::MAX,
        bundled_skills: 0,
        bundled_bytes: 0,
        bundled_resources: 0,
    };
    let replacement = format!("{manifest}x");
    let rejection = load_local_skills_bounded_with_hook(temp.path(), Some(limits), &|skill_dir| {
        fs::write(skill_dir.join("SKILL.md"), &replacement).expect("replace")
    })
    .unwrap_err();
    assert_eq!(rejection.kind, "aggregate_bytes");
    assert_eq!(rejection.counters.files_read, 1);
    assert_eq!(rejection.counters.bytes_read, manifest.len() + 1);
}

#[test]
fn real_loader_accepts_caps_and_rejects_cap_plus_one_for_each_budget() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("boundary");
    let manifest = valid_skill_md("boundary");
    write(&dir, "SKILL.md", &manifest);
    let base = LocalLoadLimits {
        active_skills: 1,
        aggregate_bytes: manifest.len(),
        per_skill_bytes: manifest.len(),
        total_resources: 1,
        live_candidate_bytes: manifest.len(),
        bundled_skills: 0,
        bundled_bytes: 0,
        bundled_resources: 0,
    };
    assert!(load_local_skills_bounded(temp.path(), Some(base)).is_ok());
    for (kind, limits) in [
        (
            "active_skills",
            LocalLoadLimits {
                active_skills: 0,
                ..base
            },
        ),
        (
            "per_skill_bytes",
            LocalLoadLimits {
                per_skill_bytes: manifest.len() - 1,
                ..base
            },
        ),
        (
            "total_resources",
            LocalLoadLimits {
                total_resources: 0,
                ..base
            },
        ),
        (
            "aggregate_bytes",
            LocalLoadLimits {
                aggregate_bytes: manifest.len() - 1,
                ..base
            },
        ),
        (
            "live_candidate_bytes",
            LocalLoadLimits {
                live_candidate_bytes: manifest.len() - 1,
                ..base
            },
        ),
    ] {
        let rejection = load_local_skills_bounded(temp.path(), Some(limits)).unwrap_err();
        assert_eq!(rejection.kind, kind);
    }
}

fn source_root(path: PathBuf, name: &str) -> SkillRoot {
    SkillRoot::checkout(path, name, ".")
}

fn unlimited() -> LocalLoadLimits {
    LocalLoadLimits {
        active_skills: usize::MAX,
        aggregate_bytes: usize::MAX,
        per_skill_bytes: usize::MAX,
        total_resources: usize::MAX,
        live_candidate_bytes: usize::MAX,
        bundled_skills: 0,
        bundled_bytes: 0,
        bundled_resources: 0,
    }
}

#[test]
fn a_git_source_over_a_limit_is_refused_whole_and_every_other_root_loads() {
    let temp = tempfile::tempdir().expect("tempdir");
    let operator = temp.path().join("operator");
    let (large, small) = (temp.path().join("large"), temp.path().join("small"));
    write(&operator.join("mine"), "SKILL.md", &valid_skill_md("mine"));
    // `aaa` and `shared` fit on their own; `big` does not.
    for name in ["aaa", "big", "shared"] {
        write(&large.join(name), "SKILL.md", &valid_skill_md(name));
    }
    write(&large.join("big"), "data.md", &"x".repeat(4096));
    write(&small.join("shared"), "SKILL.md", &valid_skill_md("shared"));
    let roots = [
        SkillRoot::operator(operator.clone()),
        source_root(large.clone(), "large"),
        source_root(small.clone(), "small"),
    ];
    let base = unlimited();
    for limits in [
        LocalLoadLimits {
            aggregate_bytes: 1024,
            ..base
        },
        LocalLoadLimits {
            live_candidate_bytes: 1024,
            ..base
        },
        LocalLoadLimits {
            per_skill_bytes: 1024,
            ..base
        },
        LocalLoadLimits {
            active_skills: 2,
            ..base
        },
        LocalLoadLimits {
            total_resources: 2,
            ..base
        },
    ] {
        let loaded = load_skill_roots_bounded(&roots, Some(limits)).expect("roots load");
        assert_eq!(
            loaded.skills.keys().collect::<Vec<_>>(),
            ["mine", "shared"],
            "{limits:?}"
        );
        // The later source's copy, not the refused source's.
        assert!(
            loaded
                .rejections
                .iter()
                .all(|rejection| rejection.source.as_deref() == Some("large")),
            "{:?}",
            loaded.rejections
        );
        assert_eq!(loaded.rejections.len(), 1);
        assert_eq!(loaded.rejections[0].skill, "<source:large>");
    }
    // The operator directory itself is still all or nothing.
    let limits = LocalLoadLimits {
        aggregate_bytes: 8,
        ..base
    };
    assert_eq!(
        load_skill_roots_bounded(&roots, Some(limits))
            .unwrap_err()
            .kind,
        "aggregate_bytes"
    );
}

#[test]
fn folders_and_files_that_tools_leave_behind_are_not_part_of_a_skill() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("tool");
    write(&dir, "SKILL.md", &valid_skill_md("tool"));
    for file in [".git/config", "scripts/__pycache__/notes.txt", ".DS_Store"] {
        write(&dir, file, "left behind");
    }
    // Many of them do not use up the skill's file limit either.
    for index in 0..=limits::MAX_RESOURCES_PER_SKILL {
        write(&dir, &format!(".git/objects/{index}"), "x");
    }

    let skill = load_test_skill("tool", &dir).expect("loads");
    let served: Vec<&str> = skill.files.keys().map(String::as_str).collect();
    assert_eq!(served, ["skill://labby/tool/SKILL.md"]);
}

#[test]
fn an_extra_folder_over_a_limit_is_left_out_by_itself() {
    let temp = tempfile::tempdir().expect("tempdir");
    let folder = |name: &str, skills: &[&str]| {
        let path = temp.path().join(name);
        for skill in skills {
            write(&path.join(skill), "SKILL.md", &valid_skill_md(skill));
        }
        SkillRoot::checkout(path, "team", name)
    };
    let extra = |root| SkillRoot {
        extra: true,
        ..root
    };
    let roots = [
        folder("skills", &["aaa"]),
        extra(folder("large", &["aaa", "bbb", "ccc"])),
        extra(folder("small", &["bbb"])),
    ];
    let limits = |active_skills| {
        Some(LocalLoadLimits {
            active_skills,
            ..unlimited()
        })
    };
    let loaded = load_skill_roots_bounded(&roots, limits(2)).expect("roots load");
    assert_eq!(loaded.skills.keys().collect::<Vec<_>>(), ["aaa", "bbb"]);
    assert_eq!(
        loaded.skill_units["bbb"].folder.as_deref(),
        Some("small"),
        "the folder after the refused one provides the name"
    );
    assert_eq!(loaded.rejections.len(), 1, "{:?}", loaded.rejections);
    assert_eq!(loaded.rejections[0].folder.as_deref(), Some("large"));
    assert!(loaded.rejections[0].reason.contains("this folder's skills"));

    // Without its main folder a source serves nothing.
    let loaded = load_skill_roots_bounded(&roots, limits(0)).expect("roots load");
    assert!(loaded.skills.is_empty());
    assert_eq!(loaded.rejections.len(), 1);
    assert_eq!(loaded.rejections[0].folder, None);
}

#[test]
fn a_source_serves_one_name_from_its_first_valid_folder_without_a_rejection() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (first, second) = (temp.path().join("first"), temp.path().join("second"));
    write(&first.join("both"), "SKILL.md", &valid_skill_md("both"));
    write(&first.join("both"), "only-here.md", "x");
    write(&first.join("broken"), "SKILL.md", "no frontmatter");
    for name in ["both", "broken", "hidden"] {
        write(&second.join(name), "SKILL.md", &valid_skill_md(name));
    }
    let roots = [
        SkillRoot::checkout(first, "team", "first"),
        SkillRoot {
            only: Some(["both", "broken"].map(String::from).into()),
            ..SkillRoot::checkout(second, "team", "second")
        },
    ];
    let loaded = load_skill_roots_bounded(&roots, None).expect("roots load");
    assert_eq!(loaded.skills.keys().collect::<Vec<_>>(), ["both", "broken"]);
    assert_eq!(loaded.skills["both"].files.len(), 2);
    // Only the broken copy is rejected, not the second copy of `both`.
    assert_eq!(loaded.rejections.len(), 1, "{:?}", loaded.rejections);
    assert_eq!(loaded.rejections[0].skill, "broken");
    assert_eq!(loaded.rejections[0].folder.as_deref(), Some("first"));
}
