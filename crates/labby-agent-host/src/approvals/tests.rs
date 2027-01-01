use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::{Answer, Approvals, By, NewRule, Question, Rule};
use crate::{OwnerId, ProviderKind};

struct Setup {
    _keep: tempfile::TempDir,
    root: PathBuf,
    approvals: Approvals,
    me: OwnerId,
}

fn setup() -> Setup {
    let keep = tempfile::tempdir().unwrap();
    let root = keep.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("home/code/app")).unwrap();
    std::fs::create_dir_all(root.join("labby")).unwrap();
    Setup {
        approvals: Approvals::on(
            root.join("labby/approvals.sqlite3"),
            Some(root.join("home")),
            root.join("labby"),
        ),
        _keep: keep,
        root,
        me: OwnerId::new("made-up-me"),
    }
}

fn rule(matches: &str) -> NewRule {
    NewRule {
        tool: "Bash".into(),
        matches: matches.into(),
        ..NewRule::default()
    }
}

impl Setup {
    fn file(&self) -> PathBuf {
        self.root.join("labby/approvals.sqlite3")
    }

    fn app(&self) -> String {
        self.root.join("home/code/app").to_str().unwrap().into()
    }

    fn ask_as(&self, owner: &OwnerId, tool: &str, input: &Value) -> Option<Answer> {
        let options = json!([
            {"optionId": "allow-once", "name": "Yes", "kind": "allow_once"},
            {"optionId": "allow-with-updates", "name": "Yes, for good", "kind": "allow_always"},
            {"optionId": "reject", "name": "No", "kind": "reject_once"},
        ]);
        let question = Question {
            provider: &ProviderKind::Claude,
            modes: &[&json!("default")],
            off_limits: false,
            cwd: &self.root.join("home/code/app"),
            tool,
            input,
            server: &Value::Null,
            options: options.as_array().unwrap(),
            reason: None,
        };
        self.approvals.answer(owner, &question)
    }

    fn runs(&self, command: &str) -> bool {
        self.ask_as(&self.me, "Bash", &json!({"command": command}))
            .is_some()
    }

    fn reads(&self, file: &str) -> bool {
        let file = self.root.join("home/code").join(file);
        self.ask_as(&self.me, "Read", &json!({"file_path": file}))
            .is_some()
    }
}

