use super::*;
use std::process::Command;

fn run(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

fn write(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn skill_md(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n")
}

fn upstream() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    run(dir.path(), &["init", "--quiet", "--initial-branch=main"]);
    write(&dir.path().join("README.md"), "not a skill");
    write(
        &dir.path().join("skills/alpha/SKILL.md"),
        &skill_md("alpha", "first"),
    );
    run(dir.path(), &["add", "-A"]);
    run(dir.path(), &["commit", "--quiet", "-m", "one"]);
    dir
}

fn source(url: &Path) -> GitSkillSourceConfig {
    GitSkillSourceConfig {
        name: "team".into(),
        url: url.display().to_string(),
        git_ref: None,
        root: None,
        path: None,
        interval_secs: None,
        expose_skills: None,
        expose_agents: None,
        expose_hooks: Vec::new(),
    }
}

/// Fetch `source` and record the result, as a publication that fits does.
async fn sync_source(home: &Path, source: &GitSkillSourceConfig) -> Result<SyncOutcome, String> {
    let outcome = fetch_source(home, source).await?;
    if let SyncOutcome::Updated(record) = &outcome {
        write_current(&Layout::new(home, &source.name), record).await?;
    }
    Ok(outcome)
}

/// The folder a source's skills are looked up in first.
fn cached_root(home: &Path, source: &GitSkillSourceConfig) -> Option<SkillRoot> {
    cached_folders(home, source)?.into_iter().next()
}

/// The report for a source whose only folder is `root`.
fn source_skills(
    source: &str,
    root: &Path,
    taken: &mut BTreeSet<String>,
    live: &Live<'_>,
) -> Vec<SourceSkill> {
    let config = self::source(root);
    let plugins = PluginNames::of_checkout(root, &config.name);
    let root = SkillRoot::checkout(root.to_path_buf(), source, ".");
    let mut listed = Vec::new();
    list_folder(source, &root, &plugins, &mut listed, taken, live);
    listed.into_iter().map(Listed::finish).collect()
}

fn names(root: &SkillRoot) -> Vec<String> {
    super::super::local::load_skill_roots_bounded(std::slice::from_ref(root), None)
        .unwrap()
        .skills
        .into_keys()
        .collect()
}

#[tokio::test]
async fn fetches_updates_and_removes_skills_from_a_repository() {
    let remote = upstream();
    let home = tempfile::tempdir().unwrap();
    let source = source(remote.path());
    let prefs = SkillsPreferences {
        sources: vec![source.clone()],
    };
    assert_eq!(cached_roots(home.path(), &prefs), Vec::<SkillRoot>::new());

    let first = sync_source(home.path(), &source).await.unwrap();
    assert!(matches!(first, SyncOutcome::Updated(_)));
    let root = cached_root(home.path(), &source).expect("a live checkout");
    // `current` never stores the url, and the cache is private.
    let layout = Layout::new(home.path(), &source.name);
    let recorded = std::fs::read_to_string(layout.current()).unwrap();
    assert!(!recorded.contains(&source.url));
    // Extraction never touches the shared repository index.
    assert!(!layout.repo().join("index").exists());
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&layout.dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
    assert!(root.path.ends_with("skills"), "defaults to skills/");
    assert_eq!(names(&root), ["alpha"]);
    assert_eq!(
        sync_source(home.path(), &source).await.unwrap(),
        SyncOutcome::Unchanged
    );

    // A new commit adds one skill and removes another.
    std::fs::remove_dir_all(remote.path().join("skills/alpha")).unwrap();
    write(
        &remote.path().join("skills/beta/SKILL.md"),
        &skill_md("beta", "second"),
    );
    run(remote.path(), &["add", "-A"]);
    run(remote.path(), &["commit", "--quiet", "-m", "two"]);
    let SyncOutcome::Updated(Current { commit, .. }) =
        sync_source(home.path(), &source).await.unwrap()
    else {
        panic!("a new commit is fetched");
    };
    let root = cached_root(home.path(), &source).unwrap();
    assert!(root.path.to_string_lossy().contains(&commit));
    assert_eq!(names(&root), ["beta"]);

    // A third commit prunes the first checkout but keeps the one it replaced.
    write(
        &remote.path().join("skills/beta/SKILL.md"),
        &skill_md("beta", "edited"),
    );
    run(remote.path(), &["commit", "--quiet", "-am", "three"]);
    sync_source(home.path(), &source).await.unwrap();
    let kept = std::fs::read_dir(Layout::new(home.path(), "team").checkouts())
        .unwrap()
        .count();
    assert_eq!(kept, 2);
}

#[tokio::test]
async fn a_failed_fetch_keeps_the_last_checkout_and_a_new_url_drops_it() {
    let remote = upstream();
    let home = tempfile::tempdir().unwrap();
    let good = source(remote.path());
    sync_source(home.path(), &good).await.unwrap();

    let mut broken = good.clone();
    broken.git_ref = Some("no-such-branch".into());
    assert!(sync_source(home.path(), &broken).await.is_err());
    assert!(cached_root(home.path(), &good).is_some());
    // The live checkout belongs to another ref, so it is not served for this one.
    assert!(cached_root(home.path(), &broken).is_none());
}

#[tokio::test]
async fn follows_a_configured_ref_and_path() {
    let remote = upstream();
    run(remote.path(), &["checkout", "--quiet", "-b", "release"]);
    write(
        &remote.path().join("custom/gamma/SKILL.md"),
        &skill_md("gamma", "on release"),
    );
    run(remote.path(), &["add", "-A"]);
    run(remote.path(), &["commit", "--quiet", "-m", "release"]);
    run(remote.path(), &["checkout", "--quiet", "main"]);

    let home = tempfile::tempdir().unwrap();
    let mut source = source(remote.path());
    source.git_ref = Some("release".into());
    source.path = Some("custom".into());
    sync_source(home.path(), &source).await.unwrap();
    assert_eq!(
        names(&cached_root(home.path(), &source).unwrap()),
        ["gamma"]
    );
}

#[test]
fn repository_root_scans_skip_non_skill_directories_quietly() {
    let checkout = tempfile::tempdir().unwrap();
    write(&checkout.path().join(".git/HEAD"), "ref");
    write(&checkout.path().join("docs/index.md"), "docs");
    write(
        &checkout.path().join("delta/SKILL.md"),
        &skill_md("delta", "root level"),
    );
    let loaded = super::super::local::load_skill_roots_bounded(
        &[SkillRoot::checkout(
            checkout.path().to_path_buf(),
            "team",
            ".",
        )],
        None,
    )
    .unwrap();
    assert_eq!(loaded.skills.keys().collect::<Vec<_>>(), ["delta"]);
    assert!(loaded.rejections.is_empty(), "{:?}", loaded.rejections);
}

#[test]
fn an_operator_skill_wins_over_a_source_skill_of_the_same_name() {
    let operator = tempfile::tempdir().unwrap();
    let checkout = tempfile::tempdir().unwrap();
    write(
        &operator.path().join("same/SKILL.md"),
        &skill_md("same", "operator"),
    );
    write(
        &checkout.path().join("same/SKILL.md"),
        &skill_md("same", "repo"),
    );
    let loaded = super::super::local::load_skill_roots_bounded(
        &[
            SkillRoot::operator(operator.path().to_path_buf()),
            SkillRoot::checkout(checkout.path().to_path_buf(), "team", "."),
        ],
        None,
    )
    .unwrap();
    let skill = &loaded.skills["same"];
    assert_eq!(
        skill
            .entry
            .frontmatter
            .get("description")
            .and_then(|v| v.as_str()),
        Some("operator")
    );
    assert_eq!(loaded.rejections.len(), 1);
}

#[tokio::test]
async fn deleting_every_file_upstream_publishes_an_empty_checkout() {
    let remote = upstream();
    let home = tempfile::tempdir().unwrap();
    let source = source(remote.path());
    sync_source(home.path(), &source).await.unwrap();
    run(remote.path(), &["rm", "-r", "--quiet", "."]);
    run(remote.path(), &["commit", "--quiet", "-m", "empty"]);
    let outcome = sync_source(home.path(), &source).await.unwrap();
    assert!(matches!(outcome, SyncOutcome::Updated(_)));
    let root = cached_root(home.path(), &source).expect("an empty live checkout");
    assert_eq!(names(&root), Vec::<String>::new());
}

#[tokio::test]
async fn a_lock_left_by_a_killed_fetch_does_not_block_the_next_sync() {
    let remote = upstream();
    let home = tempfile::tempdir().unwrap();
    let source = source(remote.path());
    sync_source(home.path(), &source).await.unwrap();
    let repo = Layout::new(home.path(), &source.name).repo();
    std::fs::write(repo.join("shallow.lock"), "").unwrap();
    write(
        &remote.path().join("skills/beta/SKILL.md"),
        &skill_md("beta", "second"),
    );
    run(remote.path(), &["add", "-A"]);
    run(remote.path(), &["commit", "--quiet", "-m", "two"]);
    let outcome = sync_source(home.path(), &source).await.unwrap();
    assert!(matches!(outcome, SyncOutcome::Updated(_)));
    assert!(!repo.join("shallow.lock").exists());
}

#[test]
fn a_symlinked_skill_folder_is_not_listed() {
    let outside = tempfile::tempdir().unwrap();
    write(
        &outside.path().join("private/SKILL.md"),
        &skill_md("private", "host file"),
    );
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join("real/SKILL.md"), &skill_md("real", "ok"));
    std::os::unix::fs::symlink(outside.path().join("private"), root.path().join("leak")).unwrap();
    assert_eq!(skill_dirs(root.path()), vec!["real".to_string()]);
}

