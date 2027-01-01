use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{Machine, Question, Subject, is_mcp_rule};
use crate::ProviderKind;

fn options() -> Value {
    json!([
        {"optionId": "allow-once", "name": "Yes", "kind": "allow_once"},
        {"optionId": "allow-with-updates", "name": "Yes, for good", "kind": "allow_always"},
        {"optionId": "reject", "name": "No", "kind": "reject_once"},
    ])
}

/// A plain question, whose parts a test replaces.
struct Ask {
    provider: ProviderKind,
    modes: Vec<Value>,
    off_limits: bool,
    tool: &'static str,
    input: Value,
    server: Value,
    options: Value,
    reason: Option<&'static str>,
}

fn bash(command: &str) -> Ask {
    Ask {
        provider: ProviderKind::Claude,
        modes: vec![json!("default")],
        off_limits: false,
        tool: "Bash",
        input: json!({"command": command, "description": "made up"}),
        server: Value::Null,
        options: options(),
        reason: None,
    }
}

fn read() -> Ask {
    Ask {
        tool: "Read",
        input: json!({"file_path": "/work/app/a.txt"}),
        ..bash("")
    }
}

fn mcp(tool: &'static str, source: &str) -> Ask {
    Ask {
        tool,
        input: json!({}),
        server: json!({"name": "made-up", "source": source}),
        ..bash("")
    }
}