#[tokio::test]
async fn a_saved_rule_answers_its_owner_for_this_call_alone() {
    let s = setup();
    assert!(!s.runs("git status"));
    let saved = s
        .approvals
        .add_rule(&s.me, rule("git status"))
        .await
        .unwrap();
    let answer = s.ask_as(&s.me, "Bash", &json!({"command": "git status -s"}));
    assert_eq!(
        answer,
        Some(Answer {
            option: "allow-once".into(),
            by: By::Rule {
                id: saved.id,
                label: "git status".into()
            },
        })
    );
    assert!(!s.runs("git push"));
    assert!(!s.runs("git status; rm x"));
    let other = OwnerId::new("made-up-other");
    assert!(
        s.ask_as(&other, "Bash", &json!({"command": "git status"}))
            .is_none()
    );
    let mode = std::fs::metadata(s.file()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn a_rule_covers_usual_options_only_in_the_chats_own_folder() {
    let s = setup();
    for known in ["cat", "grep"] {
        s.approvals.add_rule(&s.me, rule(known)).await.unwrap();
    }
    assert!(s.runs("cat src/a.rs"));
    assert!(s.runs("grep -rn x ."));
    for command in [
        "cat /etc/hosts",
        "cat ../other/a",
        "cat ~/code/other/a",
        "grep -rn x ~",
        "grep -rn x /",
        "grep -rn x ../..",
        "grep --include=/etc/a x",
    ] {
        assert!(!s.runs(command), "{command}");
    }
    // A command called by all its words says itself where it goes.
    for known in ["mytool build /etc/x", "mytool pack ~"] {
        s.approvals.add_rule(&s.me, rule(known)).await.unwrap();
    }
    assert!(s.runs("mytool  build /etc/x"));
    assert!(!s.runs("mytool build /etc/y"));
    assert!(!s.runs("mytool pack ~"));
}

#[tokio::test]
async fn a_rule_does_not_follow_a_link_with_a_sign_in_its_name() {
    let s = setup();
    for known in ["cat", "diff"] {
        s.approvals.add_rule(&s.me, rule(known)).await.unwrap();
    }
    std::fs::write(s.root.join("home/key"), "made up").unwrap();
    for name in ["a,b", "a:b", "a=b", "a=b:c"] {
        let link = s.root.join("home/code/app").join(name);
        std::os::unix::fs::symlink(s.root.join("home/key"), link).unwrap();
        assert!(!s.runs(&format!("cat {name}")), "{name}");
    }
    assert!(s.runs("cat x,y") && s.runs("diff a b") && !s.runs("diff -r a b"));
}

#[tokio::test]
async fn a_folder_made_to_look_like_a_repository_gets_no_git_rule() {
    let s = setup();
    for known in ["git status", "ls"] {
        s.approvals.add_rule(&s.me, rule(known)).await.unwrap();
    }
    assert!(s.runs("git status"));
    std::fs::write(s.root.join("home/code/app/HEAD"), "").unwrap();
    assert!(!s.runs("git status") && s.runs("ls"));
}

#[tokio::test]
async fn a_checkout_of_what_is_there_goes_to_the_person() {
    let s = setup();
    for known in ["git checkout src", "git checkout HEAD src"] {
        s.approvals.add_rule(&s.me, rule(known)).await.unwrap();
    }
    assert!(s.runs("git checkout src") && s.runs("git checkout HEAD src"));
    std::fs::create_dir(s.root.join("home/code/app/src")).unwrap();
    assert!(!s.runs("git checkout src") && !s.runs("git checkout HEAD src"));
}

#[tokio::test]
async fn a_change_that_a_crash_cut_short_is_undone_by_the_next_look() {
    let s = setup();
    let rules = ["git status", "git log"];
    s.approvals.add_rule(&s.me, rule(rules[0])).await.unwrap();
    let (file, journal) = (s.file(), s.root.join("labby/approvals.sqlite3-journal"));
    let writer = rusqlite::Connection::open(&file).unwrap();
    writer
        .execute_batch(
            "PRAGMA cache_size = 1; BEGIN IMMEDIATE;
             UPDATE approval_rules SET made_in = hex(zeroblob(200000)), is_on = 0;",
        )
        .unwrap();
    let (half, undo) = (
        std::fs::read(&file).unwrap(),
        std::fs::read(&journal).unwrap(),
    );
    drop(writer);
    std::fs::write(&file, half).unwrap();
    std::fs::write(&journal, undo).unwrap();
    assert!(s.runs("git status"));
    let list = s.approvals.list(&s.me).await.unwrap();
    assert_eq!(list.rules[0].made_in, None);
}

#[tokio::test]
async fn a_rule_turned_off_here_also_stops_the_one_from_the_main_labby() {
    let s = setup();
    let saved = s.approvals.add_rule(&s.me, rule("git status")).await;
    let saved = saved.unwrap();
    let mains = Rule {
        id: "main-1".into(),
        ..saved.clone()
    };
    let mains_off = Rule {
        on: false,
        matches: "git diff".into(),
        id: "main-2".into(),
        ..mains.clone()
    };
    let given = vec![mains, mains_off];
    s.approvals.follow(&s.me, given, ()).await.unwrap();
    assert!(s.runs("git status"));
    assert!(!s.runs("git diff"));
    s.approvals.set_rule(&s.me, &saved.id, false).await.unwrap();
    assert!(!s.runs("git status"));
    s.approvals.remove_rule(&s.me, &saved.id).await.unwrap();
    assert!(s.runs("git status"));
}

#[tokio::test]
async fn a_rule_that_is_off_or_gone_answers_nothing() {
    let s = setup();
    let saved = s
        .approvals
        .add_rule(&s.me, rule("git status"))
        .await
        .unwrap();
    s.approvals.set_rule(&s.me, &saved.id, false).await.unwrap();
    assert!(!s.runs("git status"));
    // Made again, it is the same rule, and on.
    let again = s
        .approvals
        .add_rule(&s.me, rule("git status"))
        .await
        .unwrap();
    assert_eq!(again, saved);
    assert!(s.runs("git status"));
    let other = OwnerId::new("made-up-other");
    assert!(s.approvals.remove_rule(&other, &saved.id).await.is_err());
    s.approvals.remove_rule(&s.me, &saved.id).await.unwrap();
    assert!(!s.runs("git status"));
    let error = s.approvals.remove_rule(&s.me, &saved.id).await.unwrap_err();
    assert_eq!(error.kind(), "not_found");
}

#[tokio::test]
async fn a_rule_that_could_do_more_than_it_says_is_not_saved() {
    let s = setup();
    let bash = [
        "sudo",
        "git",
        "git status; rm x",
        "git config",
        "",
        "git status --short",
        "bash",
    ];
    let mut bad: Vec<NewRule> = bash.into_iter().map(rule).collect();
    for tool in ["", "WebFetch", "Edit", "mcp__x__exec"] {
        bad.push(NewRule {
            tool: tool.into(),
            ..NewRule::default()
        });
    }
    bad.push(NewRule {
        matches: "x".into(),
        tool: "mcp__x__look".into(),
        ..NewRule::default()
    });
    bad.push(NewRule {
        agent: Some("codex".into()),
        ..rule("git status")
    });
    for new in bad {
        let error = s.approvals.add_rule(&s.me, new.clone()).await.unwrap_err();
        assert_eq!(error.kind(), "invalid_param", "{new:?}");
    }
    assert_eq!(s.approvals.list(&s.me).await.unwrap().rules, []);
}

#[tokio::test]
async fn a_trusted_folder_lets_files_in_it_be_read_and_changed() {
    let s = setup();
    let folder = s.approvals.add_folder(&s.me, &s.app()).await.unwrap();
    assert!(s.reads("app/a.txt"));
    assert!(!s.reads("other/a.txt"));
    assert!(!s.reads("app/.git/config"));
    s.approvals
        .set_folder(&s.me, &folder.path, false)
        .await
        .unwrap();
    assert!(!s.reads("app/a.txt"));
    s.approvals.add_folder(&s.me, &s.app()).await.unwrap();
    assert!(s.reads("app/a.txt"));
    s.approvals
        .remove_folder(&s.me, &folder.path)
        .await
        .unwrap();
    assert!(!s.reads("app/a.txt"));
    for bad in [
        "/",
        s.root.join("home").to_str().unwrap(),
        "",
        "app",
        "/made-up/not-there",
    ] {
        assert!(s.approvals.add_folder(&s.me, bad).await.is_err(), "{bad}");
    }
}

#[tokio::test]
async fn rules_that_cannot_be_read_answer_nothing_and_are_not_replaced() {
    let s = setup();
    s.approvals
        .add_rule(&s.me, rule("git status"))
        .await
        .unwrap();
    s.approvals.add_folder(&s.me, &s.app()).await.unwrap();
    let good = std::fs::read(s.file()).unwrap();
    std::fs::write(
        s.file(),
        "made-up rubbish, longer than a header of a database file",
    )
    .unwrap();
    assert!(!s.runs("git status"));
    assert!(!s.reads("app/a.txt"));
    assert!(s.approvals.list(&s.me).await.is_err());
    assert!(s.approvals.add_rule(&s.me, rule("ls")).await.is_err());
    assert!(s.approvals.to_followers(&s.me).await.is_err());
    assert!(std::fs::read(s.file()).unwrap().starts_with(b"made-up"));
    std::fs::write(s.file(), good).unwrap();
    assert!(s.runs("git status"));
}

#[tokio::test]
async fn rules_of_a_newer_labby_answer_nothing() {
    let s = setup();
    s.approvals
        .add_rule(&s.me, rule("git status"))
        .await
        .unwrap();
    let file = rusqlite::Connection::open(s.file()).unwrap();
    file.pragma_update(None, "user_version", 9).unwrap();
    assert!(!s.runs("git status"));
    let error = s.approvals.list(&s.me).await.unwrap_err();
    assert!(error.to_string().contains("another version"), "{error}");
}

#[tokio::test]
async fn a_rule_put_in_the_file_by_hand_is_still_held_to_the_checks() {
    let s = setup();
    s.approvals
        .add_rule(&s.me, rule("git status"))
        .await
        .unwrap();
    let file = rusqlite::Connection::open(s.file()).unwrap();
    for matches in ["sudo", "", "git"] {
        file.execute(
            "INSERT INTO approval_rules VALUES ('made-up-me', ?1, 'Bash', ?1, 1, 'claude', 0, NULL)",
            [matches],
        )
        .unwrap();
    }
    file.execute(
        "INSERT INTO approval_folders VALUES ('made-up-me', '/', 1, 0)",
        [],
    )
    .unwrap();
    for command in ["sudo ls", "git config a b", "git -C x status", "git push"] {
        assert!(!s.runs(command), "{command}");
    }
    assert!(!s.reads("app/a.txt"));
}

#[tokio::test]
async fn an_import_keeps_what_passes_and_names_the_rest() {
    let s = setup();
    s.approvals.add_rule(&s.me, rule("ls")).await.unwrap();
    let given = json!({
        "rules": [
            {"id": "a", "tool": "Bash", "match": "git status", "on": true, "made": 5, "agent": "claude"},
            {"id": "b", "tool": "Bash", "match": "git log", "on": false, "made": 6},
            {"id": "c", "tool": "Bash", "match": "ls", "on": true, "made": 7},
            {"id": "d", "tool": "Bash", "match": "node a.js", "on": true, "made": 8},
            {"id": "e", "tool": "network", "match": "made-up.example", "on": true, "made": 9},
            {"id": "f", "tool": "Bash", "match": "git diff", "on": true, "made": 9, "agent": "codex"},
            {"id": "g", "tool": "Bash", "match": "git show"},
        ],
        "folders": [{"path": s.app(), "on": true, "made": 5}, {"path": "/", "on": true, "made": 5},
            {"path": s.root.join("home/code/later"), "on": true}],
    });
    let done = s
        .approvals
        .import(&s.me, given.clone(), Some("made-up app".into()))
        .await
        .unwrap();
    assert_eq!((done.rules, done.folders, done.known), (3, 1, 1));
    let skipped: Vec<&str> = done.skipped.iter().map(|one| one.what.as_str()).collect();
    assert_eq!(
        skipped,
        [
            "Bash node a.js",
            "network made-up.example",
            "Bash git diff",
            "/",
            s.root.join("home/code/later").to_str().unwrap(),
        ]
    );
    assert!(s.runs("git status") && s.reads("app/a.txt"));
    assert!(!s.runs("git log") && !s.runs("git show"));
    let list = s.approvals.list(&s.me).await.unwrap();
    assert_eq!(list.rules[0].made_at, 5);
    assert_eq!(list.rules[0].made_in.as_deref(), Some("made-up app"));
    let again = s.approvals.import(&s.me, given, None).await.unwrap();
    assert_eq!((again.rules, again.folders, again.known), (0, 0, 5));
    assert_eq!(s.approvals.list(&s.me).await.unwrap(), list);
    assert!(
        s.approvals
            .import(&s.me, json!({"rules": "all"}), None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_follower_gets_the_rules_that_are_on_and_no_folders() {
    let (main, other) = (setup(), setup());
    main.approvals
        .add_rule(&main.me, rule("git status"))
        .await
        .unwrap();
    let off = main
        .approvals
        .add_rule(&main.me, rule("git log"))
        .await
        .unwrap();
    main.approvals
        .set_rule(&main.me, &off.id, false)
        .await
        .unwrap();
    main.approvals
        .add_folder(&main.me, &main.app())
        .await
        .unwrap();
    other
        .approvals
        .add_rule(&other.me, rule("ls"))
        .await
        .unwrap();

    let sent = main.approvals.to_followers(&main.me).await.unwrap();
    other.approvals.follow(&other.me, sent, ()).await.unwrap();
    assert!(other.runs("git status") && other.runs("ls") && !other.runs("git log"));
    let list = other.approvals.list(&other.me).await.unwrap();
    assert_eq!(list.folders, []);
    let followed = list.rules.iter().find(|rule| rule.followed).unwrap();
    // It is changed where it was made, and not passed on.
    assert!(
        other
            .approvals
            .remove_rule(&other.me, &followed.id)
            .await
            .is_err()
    );
    let on = other.approvals.to_followers(&other.me).await.unwrap();
    assert_eq!(on.len(), 1);

    other
        .approvals
        .follow(&other.me, Vec::new(), ())
        .await
        .unwrap();
    assert!(!other.runs("git status") && other.runs("ls"));
}

#[tokio::test]
async fn a_follower_checks_the_rules_it_gets() {
    let s = setup();
    let sent = |tool: &str, matches: &str| Rule {
        id: format!("{tool}{matches}"),
        tool: tool.into(),
        matches: matches.into(),
        on: true,
        agent: "claude".into(),
        made_at: 1,
        made_in: None,
        followed: false,
    };
    let rules = vec![
        sent("Bash", "sudo"),
        sent("WebFetch", ""),
        Rule {
            made_in: Some("x\n".repeat(5000)),
            ..sent("Bash", "git log")
        },
    ];
    s.approvals.follow(&s.me, rules, ()).await.unwrap();
    let list = s.approvals.list(&s.me).await.unwrap();
    assert_eq!(list.rules.len(), 1);
    assert_eq!((list.rules[0].made_at, &list.rules[0].made_in), (1, &None));
    assert!(s.runs("git log") && !s.runs("sudo ls"));
}

#[tokio::test]
async fn the_rule_a_question_offers_answers_it() {
    let s = setup();
    let options = json!([
        {"optionId": "allow-once", "kind": "allow_once"},
        {"optionId": "allow-with-updates", "kind": "allow_always"},
    ]);
    let app = s.root.join("home/code/app");
    let input = json!({"command": "git log --oneline -3"});
    let question = Question {
        provider: &ProviderKind::Claude,
        modes: &[&json!("default")],
        off_limits: false,
        cwd: &app,
        tool: "Bash",
        input: &input,
        server: &Value::Null,
        options: options.as_array().unwrap(),
        reason: None,
    };
    let offered = s.approvals.offer(&question).unwrap();
    assert_eq!(offered.matches, "git log");
    s.approvals.add_rule(&s.me, offered).await.unwrap();
    assert!(s.approvals.answer(&s.me, &question).is_some());
}