#[tokio::test]
async fn a_symlinked_path_component_never_leaves_the_checkout() {
    let outside = tempfile::tempdir().unwrap();
    write(
        &outside.path().join("skills/secret/SKILL.md"),
        &skill_md("secret", "host file"),
    );
    let remote = upstream();
    std::os::unix::fs::symlink(outside.path(), remote.path().join("nested")).unwrap();
    std::fs::remove_dir_all(remote.path().join("skills")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("skills"), remote.path().join("skills"))
        .unwrap();
    run(remote.path(), &["add", "-A"]);
    run(remote.path(), &["commit", "--quiet", "-m", "links"]);

    let home = tempfile::tempdir().unwrap();
    let mut nested = source(remote.path());
    nested.path = Some("nested/skills".into());
    sync_source(home.path(), &nested).await.unwrap();
    assert_eq!(cached_root(home.path(), &nested), None);

    // The default `skills/` is a symlink too: fall back to the checkout
    // root, which holds no skills.
    let default = source(remote.path());
    let mut default_named = default.clone();
    default_named.name = "other".into();
    sync_source(home.path(), &default_named).await.unwrap();
    let root = cached_root(home.path(), &default_named).unwrap();
    assert!(!root.path.ends_with("skills"));
    assert_eq!(names(&root), Vec::<String>::new());
}