impl Ask {
    fn with<T>(&self, look: impl FnOnce(Option<Subject<'_>>) -> T) -> T {
        let modes: Vec<&Value> = self.modes.iter().collect();
        let machine = Machine {
            home: Some(PathBuf::from("/made-up/home")),
            private: None,
        };
        look(
            Question {
                provider: &self.provider,
                modes: &modes,
                off_limits: self.off_limits,
                cwd: Path::new("/made-up/work"),
                tool: self.tool,
                input: &self.input,
                server: &self.server,
                options: self.options.as_array().unwrap(),
                reason: self.reason,
            }
            .subject(&machine),
        )
    }

    fn answerable(&self) -> bool {
        self.with(|subject| subject.is_some())
    }
}

/// Every kind of question a rule could answer.
fn each() -> [Ask; 3] {
    [
        bash("git status"),
        read(),
        mcp("mcp__made-up__look", "user"),
    ]
}

#[test]
fn a_plain_question_can_have_a_rule() {
    bash("git status --short").with(|subject| {
        assert_eq!(subject, Some(Subject::Rule("Bash", "git status".into())));
    });
    read().with(|subject| {
        assert_eq!(subject, Some(Subject::File(Path::new("/work/app/a.txt"))));
    });
    assert!(each().iter().all(Ask::answerable));
}

#[test]
fn no_rule_applies_in_a_mode_that_plans_or_reads() {
    for mode in [
        json!("plan"),
        json!("auto"),
        json!("dontAsk"),
        json!("bypassPermissions"),
        json!("read-only"),
        json!("made-up"),
        json!(null),
        json!(7),
    ] {
        for ask in each() {
            let ask = Ask {
                modes: vec![mode.clone()],
                ..ask
            };
            assert!(!ask.answerable(), "{mode}");
            // Also while it is only on its way.
            let ask = Ask {
                modes: vec![json!("default"), mode.clone()],
                ..ask
            };
            assert!(!ask.answerable(), "{mode}");
        }
    }
    for ask in each() {
        assert!(
            !Ask {
                modes: vec![],
                ..ask
            }
            .answerable()
        );
    }
    for ask in each() {
        assert!(
            Ask {
                modes: vec![json!("acceptEdits")],
                ..ask
            }
            .answerable()
        );
    }
}

#[test]
fn no_rule_applies_where_the_session_only_reads_or_a_client_runs_the_call() {
    for ask in each() {
        assert!(
            !Ask {
                off_limits: true,
                ..ask
            }
            .answerable()
        );
    }
}

#[test]
fn no_rule_answers_a_question_without_claudes_lasting_yes() {
    let only = |ids: &[&str]| {
        let all = options();
        let all = all.as_array().unwrap().iter();
        Value::Array(
            all.filter(|one| ids.contains(&one["optionId"].as_str().unwrap()))
                .cloned()
                .collect(),
        )
    };
    let mut other = options();
    // As for WebFetch and Skill, where it says nothing.
    other[1]["optionId"] = json!("allow-skill-exact");
    let mut no_first = options();
    no_first.as_array_mut().unwrap().rotate_right(1);
    for shape in [
        only(&["allow-once", "reject"]),
        only(&["allow-with-updates", "reject"]),
        json!([]),
        other,
        no_first,
    ] {
        for ask in each() {
            assert!(
                !Ask {
                    options: shape.clone(),
                    ..ask
                }
                .answerable(),
                "{shape}"
            );
        }
    }
}

#[test]
fn no_rule_answers_a_question_that_says_it_is_about_safety_or_a_hook() {
    for reason in [
        "Reason: it is a Sensitive file",
        "a safety check",
        "runs outside the sandbox",
        "Dangerous rm",
        "Hook: made-up asks first",
        "Git in a bare repository needs a check for enhanced security",
    ] {
        for ask in each() {
            assert!(
                !Ask {
                    reason: Some(reason),
                    ..ask
                }
                .answerable(),
                "{reason}"
            );
        }
    }
    let plain = Ask {
        reason: Some("Reason: This command requires approval"),
        ..bash("git status")
    };
    assert!(plain.answerable());
}

#[test]
fn no_rule_lets_a_command_out_of_the_sandbox() {
    for off in [json!(true), json!("true"), json!(1), json!(null)] {
        let mut ask = bash("git status");
        ask.input["dangerouslyDisableSandbox"] = off.clone();
        assert!(!ask.answerable(), "{off}");
    }
    let mut ask = bash("git status");
    ask.input["dangerouslyDisableSandbox"] = json!(false);
    assert!(ask.answerable());
}

#[test]
fn no_rule_answers_a_command_with_something_labby_does_not_know() {
    let mut ask = bash("git status");
    ask.input["made_up"] = json!(1);
    assert!(!ask.answerable());
}

#[test]
fn no_rule_answers_a_command_about_settings_or_keys() {
    for command in [
        "cat .git/config",
        "cp a .git/hooks/pre-commit",
        "cp a ~/.bashrc",
        "cat ~/.ssh/id",
        "cp -t.git/hooks a",
        "mytool build --to=.claude/settings.json",
        "mytool build --a=x:.git/y",
    ] {
        assert!(!bash(command).answerable(), "{command}");
    }
}

#[test]
fn no_rule_answers_codex_or_another_agent() {
    let custom = ProviderKind::from_name("made-up").unwrap();
    for provider in [ProviderKind::Codex, custom] {
        for ask in each() {
            assert!(!Ask { provider, ..ask }.answerable(), "{provider:?}");
        }
    }
}

#[test]
fn no_rule_answers_a_tool_whose_question_hides_why_it_asks() {
    for tool in [
        "WebFetch",
        "WebSearch",
        "Skill",
        "Agent",
        "AskUserQuestion",
        "ExitPlanMode",
        "BashOutput",
        "SandboxNetworkAccess",
        "",
        "bash",
    ] {
        let input =
            json!({"command": "git status", "file_path": "/work/app/a", "path": "/work/app"});
        let server = json!({"name": "", "source": "user"});
        assert!(
            !Ask {
                tool,
                input,
                server,
                ..bash("")
            }
            .answerable(),
            "{tool}"
        );
    }
}

#[test]
fn an_mcp_tool_needs_a_server_that_the_person_or_labby_set_up() {
    for source in [
        "user",
        "dynamic",
        "managed",
        "enterprise",
        "claudeai",
        "sdk",
    ] {
        assert!(mcp("mcp__made-up__look", source).answerable(), "{source}");
    }
    for source in ["project", "local", "plugin", "agent", "", "made-up"] {
        assert!(!mcp("mcp__made-up__look", source).answerable(), "{source}");
    }
    assert!(
        !Ask {
            server: Value::Null,
            ..mcp("mcp__made-up__look", "user")
        }
        .answerable()
    );
    // The server is not the one the tool names.
    assert!(!mcp("mcp__other__look", "user").answerable());
    assert!(!mcp("mcp__made-uplook", "user").answerable());
}

#[test]
fn a_server_of_claude_ai_goes_by_the_name_claude_gives_it() {
    let mut ask = mcp("mcp__claude_ai_Made_Up__look", "claudeai");
    ask.server["name"] = json!("claude.ai Made (Up)");
    assert!(ask.answerable());
    // Any other keeps each sign.
    ask.server["name"] = json!("claude-ai Made (Up)");
    assert!(!ask.answerable());
}

#[test]
fn an_mcp_tool_that_runs_commands_has_no_rule() {
    for tool in [
        "mcp__remote__exec",
        "mcp__acp__Bash",
        "mcp__x__write",
        "mcp__x__run_command",
        "mcp__a__b__shell",
        "mcp__x__",
        "mcp____x",
        "mcp__x",
        "Bash",
        "WebFetch",
        "mcp__x__a b",
        "mcp__labby__codemode",
        "mcp__x__run_code",
        "mcp__x__runCode",
        "mcp__x__run-command",
        "mcp__x__runcommand",
        "mcp__x__eval",
        "mcp__x__execute_sql",
        "mcp__x__browser_evaluate",
        "mcp__x__write_text_file",
        "mcp__x__create_or_update_file",
        "mcp__x__delete_file",
        "mcp__x__move_file",
        "mcp__x__read_and_write_file",
        "mcp__x__get_eval",
        "mcp__x__interact_with_process",
        "mcp__x__send_keys",
        "mcp__x__process_input",
        "mcp__x__kubectl_generic",
        "mcp__x__use_tool",
        "mcp__x__query",
        "mcp__x__apply_edits",
        "mcp__x__apply_diff",
        "mcp__x__str_replace",
        "mcp__x__find_and_replace",
        "mcp__x__push_files",
        "mcp__x__delete_repository",
        "mcp__x__mcp_app",
        "mcp__labby__gateway",
        "mcp__labby__setup",
        "mcp__claude_ai_Labby__snippets",
        "mcp__x__computer",
        "mcp__x__SQLQuery",
        "mcp__x__runquery",
        "mcp__x__terraform_apply",
        "mcp__x__install_package",
        "mcp__x__add_server",
        "mcp__x__workflow_dispatch",
        "mcp__x__fetch_and_run",
        "mcp__x__find_and_run_tests",
        "mcp__x__list_and_kill_process",
        "mcp__x__get_shell",
        "mcp__x__insert_after_symbol",
        "mcp__x__reformat_file",
        "mcp__x__modify_file",
        "mcp__x__trash_file",
        "mcp__x__set_config_value",
        "mcp__x__truncate_table",
        "mcp__x__delete_issue",
        "mcp__x__docs_sql_query",
        "mcp__x__query_docs_php",
        "mcp__x__docs_script_query",
        "mcp__x__search_replace_comments",
    ] {
        assert!(!is_mcp_rule(tool), "{tool}");
    }
    for tool in [
        "mcp__made-up__look",
        "mcp__x__search_code",
        "mcp__x__get_file_contents",
        "mcp__x__list_runs",
        "mcp__x__get_transcript",
        "mcp__x__create_issue",
        "mcp__x__issue_write",
        "mcp__x__query-docs",
        "mcp__x__get_workflow_run",
        "mcp__labby__create_issue",
        "mcp__labby__codemode_read",
    ] {
        assert!(is_mcp_rule(tool), "{tool}");
    }
    assert!(!mcp("mcp__made-up__exec", "user").answerable());
}

#[test]
fn a_search_needs_its_folder_and_a_pattern_that_stays_in_it() {
    let search = |tool, input| Ask {
        tool,
        input,
        ..bash("")
    };
    let good = [
        search("Glob", json!({"path": "/work/app", "pattern": "**/*.rs"})),
        search("Grep", json!({"path": "/work/app", "pattern": "../x"})),
        search(
            "Grep",
            json!({"path": "/work/app", "pattern": "x", "glob": "*.rs"}),
        ),
    ];
    assert!(good.iter().all(Ask::answerable));
    for ask in [
        search("Glob", json!({"pattern": "**/*.rs"})),
        search("Glob", json!({"path": "/work/app"})),
        search("Glob", json!({"path": "/work/app", "pattern": "../*"})),
        search("Glob", json!({"path": "/work/app", "pattern": ["../*"]})),
        search(
            "Grep",
            json!({"path": "/work/app", "pattern": "x", "glob": "/etc/*"}),
        ),
        search("Grep", json!({"pattern": "x"})),
    ] {
        assert!(!ask.answerable(), "{}", ask.input);
    }
}