#[test]
fn source_skills_report_description_shadowing_and_invalid_skills() {
    let root = tempfile::tempdir().unwrap();
    write(
        &root.path().join("alpha/SKILL.md"),
        &skill_md("alpha", "does alpha"),
    );
    write(&root.path().join("alpha/references/notes.md"), "notes");
    write(
        &root.path().join("taken/SKILL.md"),
        &skill_md("taken", "dup"),
    );
    write(&root.path().join("broken/SKILL.md"), "no frontmatter");
    let mut taken = BTreeSet::from(["taken".to_string()]);
    write(
        &root.path().join("gamma/SKILL.md"),
        &skill_md("gamma", "valid here"),
    );
    let rejection = |skill: &str, source: &str| super::super::local::LocalSkillRejection {
        skill: skill.into(),
        reason: "frontmatter: missing".into(),
        source: Some(source.into()),
        folder: Some(".".into()),
    };
    // `gamma` is invalid only in another source, so this copy is served.
    let rejected = vec![rejection("broken", "team"), rejection("gamma", "other")];
    let uris = ["alpha", "gamma", "taken"].map(|name| first_party_skill_uri(name, SKILL_MD_FILE));
    let live = |rejected, stalled: Option<&str>| Live {
        rejected,
        uris: uris.iter().map(String::as_str).collect(),
        stalled: stalled.map(str::to_string),
    };
    let skills = source_skills("team", root.path(), &mut taken, &live(&rejected, None));
    let by_name = |name: &str| skills.iter().find(|skill| skill.name == name).unwrap();
    assert_eq!(by_name("alpha").status, "served");
    assert_eq!(by_name("alpha").description.as_deref(), Some("does alpha"));
    assert_eq!(by_name("alpha").uri, "skill://labby/alpha/SKILL.md");
    assert_eq!(by_name("taken").status, "shadowed");
    assert_eq!(by_name("broken").status, "invalid");
    assert_eq!(by_name("gamma").status, "served");
    assert!(taken.contains("alpha"));

    // A refused source serves none of its skills and claims no names.
    let mut taken = BTreeSet::from(["taken".to_string()]);
    let mut loaded = super::super::local::LocalSkillLoad::default();
    loaded.refuse(
        super::super::local::SourceUnit::main("team"),
        super::super::local::LocalLoadLimit {
            kind: "aggregate_bytes",
            limit: 10,
            actual: 11,
            counters: super::super::local::LocalLoadCounters::default(),
        },
    );
    let refused = source_skills(
        "team",
        root.path(),
        &mut taken,
        &live(&loaded.rejections, None),
    );
    assert_eq!(refused.len(), 4);
    for skill in &refused {
        let expected = if skill.name == "taken" {
            "shadowed"
        } else {
            "invalid"
        };
        assert_eq!(skill.status, expected, "{}", skill.name);
    }
    assert_eq!(taken.len(), 1);
    // A valid skill the live generation lacks is not reported as served.
    write(
        &root.path().join("missing/SKILL.md"),
        &skill_md("missing", "x"),
    );
    for (stalled, reason) in [(None, "not in the published"), (Some("behind"), "behind")] {
        let mut taken = BTreeSet::new();
        let skills = source_skills("team", root.path(), &mut taken, &live(&[], stalled));
        let missing = skills.iter().find(|skill| skill.name == "missing").unwrap();
        assert_eq!(missing.status, "invalid");
        assert!(missing.reason.as_ref().unwrap().contains(reason));
        assert!(!taken.contains("missing"));
    }
    let refusal = source_refusal("team", &loaded.rejections);
    assert!(
        refusal
            .unwrap()
            .contains("aggregate_bytes limit (10 allowed")
    );
    assert_eq!(source_refusal("other", &loaded.rejections), None);
    assert_eq!(with_refusal(None, None), None);
    assert_eq!(with_refusal(None, refusal).as_deref(), refusal);
    assert_eq!(
        with_refusal(Some("fetch failed".into()), Some("too big")).as_deref(),
        Some("fetch failed; too big")
    );
    assert_eq!(
        skill_files(&root.path().join("alpha")),
        ["SKILL.md", "references/notes.md"]
    );
}

/// A runtime for `sources` that is not looping, with room for `extra`
/// skills beside the bundled ones.
fn runtime(home: &Path, sources: &[GitSkillSourceConfig], extra: usize) -> Runtime {
    let manager = FirstPartyGenerationManager::new(
        home.join("skills"),
        super::super::registry::GenerationLimits {
            active_skills: super::super::providers::FirstPartySkillProviders::from_local_skills([])
                .discover()
                .len()
                + extra,
            ..Default::default()
        },
    );
    Runtime {
        home: home.to_path_buf(),
        manager: Box::leak(Box::new(manager)),
        on_change: Arc::new(|| {}),
        sources: Mutex::new(
            sources
                .iter()
                .map(|config| Running {
                    config: config.clone(),
                    task: tokio::spawn(async {}),
                })
                .collect(),
        ),
        state: Mutex::new(BTreeMap::new()),
        gates: Mutex::new(BTreeMap::new()),
        publish: tokio::sync::Mutex::new(()),
    }
}

fn commit_skills(remote: &Path, skills: &[&str]) {
    let _absent = std::fs::remove_dir_all(remote.join("skills"));
    for name in skills {
        write(
            &remote.join(format!("skills/{name}/SKILL.md")),
            &skill_md(name, "x"),
        );
    }
    run(remote, &["add", "-A"]);
    run(remote, &["commit", "--quiet", "-m", "change"]);
}

fn live(runtime: &Runtime, name: &str) -> bool {
    let uri = first_party_skill_uri(name, SKILL_MD_FILE);
    runtime
        .manager
        .generation()
        .providers
        .discover()
        .iter()
        .any(|entry| entry.descriptor().id.source_id() == uri)
}

#[tokio::test]
async fn a_refused_commit_never_becomes_current() {
    let (remote, home) = (upstream(), tempfile::tempdir().unwrap());
    let source = source(remote.path());
    let runtime = runtime(home.path(), std::slice::from_ref(&source), 2);
    runtime.sync("team").await.unwrap().unwrap();
    assert!(live(&runtime, "alpha"));
    let first = read_current(&Layout::new(home.path(), "team")).unwrap();

    commit_skills(remote.path(), &["alpha", "beta", "gamma"]);
    // Another source publishes between the fetch and the publication.
    fetch_source(home.path(), &source).await.unwrap();
    runtime.republish().await.unwrap();
    assert!(live(&runtime, "alpha"));

    let error = runtime.sync("team").await.unwrap().unwrap_err();
    assert!(error.contains("active_skills limit"), "{error}");
    assert!(error.ends_with("stays on its previous commit"), "{error}");
    let status = runtime.statuses().remove(0);
    assert_eq!(status.last_error, Some(error));
    assert_eq!(status.commit.as_ref(), Some(&first.commit));
    assert_eq!(status.skills.len(), 1);
    assert_eq!(status.skills[0].status, "served");
    assert!(live(&runtime, "alpha") && !live(&runtime, "beta"));

    commit_skills(remote.path(), &["alpha", "beta"]);
    runtime.sync("team").await.unwrap().unwrap();
    let status = runtime.statuses().remove(0);
    assert_eq!(status.last_error, None);
    assert_ne!(status.commit, Some(first.commit));
    assert!(live(&runtime, "beta"));
    assert_eq!(runtime.sync("team").await, Some(Ok(SyncOutcome::Unchanged)));
}

#[tokio::test]
async fn a_commit_that_cannot_be_recorded_is_not_served() {
    let (remote, home) = (upstream(), tempfile::tempdir().unwrap());
    let source = source(remote.path());
    let runtime = runtime(home.path(), std::slice::from_ref(&source), 2);
    let layout = Layout::new(home.path(), "team");
    write(&layout.current().join("occupied"), "");
    let error = runtime.sync("team").await.unwrap().unwrap_err();
    assert!(error.contains("cannot record the checkout"), "{error}");
    assert!(!live(&runtime, "alpha"));
    std::fs::remove_dir_all(layout.current()).unwrap();
    runtime.sync("team").await.unwrap().unwrap();
    assert!(live(&runtime, "alpha"));
}

#[tokio::test]
async fn a_source_left_out_says_so_and_returns_at_the_next_sync_with_room() {
    let (remote, home) = (upstream(), tempfile::tempdir().unwrap());
    let source = source(remote.path());
    sync_source(home.path(), &source).await.unwrap();
    let operator = |name: &str| home.path().join("skills").join(name);
    let add = |name: &str| write(&operator(name).join("SKILL.md"), &skill_md(name, "x"));
    add("mine");
    add("mine-too");
    // A start at which the operator's own skills already do not fit.
    let runtime = runtime(home.path(), std::slice::from_ref(&source), 1);
    assert!(runtime.republish().await.is_err());
    assert!(!live(&runtime, "alpha"));
    let status = runtime.statuses().remove(0);
    assert_eq!(status.skills[0].status, "invalid");
    let error = status.last_error.expect("a reason");
    assert!(
        error.contains("operator's own skills") && error.contains("active_skills"),
        "{error}"
    );
    assert_eq!(status.skills[0].reason.as_ref(), Some(&error));

    // Now they fit, but the source beside them does not.
    std::fs::remove_dir_all(operator("mine-too")).unwrap();
    assert_eq!(runtime.sync("team").await, Some(Ok(SyncOutcome::Unchanged)));
    assert!(live(&runtime, "mine") && !live(&runtime, "alpha"));
    let status = runtime.statuses().remove(0);
    assert_eq!(status.skills[0].status, "invalid");
    assert!(status.last_error.unwrap().contains("none of this source"));

    std::fs::remove_dir_all(operator("mine")).unwrap();
    assert_eq!(runtime.sync("team").await, Some(Ok(SyncOutcome::Unchanged)));
    assert!(live(&runtime, "alpha"));
    let status = runtime.statuses().remove(0);
    assert_eq!(status.skills[0].status, "served");
    assert_eq!(status.last_error, None);
}

/// Every reported status must agree with what clients can load.
fn assert_truthful(runtime: &Runtime) {
    for source in runtime.statuses() {
        for skill in source.skills {
            assert_eq!(
                skill.status == "served",
                live(runtime, &skill.name),
                "{} from {} is reported {} ({:?})",
                skill.name,
                source.name,
                skill.status,
                skill.reason
            );
        }
    }
}

#[tokio::test]
async fn a_restart_serves_the_sources_that_fit_and_reports_the_others() {
    let home = tempfile::tempdir().unwrap();
    let (big, small) = (upstream(), upstream());
    commit_skills(big.path(), &["big-a", "big-b"]);
    let mut sources = [source(big.path()), source(small.path())];
    sources[0].name = "big".into();
    sources[1].name = "small".into();
    for source in &sources {
        sync_source(home.path(), source).await.unwrap();
    }
    let mine = home.path().join("skills/mine");
    write(&mine.join("SKILL.md"), &skill_md("mine", "x"));

    // The source that does not fit is listed before the one that does.
    let runtime = runtime(home.path(), &sources, 2);
    runtime.republish().await.unwrap();
    assert!(live(&runtime, "mine") && live(&runtime, "alpha"));
    assert!(!live(&runtime, "big-a"));
    assert_truthful(&runtime);
    let statuses = runtime.statuses();
    assert!(statuses[0].last_error.is_some());
    assert_eq!(statuses[1].last_error, None);

    // The other source keeps updating.
    commit_skills(small.path(), &["beta"]);
    runtime.sync("small").await.unwrap().unwrap();
    assert!(live(&runtime, "beta") && !live(&runtime, "alpha"));
    assert_truthful(&runtime);

    // Room again while the git host of the refused source is down.
    std::fs::remove_dir_all(&mine).unwrap();
    drop(big);
    assert!(runtime.sync("big").await.unwrap().is_err());
    assert!(live(&runtime, "big-a") && live(&runtime, "big-b"));
    assert!(!live(&runtime, "beta"), "a later source gives way");
    assert!(runtime.statuses()[0].last_error.is_some());
    assert_truthful(&runtime);
}

/// Commit `files` as the whole tree of a remote.
fn commit_files(remote: &Path, files: &[(&str, &str)]) {
    run(remote, &["rm", "-r", "--quiet", "--ignore-unmatch", "."]);
    for (path, body) in files {
        write(&remote.join(path), body);
    }
    run(remote, &["add", "-A", "--force"]);
    run(remote, &["commit", "--quiet", "-m", "tree"]);
}

#[tokio::test]
async fn a_repository_without_a_path_serves_each_skill_once_and_reports_the_copies() {
    let (remote, home) = (upstream(), tempfile::tempdir().unwrap());
    let design = skill_md("design", "for one tool");
    let other = skill_md("design", "for another tool");
    let helper = skill_md("helper", "helps");
    commit_files(
        remote.path(),
        &[
            ("plugin/skills/design/SKILL.md", design.as_str()),
            (".claude/skills/design/SKILL.md", design.as_str()),
            (".agents/skills/design/SKILL.md", other.as_str()),
            (".agents/skills/helper/SKILL.md", "no frontmatter"),
            (".cursor/skills/helper/SKILL.md", helper.as_str()),
            ("tests/fixtures/.claude/skills/fixture/SKILL.md", "x"),
        ],
    );
    let source = source(remote.path());
    let runtime = runtime(home.path(), std::slice::from_ref(&source), 5);
    runtime.sync("team").await.unwrap().unwrap();
    assert_truthful(&runtime);
    let status = runtime.statuses().remove(0);
    assert_eq!(status.last_error, None);
    let folders = status
        .folders
        .iter()
        .map(|folder| (folder.path.as_str(), folder.skills))
        .collect::<Vec<_>>();
    assert_eq!(
        folders,
        [
            ("plugin/skills", 1),
            (".agents/skills", 2),
            (".claude/skills", 1),
            (".cursor/skills", 1)
        ]
    );
    let [design, helper] = status.skills.as_slice() else {
        panic!("two skills: {:?}", status.skills);
    };
    assert_eq!(
        (design.folder.as_str(), design.status),
        ("plugin/skills", "served")
    );
    let copies = design
        .copies
        .iter()
        .map(|copy| {
            (
                copy.folder.as_str(),
                copy.same_skill_md,
                copy.description.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        copies,
        [
            (".agents/skills", false, Some("for another tool")),
            (".claude/skills", true, None)
        ]
    );
    // The first copy of `helper` is broken, so the next one is used.
    assert_eq!(
        (helper.folder.as_str(), helper.status),
        (".cursor/skills", "served")
    );
    assert_eq!(helper.copies[0].folder, ".agents/skills");
    let reason = helper.copies[0].reason.as_deref();
    assert!(reason.is_some_and(|reason| reason.contains("frontmatter")));
}

#[tokio::test]
async fn extra_folders_never_displace_what_another_source_keeps_in_skills() {
    let home = tempfile::tempdir().unwrap();
    let (first, second) = (upstream(), upstream());
    let ours = skill_md("release", "how the first repository releases");
    let theirs = skill_md("release", "a skill the second repository offers");
    let alpha = skill_md("alpha", "x");
    commit_files(
        first.path(),
        &[
            ("skills/alpha/SKILL.md", alpha.as_str()),
            (".claude/skills/release/SKILL.md", ours.as_str()),
        ],
    );
    commit_files(
        second.path(),
        &[("skills/release/SKILL.md", theirs.as_str())],
    );
    let mut sources = [source(first.path()), source(second.path())];
    sources[0].name = "first".into();
    sources[1].name = "second".into();
    for source in &sources {
        sync_source(home.path(), source).await.unwrap();
    }
    // Room for exactly what `skills/` of both holds.
    let runtime = runtime(home.path(), &sources, 2);
    runtime.republish().await.unwrap();
    let statuses = runtime.statuses();
    assert_eq!(statuses[1].skills[0].status, "served");
    let release = &statuses[0].skills[1];
    assert_eq!(
        (release.name.as_str(), release.status),
        ("release", "shadowed")
    );
    assert!(statuses.iter().all(|status| status.last_error.is_none()));
}

#[tokio::test]
async fn an_extra_folder_without_room_is_reported_and_returns_at_the_next_sync() {
    let (remote, home) = (upstream(), tempfile::tempdir().unwrap());
    let skill = |name| skill_md(name, "x");
    let (alpha, beta) = (skill("alpha"), skill("beta"));
    commit_files(
        remote.path(),
        &[
            ("skills/alpha/SKILL.md", alpha.as_str()),
            (".claude/skills/alpha/SKILL.md", alpha.as_str()),
            (".claude/skills/beta/SKILL.md", beta.as_str()),
        ],
    );
    let mine = home.path().join("skills/mine");
    write(&mine.join("SKILL.md"), &skill("mine"));
    let source = source(remote.path());
    let runtime = runtime(home.path(), std::slice::from_ref(&source), 2);
    runtime.sync("team").await.unwrap().unwrap();
    assert!(live(&runtime, "alpha") && !live(&runtime, "beta"));
    assert_truthful(&runtime);
    let status = runtime.statuses().remove(0);
    assert_eq!(status.last_error, None, "the source itself is served");
    assert_eq!(status.folders[0].reason, None);
    let reason = status.folders[1].reason.as_deref().unwrap();
    assert!(reason.contains("active_skills limit"), "{reason}");
    assert_eq!(status.skills[1].reason.as_deref(), Some(reason));

    std::fs::remove_dir_all(&mine).unwrap();
    assert_eq!(runtime.sync("team").await, Some(Ok(SyncOutcome::Unchanged)));
    assert!(live(&runtime, "beta"));
    assert_truthful(&runtime);
}

#[test]
fn redacts_userinfo_in_urls() {
    assert_eq!(
        redact("fatal: unable to access 'https://user:tok@github.com/a/b.git/': 403"),
        "fatal: unable to access 'https://***@github.com/a/b.git/': 403"
    );
    assert_eq!(redact("no urls here"), "no urls here");
}

#[test]
fn prunes_only_unconfigured_source_caches() {
    let home = tempfile::tempdir().unwrap();
    let base = home.path().join(SOURCES_DIR);
    std::fs::create_dir_all(base.join("kept/repo.git")).unwrap();
    std::fs::create_dir_all(base.join("gone/checkouts")).unwrap();
    std::fs::create_dir_all(base.join("unrelated")).unwrap();
    let mut kept = source(Path::new("/nowhere"));
    kept.name = "kept".into();
    prune_unconfigured(
        home.path(),
        &SkillsPreferences {
            sources: vec![kept],
        },
    );
    assert!(base.join("kept").is_dir());
    assert!(!base.join("gone").exists());
    assert!(base.join("unrelated").is_dir());
}

#[tokio::test]
async fn what_a_source_does_not_expose_is_loaded_last_and_unlisted() {
    let remote = upstream();
    for (path, name) in [
        ("skills/beta", "beta"),
        ("plugins/kit/skills/gamma", "gamma"),
        ("plugins/kit/skills/beta", "beta"),
    ] {
        write(
            &remote.path().join(path).join(SKILL_MD_FILE),
            &skill_md(name, path),
        );
    }
    run(remote.path(), &["add", "-A"]);
    run(remote.path(), &["commit", "--quiet", "-m", "more"]);
    let home = tempfile::tempdir().unwrap();
    let mut source = source(remote.path());
    sync_source(home.path(), &source).await.unwrap();
    // `folder/name` of each skill in the order it is loaded, `-` when unlisted.
    let loaded = |source: &GitSkillSourceConfig| {
        let roots = load_order([cached_exposed(home.path(), source).unwrap()]);
        let mut names = Vec::new();
        for root in &roots {
            let mark = if root.unlisted { "-" } else { "" };
            let offered = offered_skills(root).into_iter();
            names.extend(offered.map(|name| format!("{mark}{}/{name}", root.folder)));
        }
        names
    };
    let all = [
        "skills/alpha",
        "skills/beta",
        "plugins/kit/skills/beta",
        "plugins/kit/skills/gamma",
    ];
    assert_eq!(loaded(&source), all);
    source.expose_skills = Some(vec!["alpha".into(), "kit:*".into()]);
    assert_eq!(
        loaded(&source),
        [all[0], all[2], all[3], &format!("-{}", all[1])]
    );
    source.expose_skills = Some(Vec::new());
    assert_eq!(loaded(&source), all.map(|name| format!("-{name}")));

    // Another source's exposed skill wins over an unlisted one before it.
    let mut second = source.clone();
    second.name = "second".into();
    second.expose_skills = None;
    sync_source(home.path(), &second).await.unwrap();
    let prefs = SkillsPreferences {
        sources: vec![source, second],
    };
    let roots = cached_roots(home.path(), &prefs);
    let skills = super::super::local::load_skill_roots_bounded(&roots, None).unwrap();
    assert_eq!(skills.skills.len(), 3);
    for (name, skill) in &skills.skills {
        assert!(!skill.unlisted, "{name}");
        assert_eq!(skills.skill_units[name].source, "second");
    }
    assert_eq!(
        skills.rejections,
        Vec::new(),
        "nothing to tell anyone about"
    );
}

#[tokio::test]
async fn plugin_commands_are_single_file_skills_and_start_unlisted() {
    let remote = upstream();
    let commands = remote.path().join("plugins/kit/commands");
    write(
        &commands.join("brief.md"),
        "---\ndescription: Make a brief\n---\nSummarize $ARGUMENTS.",
    );
    write(&commands.join("plain.md"), "Plain instructions.");
    write(&commands.join("other.txt"), "Not a command.");
    #[cfg(unix)]
    std::os::unix::fs::symlink("brief.md", commands.join("linked.md")).unwrap();
    run(remote.path(), &["add", "-A"]);
    run(remote.path(), &["commit", "--quiet", "-m", "commands"]);
    let home = tempfile::tempdir().unwrap();
    let mut config = source(remote.path());
    sync_source(home.path(), &config).await.unwrap();
    let load = |config: &GitSkillSourceConfig| {
        let roots = load_order([cached_exposed(home.path(), config).unwrap()]);
        super::super::local::load_skill_roots_bounded(&roots, None)
            .unwrap()
            .skills
    };
    let skills = load(&config);
    assert_eq!(skills.len(), 3);
    assert!(!skills["alpha"].unlisted);
    assert!(skills["brief"].unlisted && skills["plain"].unlisted);
    let brief = &skills["brief"];
    assert_eq!(brief.entry.frontmatter["description"], "Make a brief");
    assert_eq!(brief.files.len(), 1);
    assert!(
        brief.files[&first_party_skill_uri("brief", SKILL_MD_FILE)]
            .ends_with(b"Summarize $ARGUMENTS.")
    );
    config.expose_skills = Some(vec!["kit:brief".into()]);
    let picked = load(&config);
    assert!(!picked["brief"].unlisted && picked["plain"].unlisted);
    config.path = Some("skills".into());
    assert_eq!(load(&config).len(), 1);
}

#[tokio::test]
async fn a_marketplace_lists_no_skills_until_picked() {
    let remote = upstream();
    write(
        &remote.path().join(".claude-plugin/marketplace.json"),
        r#"{"plugins":[{"name":"kit","source":"."}]}"#,
    );
    run(remote.path(), &["add", "-A"]);
    run(remote.path(), &["commit", "--quiet", "-m", "marketplace"]);
    let home = tempfile::tempdir().unwrap();
    let mut config = source(remote.path());
    sync_source(home.path(), &config).await.unwrap();
    assert!(cached_exposed(home.path(), &config).unwrap()[0].unlisted);
    config.expose_skills = Some(vec!["alpha".into()]);
    assert!(!cached_exposed(home.path(), &config).unwrap()[0].unlisted);
}
